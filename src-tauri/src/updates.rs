//! F1 + F2: fetch/verify the signed update manifest, then plan the update.
//!
//! [`fetch_and_verify_manifest`] (F1) is the first live consumer of the
//! compiled-in trust root ([`crate::trust_root`]). It fetches the manifest JSON
//! and its detached minisign `.minisig` over HTTPS, verifies the signature
//! against the root public key, enforces the freshness / minimum-launcher /
//! replay-sequence / pak-filename invariants (all inside [`ncp_manifest::
//! Manifest::load_and_verify`]), and — on success — advances the persisted
//! replay floor.
//!
//! [`compute_plan`] (F2) re-runs that same verified fetch and then diffs the
//! verified channel against the local install snapshot via [`ncp_planner::plan`]
//! to produce the set of downloads / removals needed.
//!
//! # Trust boundary
//!
//! The manifest URLs are **untrusted**: integrity comes only from the
//! signature, never from the host or TLS. Results are summarised into small
//! serializable structs for the webview; the full manifest is **not** handed to
//! JS. Each command independently re-fetches and re-verifies in Rust — nothing
//! trusts a value that round-tripped through the frontend — and the eventual
//! apply step (F3) does the same before writing a single byte.
//!
//! # Scope (F2)
//!
//! The planner currently models **paks** only. The NetcodePlus *plugin* (a
//! folder, not a single `.pak`) and launcher self-update are not yet in the
//! manifest schema — they need a `kind: plugin | pak | launcher` field — so
//! [`compute_plan`] plans the channel's paks. A channel with no paks yields a
//! clean no-op plan, which is the expected state today.

use serde::Serialize;
use tauri::AppHandle;

use crate::commands::{active_mod_paks_dir, state_path};
use crate::trust_root;

/// Where the signed manifest and its detached signature live.
///
/// A fixed GitHub release tag on the launcher repo holds three assets:
/// `manifest.json` and its two signatures, `manifest.json.minisig` (Ed25519)
/// and `manifest.json.slhdsa` (post-quantum). GitHub 302-redirects asset
/// downloads to its CDN; the net client (rustls + bundled webpki roots)
/// follows that fine — proven by the 2026-05-29 fetch→verify spike, and again
/// end-to-end against the production key on 2026-05-31. The host is untrusted
/// regardless; the signature is the gate.
///
/// Baked into the binary: changing it is a breaking change requiring a new
/// launcher build, exactly like the trust-root key it is paired with.
const MANIFEST_URL: &str =
    "https://github.com/jmortley/netcodeplus-launcher/releases/download/updates-latest/manifest.json";
const MANIFEST_SIG_URL: &str =
    "https://github.com/jmortley/netcodeplus-launcher/releases/download/updates-latest/manifest.json.minisig";
const MANIFEST_SLH_DSA_URL: &str =
    "https://github.com/jmortley/netcodeplus-launcher/releases/download/updates-latest/manifest.json.slhdsa";

/// Last `ETag` seen for the manifest, so the open-launcher poll can ask the
/// cheap question. Process-lifetime only: a restart just re-primes it.
static MANIFEST_ETAG: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Has the published manifest changed since we last looked?
///
/// A conditional GET, so the steady-state answer costs a header exchange rather
/// than the body. This is deliberately a HINT and returns no manifest content:
/// the caller reacts by running the normal signature-verified refresh, which
/// remains the only thing that may change what the launcher believes. That is
/// also why a push channel would buy nothing here — an unsigned nudge could not
/// be acted on directly either.
///
/// The first call of a session primes the validator and reports `false`: with
/// nothing to compare against, "modified" is not news, and reporting it would
/// fire a spurious update toast on every startup.
#[tauri::command]
pub async fn manifest_changed() -> Result<bool, String> {
    let previous = MANIFEST_ETAG
        .lock()
        .map_err(|_| "manifest etag lock poisoned")?
        .clone();
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let outcome = ncp_net::fetch_text_conditional(
        &client,
        MANIFEST_URL,
        previous.as_deref(),
        ncp_net::DEFAULT_MAX_MANIFEST_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;

    match outcome {
        ncp_net::Conditional::NotModified => Ok(false),
        ncp_net::Conditional::Modified { etag, .. } => {
            *MANIFEST_ETAG
                .lock()
                .map_err(|_| "manifest etag lock poisoned")? = etag;
            Ok(previous.is_some())
        }
    }
}

/// Persist whether update notifications may be raised while the launcher is open.
#[tauri::command]
pub fn set_update_notifications_enabled(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    let path = crate::commands::state_path(&app)?;
    let mut state = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    state.update_notifications_enabled = enabled;
    ncp_host::state::write(&path, &state).map_err(|e| e.to_string())
}

/// One Home-tab notice for the UI, already filtered for this player. Carries no
/// token or audience data: which communities a player has linked stays in Rust.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AnnouncementView {
    pub id: String,
    pub title: String,
    pub body: String,
}

/// The `onboarding.seen` key recording that announcement `id` was dismissed.
/// Namespaced so it can never collide with a discovery-card id.
fn announcement_seen_key(id: &str) -> String {
    format!("ann:{id}")
}

/// Audience tags for the PUG communities this player has linked (a non-blank
/// launcher token). Tags match [`ncp_manifest::Announcement::audience`].
fn linked_communities(state: &ncp_host::LauncherState) -> Vec<&'static str> {
    let linked = |token: &Option<String>| token.as_deref().is_some_and(|t| !t.trim().is_empty());
    let mut tags = Vec::new();
    if linked(&state.launcher_token) {
        tags.push("instagibnation");
    }
    if linked(&state.utpugs_launcher_token) {
        tags.push("utpugs");
    }
    if linked(&state.unrealpugs_launcher_token) {
        tags.push("unrealpugs");
    }
    tags
}

/// Announcements to show now: unexpired, not dismissed, and either for everyone
/// (empty audience) or for a community this player has linked.
fn select_announcements(
    all: &[ncp_manifest::Announcement],
    state: &ncp_host::LauncherState,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<AnnouncementView> {
    let linked = linked_communities(state);
    all.iter()
        .filter(|a| !a.id.trim().is_empty())
        .filter(|a| a.expires_at.is_none_or(|end| now < end))
        .filter(|a| {
            !state
                .onboarding
                .seen
                .contains(&announcement_seen_key(&a.id))
        })
        .filter(|a| {
            a.audience.is_empty() || a.audience.iter().any(|tag| linked.contains(&tag.as_str()))
        })
        .map(|a| AnnouncementView {
            id: a.id.clone(),
            title: a.title.clone(),
            body: a.body.clone(),
        })
        .collect()
}

/// Home-tab notices from the signed manifest that apply to this player.
#[tauri::command]
pub async fn pending_announcements(app: AppHandle) -> Result<Vec<AnnouncementView>, String> {
    let (manifest, state, _, _) = fetch_verify(&app).await?;
    Ok(select_announcements(
        &manifest.announcements,
        &state,
        chrono::Utc::now(),
    ))
}

/// Remember that the player dismissed announcement `id`; it never shows again.
#[tauri::command]
pub fn dismiss_announcement(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let path = crate::commands::state_path(&app)?;
    let mut state = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    state.onboarding.mark_seen(vec![announcement_seen_key(&id)]);
    ncp_host::state::write(&path, &state).map_err(|e| e.to_string())
}

/// Fetch the live manifest with both signatures and verify it against the
/// compiled-in trust root. No state is read or written here, so the whole
/// network-and-verify path can be exercised on its own (see `live_channel`).
async fn fetch_signed_manifest(
    min_sequence: u64,
) -> Result<
    (
        ncp_manifest::Manifest,
        String,
        ncp_manifest::ManifestSignatures,
    ),
    String,
> {
    #[cfg(feature = "dev-manifest")]
    if let Some(local) = dev_manifest_files() {
        let (json, signatures) = local?;
        return verify_signed_manifest(json, signatures, min_sequence);
    }

    // Fetch the manifest JSON and its detached signatures. All are small; the
    // bounded fetch caps the body so a hostile host cannot stream us gigabytes.
    // The URLs are untrusted — the signature is the gate.
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let json = ncp_net::fetch_text(&client, MANIFEST_URL, ncp_net::DEFAULT_MAX_MANIFEST_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let minisig = ncp_net::fetch_text(
        &client,
        MANIFEST_SIG_URL,
        ncp_net::DEFAULT_MAX_MANIFEST_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;
    let slh_dsa = ncp_net::fetch_text(
        &client,
        MANIFEST_SLH_DSA_URL,
        ncp_net::DEFAULT_MAX_MANIFEST_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;
    let signatures = ncp_manifest::ManifestSignatures { minisig, slh_dsa };
    verify_signed_manifest(json, signatures, min_sequence)
}

/// The manifest and both signatures from the folder `NCP_DEV_MANIFEST_DIR`
/// names, or `None` when the variable is unset. Only in a build with the
/// `dev-manifest` feature, which no release has. The caller verifies the
/// files exactly as it verifies a download.
#[cfg(feature = "dev-manifest")]
fn dev_manifest_files() -> Option<Result<(String, ncp_manifest::ManifestSignatures), String>> {
    let dir = std::path::PathBuf::from(std::env::var_os("NCP_DEV_MANIFEST_DIR")?);
    Some(read_manifest_files(&dir))
}

#[cfg(feature = "dev-manifest")]
fn read_manifest_files(
    dir: &std::path::Path,
) -> Result<(String, ncp_manifest::ManifestSignatures), String> {
    let read = |name: &str| {
        std::fs::read_to_string(dir.join(name))
            .map_err(|e| format!("local test manifest: cannot read {name}: {e}"))
    };
    let json = read("manifest.json")?;
    let signatures = ncp_manifest::ManifestSignatures {
        minisig: read("manifest.json.minisig")?,
        slh_dsa: read("manifest.json.slhdsa")?,
    };
    eprintln!(
        "[dev-manifest] using the local manifest in {} (still signature-checked)",
        dir.display()
    );
    Ok((json, signatures))
}

/// Verify a manifest and its signatures against the compiled-in trust root.
/// The one check every manifest passes through, wherever its bytes came from.
fn verify_signed_manifest(
    json: String,
    signatures: ncp_manifest::ManifestSignatures,
    min_sequence: u64,
) -> Result<
    (
        ncp_manifest::Manifest,
        String,
        ncp_manifest::ManifestSignatures,
    ),
    String,
> {
    // Verify signature-first, then all invariants, against the trust root.
    // `min_sequence` arms the replay/downgrade defense; the current launcher
    // version arms the min-launcher gate.
    let current_version = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("launcher version is not valid semver: {e}"))?;
    let manifest = ncp_manifest::Manifest::load_and_verify(
        json.as_bytes(),
        &signatures,
        &trust_root::trust_root(),
        chrono::Utc::now(),
        &current_version,
        min_sequence,
    )
    .map_err(|e| e.to_string())?;

    Ok((manifest, json, signatures))
}

/// Fetch the manifest + signature, verify against the trust root, and advance
/// the persisted replay floor — the shared core of F1 and F2.
///
/// Returns the verified [`ncp_manifest::Manifest`] together with the persisted
/// [`ncp_host::LauncherState`] (already reflecting the advanced sequence floor,
/// so callers can read `channel` / `local_install` / `opted_out` from it). The
/// state file is written only when the floor actually moved.
///
/// Keeping this private means the verified manifest never leaves Rust; the
/// public commands return summaries built from it.
pub(crate) async fn fetch_verify(
    app: &AppHandle,
) -> Result<
    (
        ncp_manifest::Manifest,
        ncp_host::LauncherState,
        String,
        ncp_manifest::ManifestSignatures,
    ),
    String,
> {
    // Load persisted state for the channel + the replay floor. A missing state
    // file is a legitimate first run (floor 0, default channel).
    let path = state_path(app)?;
    let mut state = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let min_sequence = state.highest_manifest_sequence;

    let (manifest, json, signatures) = fetch_signed_manifest(min_sequence).await?;

    // The manifest verified and passed every invariant. Advance the replay
    // floor and persist, so a later run rejects any lower-sequence replay.
    // Persist only when the floor actually moved — an idempotent re-fetch of the
    // same sequence needs no write.
    if state.record_manifest_sequence(manifest.sequence) {
        ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;
    }

    // Return the raw JSON + signatures too: the elevated installer re-verifies
    // them against the trust root itself (it must not trust a caller-supplied
    // hash). Callers that don't need them ignore the last two fields.
    Ok((manifest, state, json, signatures))
}

/// Outcome of a manifest check, summarised for the UI.
///
/// Deliberately small: it carries verification metadata and per-channel
/// availability, never the raw manifest.
#[derive(Debug, Serialize)]
pub struct ManifestCheckResult {
    /// Monotonic publish sequence of the verified manifest.
    pub sequence: u64,
    /// RFC 3339 expiry instant carried by the manifest.
    pub expires_at: String,
    /// Channel the launcher is currently tracking (from persisted state).
    pub channel: String,
    /// `true` if that channel exists in the verified manifest.
    pub channel_present: bool,
    /// Number of paks the current channel advertises (0 if the channel is
    /// absent). Informational only — the actual plan is [`compute_plan`].
    pub channel_pak_count: usize,
}

/// Fetch the signed update manifest, verify it against the compiled-in trust
/// root, enforce all manifest invariants, and advance the persisted replay
/// floor on success.
///
/// Returns a [`ManifestCheckResult`] summary on success. Any verification
/// failure (bad signature, expired, replayed/downgraded sequence, unsupported
/// schema, unsafe pak filename) or transport error is surfaced as a stringified
/// error for the webview — the manifest is never partially trusted.
#[tauri::command]
pub async fn fetch_and_verify_manifest(app: AppHandle) -> Result<ManifestCheckResult, String> {
    let (manifest, state, _, _) = fetch_verify(&app).await?;
    let channel = state.channel;
    let channel_entry = manifest.channels.get(&channel);
    Ok(ManifestCheckResult {
        sequence: manifest.sequence,
        expires_at: manifest.expires_at.to_rfc3339(),
        channel_present: channel_entry.is_some(),
        channel_pak_count: channel_entry.map_or(0, |c| c.paks.len()),
        channel,
    })
}

/// One pak the plan would download, summarised for the UI.
#[derive(Debug, Serialize)]
pub struct PlanDownload {
    /// Stable pak id.
    pub id: String,
    /// Target filename in the install.
    pub filename: String,
    /// Version the manifest offers.
    pub version: String,
    /// Download size in bytes (for a progress estimate / confirm prompt).
    pub size_bytes: u64,
    /// `"missing"` (not installed) or `"hash_mismatch"` (installed but stale).
    pub reason: &'static str,
    /// Whether the pak is required (cannot be opted out of).
    pub required: bool,
}

/// One pak the plan would remove, summarised for the UI.
#[derive(Debug, Serialize)]
pub struct PlanRemove {
    /// Stable pak id.
    pub id: String,
    /// Filename currently on disk.
    pub filename: String,
    /// `"not_in_channel"` (gone from the manifest) or `"opted_out"`.
    pub reason: &'static str,
}

/// A computed update plan, summarised for the UI.
#[derive(Debug, Serialize)]
pub struct PlanResult {
    /// Channel the plan was computed for.
    pub channel: String,
    /// `true` if no downloads and no removals are needed.
    pub up_to_date: bool,
    /// Paks to download.
    pub to_download: Vec<PlanDownload>,
    /// Paks to remove.
    pub to_remove: Vec<PlanRemove>,
    /// Count of paks already at the desired version + hash.
    pub keep_count: usize,
    /// Total bytes to download across `to_download`.
    pub total_download_bytes: u64,
}

/// Fetch + verify the manifest, then compute the update plan for the current
/// channel by diffing it against the local install snapshot.
///
/// Re-verifies independently (it does not trust any prior call's result), then
/// calls [`ncp_planner::plan`]. Planner errors (unknown channel, an opt-out of
/// a required or unknown pak, a broken dependency) are surfaced as stringified
/// errors. The local install snapshot and the opt-out set come from persisted
/// state.
///
/// Scope: paks only — see the module docs. The eventual F3 apply re-fetches and
/// re-verifies before installing anything.
#[tauri::command]
pub async fn compute_plan(app: AppHandle) -> Result<PlanResult, String> {
    let (manifest, state, _, _) = fetch_verify(&app).await?;
    let channel = state.channel.clone();

    let plan = ncp_planner::plan(&manifest, &channel, &state.local_install, &state.opted_out)
        .map_err(|e| e.to_string())?;

    Ok(PlanResult {
        channel,
        up_to_date: plan.is_no_op(),
        to_download: plan.to_download.iter().map(plan_download).collect(),
        to_remove: plan.to_remove.iter().map(plan_remove).collect(),
        keep_count: plan.to_keep.len(),
        total_download_bytes: plan.total_download_bytes(),
    })
}

// ===================================================================
// Pak maintainer (NetcodePlus content paks) — keeps the client's mod
// paks current in the per-user DownloadedPaks dir, so a player has the
// content (sounds etc.) regardless of whether a server pushes it.
//
// Paks live in ONE global per-user directory
// (`ncp_host::default_mod_paks_dir`), not per UT4 install, so unlike the
// plugin these commands take no `roots`. The plan is hash-based against
// the signed manifest; the apply step refuses while UT4 is running (a
// mounted pak is locked) and writes each pak under its canonical engine
// filename so it coincides with — rather than duplicates — a server push.
// ===================================================================

/// Pak status for the current channel, summarised for the UI's Play-gate.
///
/// Drives which prompt the launcher shows on PLAY: when nothing is installed
/// yet (`installed_count == 0`) it's a first-time "get the paks" prompt; when
/// some are installed but `to_download` is non-empty it's an "out of date"
/// prompt. `up_to_date` short-circuits both.
#[derive(Debug, Serialize)]
pub struct PakStatusResult {
    /// Channel the status was computed for.
    pub channel: String,
    /// `true` when the channel advertises at least one pak.
    pub paks_offered: bool,
    /// `true` when no downloads and no removals are needed.
    pub up_to_date: bool,
    /// How many paks are currently recorded as installed (0 ⇒ first-time user).
    pub installed_count: usize,
    /// Paks to download (with reason + size), reusing the plan summary shape.
    pub to_download: Vec<PlanDownload>,
    /// Paks to remove because they are gone from the channel.
    ///
    /// Opt-out removals are deliberately NOT listed: unticking a pak stops the
    /// launcher maintaining it, it does not delete the file the player already
    /// has (their hub may still be serving that version). Leaving them in would
    /// also pin `up_to_date` to false forever, since the removal never happens.
    pub to_remove: Vec<PlanRemove>,
    /// Count already at the desired version + hash.
    pub keep_count: usize,
    /// Total bytes to download across `to_download`.
    pub total_download_bytes: u64,
    /// Every pak the channel offers, with its required / opted-out / installed
    /// state — drives the pak checkbox list. Sorted required-first then by id,
    /// so the UI does not have to.
    pub catalogue: Vec<PakChoice>,
}

/// One row of the pak checkbox list.
#[derive(Debug, Serialize)]
pub struct PakChoice {
    /// Stable pak id (the manifest key) — what `set_pak_opt_out` takes.
    pub id: String,
    /// Filename in the paks dir.
    pub filename: String,
    /// Manifest version string.
    pub version: String,
    /// Download size.
    pub size_bytes: u64,
    /// `true` ⇒ the user cannot untick it. The planner rejects opting out of a
    /// required pak outright (`PlanError::CannotOptOutOfRequired`), so this is
    /// enforced below the UI, not just in it.
    pub required: bool,
    /// `true` ⇒ the user has unticked it, so it is no longer maintained.
    pub opted_out: bool,
    /// `true` ⇒ recorded as installed on this machine.
    pub installed: bool,
}

/// Reconcile the recorded local install against what's actually in the paks dir
/// before planning, using a cheap size+mtime **stamp** (never a re-hash, so a
/// OneDrive cloud-only placeholder is left un-hydrated):
///
/// 1. **Forget** any recorded pak whose file is gone (deleted) OR whose size /
///    mtime no longer matches the stamp recorded at install — i.e. a third party
///    (a server's redirect) overwrote it in place with a different version. The
///    pak then re-plans as Missing and is restored to the manifest's version,
///    instead of the stale record falsely reporting "up to date". A record with
///    no stamp (legacy) falls back to an existence check and is stamped in step 2.
/// 2. **Adopt** any manifest pak already present whose bytes match the signed
///    sha256 but isn't recorded yet (a server pushed it into the same
///    DownloadedPaks dir, or a prior install), and **stamp** any recorded pak
///    that lacks one — so future in-place overwrites are caught. The adopt hash
///    is the only disk read here, and only for a present-but-unrecorded pak; a
///    pak already recorded current is checked by stat alone.
///
/// Returns `true` if the recorded state changed (caller persists).
fn reconcile_paks_with_disk(
    channel: &ncp_manifest::Channel,
    mod_paks_dir: &std::path::Path,
    state: &mut ncp_host::LauncherState,
) -> bool {
    let mut dirty = false;

    // 1. Forget gone / overwritten-in-place paks (metadata stat only).
    let forget: Vec<String> = state
        .local_install
        .paks
        .iter()
        .filter_map(|(id, rec)| {
            match ncp_host::pak_file_stamp(mod_paks_dir, &rec.pak_filename) {
                None => Some(id.clone()), // file gone
                Some((size, mtime_ms)) => match state.pak_stamps.get(id) {
                    // A stamped record whose file no longer matches it changed
                    // underneath us (a server pushed a different version).
                    Some(s) if s.size_bytes != size || s.mtime_ms != mtime_ms => Some(id.clone()),
                    _ => None, // matches, or legacy unstamped (kept, stamped below)
                },
            }
        })
        .collect();
    for id in forget {
        state.local_install.paks.remove(&id);
        state.pak_stamps.remove(&id);
        dirty = true;
    }

    // 2. Adopt present-matching-but-unrecorded paks, then stamp every recorded
    //    pak that still lacks a stamp (a fresh adoption, or a legacy record).
    for (id, pak) in &channel.paks {
        let recorded_current = state
            .local_install
            .paks
            .get(id)
            .is_some_and(|l| l.sha256 == pak.sha256);
        if !recorded_current
            && ncp_host::pak_on_disk_digest(mod_paks_dir, &pak.pak_filename) == Some(pak.sha256)
        {
            state.local_install.paks.insert(
                id.clone(),
                ncp_planner::LocalPak {
                    pak_filename: pak.pak_filename.clone(),
                    version: pak.version.clone(),
                    sha256: pak.sha256,
                },
            );
            dirty = true;
        }
        // Stamp a recorded-but-unstamped pak off its RECORDED filename (what's
        // actually on disk), not the manifest filename — they differ for a pak the
        // manifest renamed but that's still on disk under the old name, and the
        // forget pass above keys off the recorded filename too.
        let unstamped_filename = (!state.pak_stamps.contains_key(id))
            .then(|| {
                state
                    .local_install
                    .paks
                    .get(id)
                    .map(|l| l.pak_filename.clone())
            })
            .flatten();
        if let Some(fname) = unstamped_filename {
            if let Some((size, mtime_ms)) = ncp_host::pak_file_stamp(mod_paks_dir, &fname) {
                state.pak_stamps.insert(
                    id.clone(),
                    ncp_host::PakStamp {
                        size_bytes: size,
                        mtime_ms,
                    },
                );
                dirty = true;
            }
        }
    }
    dirty
}

/// Report the NetcodePlus pak status for the current channel by re-verifying the
/// manifest, reconciling the recorded install against what's actually on disk
/// (so an already-present matching pak isn't re-offered), then diffing against
/// the channel's paks. Adopting a present pak persists the record; otherwise no
/// write.
#[tauri::command]
pub async fn pak_status(app: AppHandle) -> Result<PakStatusResult, String> {
    let (manifest, mut state, _, _) = fetch_verify(&app).await?;
    let channel = state.channel.clone();
    let paks_offered = manifest
        .channels
        .get(&channel)
        .is_some_and(|c| !c.paks.is_empty());

    // Reflect what's actually on disk before planning: forget paks whose file
    // was deleted (so they re-offer) and adopt any present pak that already
    // matches the manifest (so they're not re-downloaded). Persist only on change.
    if let (Some(ch), Some(dir)) = (manifest.channels.get(&channel), active_mod_paks_dir(&app)) {
        if reconcile_paks_with_disk(ch, &dir, &mut state) {
            let path = state_path(&app)?;
            ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;
        }
    }

    // Drop any opt-out of a pak the manifest now marks REQUIRED before planning.
    // The planner treats that combination as a hard error, so a stale opt-out
    // left over from a manifest where the pak was optional would make every
    // subsequent pak_status fail — self-heal instead of erroring at the user.
    if prune_required_opt_outs(&manifest, &channel, &mut state) {
        let path = state_path(&app)?;
        ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;
    }

    let plan = ncp_planner::plan(&manifest, &channel, &state.local_install, &state.opted_out)
        .map_err(|e| e.to_string())?;

    // Count only THIS channel's paks the user actually has on disk (recorded) —
    // not the raw global map — so the Play-gate picks "first-time" vs "out of
    // date" off the current channel, ignoring any unrelated leftover record.
    let installed_count = manifest.channels.get(&channel).map_or(0, |c| {
        c.paks
            .keys()
            .filter(|id| state.local_install.paks.contains_key(*id))
            .count()
    });

    // Unticking a pak stops us maintaining it; it does not delete what the
    // player already has. So opt-out removals are dropped here and never reach
    // the UI or `up_to_date` (see PakStatusResult::to_remove).
    let to_remove: Vec<PlanRemove> = plan
        .to_remove
        .iter()
        .filter(|a| !matches!(a.reason, ncp_planner::RemoveReason::OptedOut))
        .map(plan_remove)
        .collect();

    let mut catalogue: Vec<PakChoice> = manifest
        .channels
        .get(&channel)
        .map(|c| {
            c.paks
                .iter()
                .map(|(id, p)| PakChoice {
                    id: id.clone(),
                    filename: p.pak_filename.clone(),
                    version: p.version.to_string(),
                    size_bytes: p.size_bytes,
                    required: p.required,
                    opted_out: state.opted_out.contains(id),
                    installed: state.local_install.paks.contains_key(id),
                })
                .collect()
        })
        .unwrap_or_default();
    // Required first, then alphabetical — a stable order regardless of the
    // manifest's HashMap iteration order, which is not deterministic.
    catalogue.sort_by(|a, b| b.required.cmp(&a.required).then_with(|| a.id.cmp(&b.id)));

    Ok(PakStatusResult {
        channel,
        paks_offered,
        up_to_date: plan.to_download.is_empty() && to_remove.is_empty(),
        installed_count,
        to_download: plan.to_download.iter().map(plan_download).collect(),
        to_remove,
        keep_count: plan.to_keep.len(),
        total_download_bytes: plan.total_download_bytes(),
        catalogue,
    })
}

/// Remove from `state.opted_out` any id the channel now marks required (or that
/// the channel no longer offers at all). Returns `true` when the set changed and
/// the caller should persist. Keeps the launcher self-healing across a manifest
/// that promotes an optional pak to required.
fn prune_required_opt_outs(
    manifest: &ncp_manifest::Manifest,
    channel: &str,
    state: &mut ncp_host::LauncherState,
) -> bool {
    let Some(ch) = manifest.channels.get(channel) else {
        return false;
    };
    let before = state.opted_out.len();
    state
        .opted_out
        .retain(|id| ch.paks.get(id).is_some_and(|p| !p.required));
    state.opted_out.len() != before
}

/// Tick / untick one optional pak.
///
/// Unticking records the id in `opted_out`, which makes the planner stop
/// offering updates for it; the file already on disk is left alone. Ticking it
/// again resumes maintenance and re-downloads if it has since changed.
///
/// # Errors
/// Rejects an unknown pak id, and refuses to untick a pak the manifest marks
/// required — the planner would otherwise fail every later plan outright.
#[tauri::command]
pub async fn set_pak_opt_out(
    app: AppHandle,
    pak_id: String,
    opted_out: bool,
) -> Result<(), String> {
    let (manifest, mut state, _, _) = fetch_verify(&app).await?;
    let channel = state.channel.clone();
    let pak = manifest
        .channels
        .get(&channel)
        .and_then(|c| c.paks.get(&pak_id))
        .ok_or_else(|| format!("unknown pak '{pak_id}' in channel '{channel}'"))?;

    if opted_out && pak.required {
        return Err(format!("'{pak_id}' is required and cannot be turned off"));
    }

    let changed = if opted_out {
        state.opted_out.insert(pak_id)
    } else {
        state.opted_out.remove(&pak_id)
    };
    if changed {
        let path = state_path(&app)?;
        ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Map a planner [`ncp_planner::DownloadAction`] to the UI summary.
fn plan_download(a: &ncp_planner::DownloadAction) -> PlanDownload {
    PlanDownload {
        id: a.id.clone(),
        filename: a.manifest_pak.pak_filename.clone(),
        version: a.manifest_pak.version.to_string(),
        size_bytes: a.manifest_pak.size_bytes,
        reason: match a.reason {
            ncp_planner::DownloadReason::Missing => "missing",
            ncp_planner::DownloadReason::HashMismatch => "hash_mismatch",
        },
        required: a.manifest_pak.required,
    }
}

/// Map a planner [`ncp_planner::RemoveAction`] to the UI summary.
fn plan_remove(a: &ncp_planner::RemoveAction) -> PlanRemove {
    PlanRemove {
        id: a.id.clone(),
        filename: a.local_pak.pak_filename.clone(),
        reason: match a.reason {
            ncp_planner::RemoveReason::NotInChannel => "not_in_channel",
            ncp_planner::RemoveReason::OptedOut => "opted_out",
        },
    }
}

/// Per-pak outcome of an [`install_paks`] run.
#[derive(Debug, Serialize)]
pub struct PakInstallOutcome {
    /// Stable pak id.
    pub id: String,
    /// Filename acted on.
    pub filename: String,
    /// `"installed"` | `"removed"` | `"renamed"` | `"failed"`.
    pub result: &'static str,
    /// Human-readable detail (version installed, or the error).
    pub detail: String,
}

/// `pak-install-progress` event payload — coarse, per-pak progress so the UI can
/// show "Installing paks… (2 of 6: WipeoutMutator)". `done` counts paks finished
/// (downloaded + placed) before `filename` started.
#[derive(Clone, Serialize)]
struct PakInstallProgress {
    done: usize,
    total: usize,
    filename: String,
}

fn emit_pak_progress(app: &AppHandle, done: usize, total: usize, filename: &str) {
    use tauri::Emitter;
    let _ = app.emit(
        "pak-install-progress",
        PakInstallProgress {
            done,
            total,
            filename: filename.to_string(),
        },
    );
}

/// How many times to (re)try a single pak's download + install before giving up.
/// Covers a transient network drop or a brief filesystem lock — an AV scan, or
/// OneDrive syncing the paks dir while several large paks land at once (the dir
/// is under the user's Documents, which may be OneDrive-redirected). Three
/// attempts × `install_pak`'s internal ~1.5s rename backoff gives a lock ~4.5s to
/// clear, by which time the sibling paks have finished syncing.
const PAK_INSTALL_ATTEMPTS: usize = 3;

/// Per-run-unique staging filename for a pak download: `.<name>.incoming.<pid>.
/// <nanos>`. The nanos nonce means a verified-but-uninstalled staging file
/// orphaned by a killed prior process can never be mistaken — via the
/// `!staged.exists()` skip-download check — for a fresh download and installed
/// without re-verification, even if the OS reuses the PID. Mirrors `ncp_net`'s
/// own `.partial.<pid>.<nanos>` staging.
fn staging_name(pak_filename: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(".{pak_filename}.incoming.{}.{nanos}", std::process::id())
}

/// Best-effort removal of leftover `.<name>.incoming.*` staging files from a
/// prior interrupted install (a process killed between download and placement).
/// The frontend single-flights install_paks and the single-instance launcher
/// rules out a second process, so sweeping all of them at the start is safe — it
/// just keeps orphaned ~100 MB staging files from piling up in the paks dir.
fn sweep_pak_staging(mod_paks_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(mod_paks_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.contains(".incoming.") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Download `pak` (streaming SHA-256 + size verified against the signed manifest)
/// and place it under its canonical filename in `mod_paks_dir`, retrying a
/// transient failure up to [`PAK_INSTALL_ATTEMPTS`] times.
///
/// A *download* failure re-fetches. An *install* (rename) failure retries the
/// placement with the already-verified staged file still in hand — no
/// re-download — so a brief lock on the destination clears without re-pulling
/// ~120 MB. Returns `Ok(())` once the verified bytes are in place, or
/// `Err(detail)` with the last failure after exhausting the retries. Never leaves
/// a staging file behind.
async fn download_and_install_pak(
    client: &ncp_net::Client,
    pak: &ncp_manifest::ManifestPak,
    mod_paks_dir: &std::path::Path,
) -> std::result::Result<(), String> {
    // Stage as a sibling in the paks dir so the final rename is same-filesystem.
    // The per-run nonce means a stale staging file from a killed prior process is
    // never picked up as if it were this run's verified download.
    let staged = mod_paks_dir.join(staging_name(&pak.pak_filename));
    let mut last = String::new();
    for _ in 0..PAK_INSTALL_ATTEMPTS {
        // (Re)download only when we don't already hold a verified staged file —
        // so a retry after an install/rename lock doesn't re-fetch the bytes.
        if !staged.exists() {
            if let Err(e) =
                ncp_net::download(client, &pak.url, pak.sha256, pak.size_bytes, &staged).await
            {
                last = format!("download/verify failed: {e}");
                let _ = std::fs::remove_file(&staged);
                continue;
            }
        }
        match ncp_host::install_pak(&staged, mod_paks_dir, &pak.pak_filename) {
            Ok(()) => return Ok(()),
            // Keep the verified staged file so the next attempt retries the
            // placement (a brief OneDrive/AV lock on the dest clears) without
            // re-downloading; `install_pak` already backs off internally.
            Err(e) => last = format!("install failed: {e}"),
        }
    }
    let _ = std::fs::remove_file(&staged);
    Err(last)
}

/// Bring the local NetcodePlus paks into agreement with the signed manifest:
/// download + install everything `plan` says is missing or stale, rename a pak
/// the manifest renamed, and remove paks no longer in the channel (or opted
/// out). Records each change in the persisted local-install snapshot.
///
/// **Refuses while UT4 is running** — the engine holds an open handle on every
/// mounted pak, so a replace would fail with a sharing violation. The PLAY-gate
/// calls this with the game closed (it runs *before* launch), and we re-check in
/// Rust so a stale frontend can't drive a doomed write.
///
/// Each pak is independent and is retried a few times on a transient failure
/// (see [`download_and_install_pak`]) before it records a `"failed"` outcome; a
/// failure on one never aborts the rest, and successful changes are still
/// persisted — so a Play-gate "Install & Play" proceeds with whatever installed,
/// and any still-failed pak is picked up on the next run (no manual re-click for
/// a one-off blip).
#[tauri::command]
pub async fn install_paks(app: AppHandle) -> Result<Vec<PakInstallOutcome>, String> {
    let (manifest, mut state, _, _) = fetch_verify(&app).await?;
    let channel = state.channel.clone();

    // A mounted pak is locked — refuse rather than fight the file lock.
    if crate::commands::shipping_client_running() {
        return Err(
            "Close Unreal Tournament first — its content paks can't be updated while it's running."
                .into(),
        );
    }

    let Some(mod_paks_dir) = active_mod_paks_dir(&app) else {
        return Err("Couldn't locate your Documents folder to install paks into.".into());
    };
    // Clear any leftover staging files from an interrupted prior install.
    sweep_pak_staging(&mod_paks_dir);

    let mut state_dirty = false;
    // Reconcile with disk first: forget deleted / overwritten paks (so they
    // re-download) and adopt already-present matching ones (so a cold install
    // doesn't re-pull a pak the user already has).
    if let Some(ch) = manifest.channels.get(&channel) {
        if reconcile_paks_with_disk(ch, &mod_paks_dir, &mut state) {
            state_dirty = true;
        }
    }

    let plan = ncp_planner::plan(&manifest, &channel, &state.local_install, &state.opted_out)
        .map_err(|e| e.to_string())?;

    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let mut outcomes: Vec<PakInstallOutcome> = Vec::new();

    // 1. Renames — the planner's "same content, new filename" keep case. Cheap
    //    (no download): rename in place and fix the recorded filename.
    for keep in &plan.to_keep {
        if keep.local_pak.pak_filename == keep.manifest_pak.pak_filename {
            continue;
        }
        match ncp_host::rename_pak(
            &mod_paks_dir,
            &keep.local_pak.pak_filename,
            &keep.manifest_pak.pak_filename,
        ) {
            Ok(()) => {
                if let Some(rec) = state.local_install.paks.get_mut(&keep.id) {
                    rec.pak_filename = keep.manifest_pak.pak_filename.clone();
                }
                state_dirty = true;
                outcomes.push(PakInstallOutcome {
                    id: keep.id.clone(),
                    filename: keep.manifest_pak.pak_filename.clone(),
                    result: "renamed",
                    detail: format!("renamed from {}", keep.local_pak.pak_filename),
                });
            }
            Err(e) => outcomes.push(PakInstallOutcome {
                id: keep.id.clone(),
                filename: keep.manifest_pak.pak_filename.clone(),
                result: "failed",
                detail: format!("rename failed: {e}"),
            }),
        }
    }

    // 2. Downloads — verify against the signed sha256 + size, then place the
    //    verified file under its canonical name.
    //    A pak goes in after the paks it depends on (`install_order`), and not
    //    at all in this run if one of those failed: its new copy may count on
    //    files that now live in the other pak, so the old copy stays until
    //    both can be current. The next run picks it up again.
    let total = plan.to_download.len();
    let mut failed = std::collections::HashSet::<String>::new();
    for (i, action) in plan.install_order().into_iter().enumerate() {
        let pak = &action.manifest_pak;
        emit_pak_progress(&app, i, total, &pak.pak_filename);

        if let Some(dep) = action.blocked_by(&failed) {
            let needs = manifest
                .channels
                .get(&channel)
                .and_then(|ch| ch.paks.get(dep))
                .map_or(dep, |p| p.pak_filename.as_str());
            failed.insert(action.id.clone());
            outcomes.push(PakInstallOutcome {
                id: action.id.clone(),
                filename: pak.pak_filename.clone(),
                result: "failed",
                detail: format!("left as it was: it needs {needs}, which could not be installed"),
            });
            continue;
        }

        match download_and_install_pak(&client, pak, &mod_paks_dir).await {
            Ok(()) => {
                state.local_install.paks.insert(
                    action.id.clone(),
                    ncp_planner::LocalPak {
                        pak_filename: pak.pak_filename.clone(),
                        version: pak.version.clone(),
                        sha256: pak.sha256,
                    },
                );
                // Stamp the just-written file (size + mtime) so a later in-place
                // overwrite by a server redirect is caught without re-hashing.
                if let Some((size, mtime_ms)) =
                    ncp_host::pak_file_stamp(&mod_paks_dir, &pak.pak_filename)
                {
                    state.pak_stamps.insert(
                        action.id.clone(),
                        ncp_host::PakStamp {
                            size_bytes: size,
                            mtime_ms,
                        },
                    );
                }
                state_dirty = true;
                outcomes.push(PakInstallOutcome {
                    id: action.id.clone(),
                    filename: pak.pak_filename.clone(),
                    result: "installed",
                    detail: format!("v{}", pak.version),
                });
            }
            Err(detail) => {
                failed.insert(action.id.clone());
                outcomes.push(PakInstallOutcome {
                    id: action.id.clone(),
                    filename: pak.pak_filename.clone(),
                    result: "failed",
                    detail,
                });
            }
        }
    }
    emit_pak_progress(&app, total, total, "");

    // 3. Removes — paks GONE FROM THE CHANNEL only.
    //
    // An opt-out is not a delete: unticking a pak means "stop maintaining this",
    // and the copy already on disk stays because the player's hub may still be
    // serving that exact version. Deleting it would break them on that hub for a
    // choice that reads as "don't bother me about updates".
    for action in plan
        .to_remove
        .iter()
        .filter(|a| !matches!(a.reason, ncp_planner::RemoveReason::OptedOut))
    {
        match ncp_host::remove_pak(&mod_paks_dir, &action.local_pak.pak_filename) {
            Ok(()) => {
                state.local_install.paks.remove(&action.id);
                state.pak_stamps.remove(&action.id);
                state_dirty = true;
                outcomes.push(PakInstallOutcome {
                    id: action.id.clone(),
                    filename: action.local_pak.pak_filename.clone(),
                    result: "removed",
                    detail: "no longer in channel".into(),
                });
            }
            Err(e) => outcomes.push(PakInstallOutcome {
                id: action.id.clone(),
                filename: action.local_pak.pak_filename.clone(),
                result: "failed",
                detail: format!("remove failed: {e}"),
            }),
        }
    }

    if state_dirty {
        // Persist the pak changes WITHOUT clobbering anything written during this
        // (multi-minute) install: re-read the current state and overwrite only the
        // pak fields, rather than saving this command's minutes-old whole-state
        // snapshot — which would silently revert a login, a presence toggle, or a
        // focus-triggered pak_status that wrote state meanwhile. install_paks is
        // authoritative for the current channel's pak records, so its view of
        // local_install + pak_stamps is the one to keep.
        let path = state_path(&app)?;
        let mut fresh = ncp_host::state::read(&path)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        fresh.local_install = state.local_install;
        fresh.pak_stamps = state.pak_stamps;
        ncp_host::state::write(&path, &fresh).map_err(|e| e.to_string())?;
    }

    Ok(outcomes)
}

/// Remove ONE launcher-installed pak from `DownloadedPaks` on demand — the
/// "revert so the hub can serve its own version" UI action. Drops the file and
/// forgets the recorded install so the next server that offers this content is
/// free to send its own copy.
///
/// **Refuses while UT4 is running** — the same file-lock reason `install_paks`
/// refuses: the engine holds an open handle on every mounted pak, so a delete
/// would fail with a sharing violation.
///
/// Idempotent: if `pak_id` isn't in the local-install snapshot it's already
/// gone, so this returns `Ok(())` without touching disk.
#[tauri::command]
pub async fn remove_installed_pak(app: AppHandle, pak_id: String) -> Result<(), String> {
    let path = state_path(&app)?;
    let mut state = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();

    // Not recorded as installed by the launcher — treat as already-removed so a
    // double-click / stale UI can't error.
    let Some(local) = state.local_install.paks.get(&pak_id) else {
        return Ok(());
    };
    let filename = local.pak_filename.clone();

    // A mounted pak is locked — refuse rather than fight the file lock.
    if crate::commands::shipping_client_running() {
        return Err("Close UT4 to change content paks.".into());
    }

    let Some(mod_paks_dir) = active_mod_paks_dir(&app) else {
        return Err("Couldn't locate your Documents folder to remove the pak from.".into());
    };

    ncp_host::remove_pak(&mod_paks_dir, &filename).map_err(|e| e.to_string())?;

    state.local_install.paks.remove(&pak_id);
    state.pak_stamps.remove(&pak_id);
    ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;

    Ok(())
}

// ===================================================================
// Plugin update (NetcodePlus) — across ALL detected installs.
// ===================================================================

/// The plugin status of one detected install, for the UI.
#[derive(Debug, Serialize)]
pub struct PluginInstallStatus {
    /// Install root path (the key used in state's `installed_plugins`).
    pub root: String,
    /// `"none"` | `"install"` | `"update"` | `"up_to_date"` | `"downgrade_blocked"`
    /// — the [`ncp_planner::PluginAction`] discriminant for this install.
    pub action: &'static str,
    /// Build number currently recorded as installed here, if any.
    pub installed_version: Option<u32>,
    /// Build number the manifest offers (None when the channel has no plugin).
    pub available_version: Option<u32>,
    /// Whether a well-formed `Plugins/NetcodePlus/` folder is on disk right now.
    /// Lets the UI tell a hand-installed (present but unrecorded → `action ==
    /// "install"`) plugin apart from a genuinely missing one, so it can verify
    /// the on-disk bytes instead of nagging "not installed". See `verify_plugin`.
    pub present: bool,
    /// Whether this install has a content-fingerprint baseline recorded (so drift
    /// can be checked locally). `false` for a hand-install (no record) or a record
    /// written before fingerprints existed — the UI runs `verify_plugin` once for
    /// a present-but-unbaselined install to establish ground truth.
    pub baselined: bool,
}

/// Overall plugin status across all installs, for the UI's plugin card.
#[derive(Debug, Serialize)]
pub struct PluginStatusResult {
    /// `true` when the current channel advertises a plugin at all.
    pub plugin_offered: bool,
    /// The offered build number, if any.
    pub available_version: Option<u32>,
    /// Per-install status (one entry per detected UT4 install).
    pub installs: Vec<PluginInstallStatus>,
    /// `true` when at least one install needs an install/update.
    pub any_update_needed: bool,
    /// Release-notes URL for the offered build (the manifest entry's
    /// `notes_url`), if it carries one. The UI shows a "what's new" link when
    /// an install/update is pending; `None` → the UI falls back to the
    /// plugin's releases page.
    pub notes_url: Option<String>,
}

/// Map a [`ncp_planner::PluginAction`] to its UI discriminant + the installed
/// version it carries (if any).
fn plugin_action_str(a: &ncp_planner::PluginAction) -> &'static str {
    use ncp_planner::PluginAction::*;
    match a {
        None => "none",
        Install { .. } => "install",
        Update { .. } => "update",
        UpToDate { .. } => "up_to_date",
        DowngradeBlocked { .. } => "downgrade_blocked",
    }
}

/// Resolve the install roots to act on. When the webview supplies its known
/// install roots (`state.installs`, which includes a manually-picked install
/// that auto-detection can't find), validate each through `check_install` — so
/// we only ever act on a real UT4 tree, never an arbitrary path — and
/// de-duplicate on the canonical root. With no roots (older frontend / empty
/// list), fall back to auto-detection, preserving the original behaviour.
fn resolve_roots(roots: Option<Vec<String>>) -> Vec<std::path::PathBuf> {
    match roots {
        Some(rs) if !rs.is_empty() => {
            let Some(mod_paks_dir) = ncp_host::default_mod_paks_dir() else {
                return Vec::new();
            };
            let mut out: Vec<std::path::PathBuf> = Vec::new();
            for r in rs {
                if let Some(install) =
                    ncp_host::check_install(std::path::Path::new(&r), mod_paks_dir.clone())
                {
                    if !out.contains(&install.root) {
                        out.push(install.root);
                    }
                }
            }
            out
        }
        _ => ncp_host::detect_installs()
            .into_iter()
            .map(|d| d.install.root)
            .collect(),
    }
}

/// Decide the plugin action for one install against the verified channel,
/// without doing any I/O beyond the on-disk folder check.
fn decide_for_install(
    channel: Option<&ncp_manifest::Channel>,
    root: &std::path::Path,
    state: &ncp_host::LauncherState,
) -> ncp_planner::PluginAction {
    let manifest_plugin = channel.and_then(|c| c.plugin.as_ref());
    let folder_present = matches!(
        ncp_host::netcodeplus_status(root),
        ncp_host::NetcodePlusStatus::Installed
    );
    let recorded = state
        .installed_plugins
        .get(&root.to_string_lossy().to_string());
    // Fingerprint the on-disk plugin only when there's a record to validate and
    // the folder is present — so a hand-swapped build is caught (its bytes no
    // longer match what we installed) without hashing files on a fresh install.
    let on_disk_hash = if folder_present && recorded.is_some() {
        ncp_host::plugin_content_hash(root)
    } else {
        None
    };
    ncp_planner::plan_plugin(
        manifest_plugin,
        folder_present,
        recorded,
        on_disk_hash.as_deref(),
    )
}

/// Report the NetcodePlus plugin status for every detected install, by
/// re-verifying the manifest and diffing each install's recorded/​on-disk state
/// against the channel's plugin entry. Read-only (no download, no write).
#[tauri::command]
pub async fn plugin_status(
    app: AppHandle,
    roots: Option<Vec<String>>,
) -> Result<PluginStatusResult, String> {
    let (manifest, state, _, _) = fetch_verify(&app).await?;
    let channel = manifest.channels.get(&state.channel);
    let entry = channel.and_then(|c| c.plugin.as_ref());
    let available_version = entry.map(|e| e.version);
    let notes_url = entry.and_then(|e| e.notes_url.clone());

    let installs: Vec<PluginInstallStatus> = resolve_roots(roots)
        .into_iter()
        .map(|root| {
            let action = decide_for_install(channel, &root, &state);
            let recorded = state
                .installed_plugins
                .get(&root.to_string_lossy().to_string());
            let installed_version = recorded.map(|p| p.version);
            let baselined = recorded.is_some_and(|p| p.content_hash.is_some());
            let present = matches!(
                ncp_host::netcodeplus_status(&root),
                ncp_host::NetcodePlusStatus::Installed
            );
            PluginInstallStatus {
                root: root.to_string_lossy().into_owned(),
                action: plugin_action_str(&action),
                installed_version,
                available_version,
                present,
                baselined,
            }
        })
        .collect();

    let any_update_needed = installs
        .iter()
        .any(|i| matches!(i.action, "install" | "update"));

    Ok(PluginStatusResult {
        plugin_offered: entry.is_some(),
        available_version,
        installs,
        any_update_needed,
        notes_url,
    })
}

/// Result of an [`install_plugin`] run, per install.
#[derive(Debug, Serialize)]
pub struct PluginInstallOutcome {
    /// Install root acted on.
    pub root: String,
    /// `"installed"` | `"skipped"` (already up to date / no plugin / downgrade
    /// blocked) | `"failed"`.
    pub result: &'static str,
    /// Human-readable detail (version installed, why skipped, or the error).
    pub detail: String,
}

/// Install or update the NetcodePlus plugin in **every** detected install that
/// needs it.
///
/// Re-verifies the manifest in Rust (never trusts a prior call), then for each
/// detected install decides via [`ncp_planner::plan_plugin`]. For installs that
/// need it, downloads the plugin ZIP (streaming SHA-256 + size verified against
/// the signed manifest), extracts it with the zip-slip-guarded installer, and
/// records the per-root install state. Up-to-date / downgrade-blocked / no-op
/// installs are skipped. A failure on one install does not abort the others.
///
/// `force` = a user-triggered **Reinstall**: re-extract the manifest's plugin
/// even into installs the launcher already considers up-to-date (or would refuse
/// as a downgrade). This is the repair path for a hand-swapped or corrupted
/// on-disk plugin the version record can't see. Channels that offer no plugin
/// are still skipped (there is nothing to reinstall).
#[tauri::command]
pub async fn install_plugin(
    app: AppHandle,
    roots: Option<Vec<String>>,
    force: bool,
) -> Result<Vec<PluginInstallOutcome>, String> {
    use ncp_planner::PluginAction;

    let (manifest, mut state, manifest_json, signatures) = fetch_verify(&app).await?;
    let channel = manifest.channels.get(&state.channel);
    let Some(entry) = channel.and_then(|c| c.plugin.as_ref()).cloned() else {
        return Err("This channel does not offer a NetcodePlus plugin.".into());
    };

    // Don't swap the plugin out from under a running game: the moved-aside copy
    // (`.NetcodePlus.old.*`) stays file-locked until UT4 exits, so the cleanup
    // can't remove it and the leftover lingers (often admin-owned, in Program
    // Files). Refuse up front — mirrors the pak-install guard.
    if crate::commands::shipping_client_running() {
        return Err("Close UT4 to update the NetcodePlus plugin.".into());
    }

    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    // Stage the download once in a temp dir; the same verified ZIP is reused for
    // every install that needs it (all installs get identical bytes).
    let tmp_dir = std::env::temp_dir();
    let zip_path = tmp_dir.join(format!("ncp-plugin-{}.zip", std::process::id()));

    let mut outcomes: Vec<PluginInstallOutcome> = Vec::new();
    let mut downloaded = false;
    let mut state_dirty = false;
    // Roots whose user-level install hit access-denied (Program Files etc.) —
    // batched into ONE elevated pass after the user-writable installs.
    let mut needs_elevation: Vec<std::path::PathBuf> = Vec::new();
    // What the user-level install said for each of those roots, in the same
    // order — kept so a failed elevated pass can report both attempts.
    let mut denied_detail: Vec<String> = Vec::new();

    for root in resolve_roots(roots) {
        let root_key = root.to_string_lossy().to_string();
        let action = decide_for_install(channel, &root, &state);

        match action {
            PluginAction::UpToDate { version } if !force => outcomes.push(PluginInstallOutcome {
                root: root_key,
                result: "skipped",
                detail: format!("already up to date (build {version})"),
            }),
            PluginAction::None => outcomes.push(PluginInstallOutcome {
                root: root_key,
                result: "skipped",
                detail: "channel offers no plugin".into(),
            }),
            PluginAction::DowngradeBlocked { installed, offered } if !force => {
                outcomes.push(PluginInstallOutcome {
                    root: root_key,
                    result: "skipped",
                    detail: format!(
                    "installed build {installed} is newer than offered {offered} — not downgrading"
                ),
                })
            }
            // Install / Update — or a forced Reinstall over an up-to-date or
            // downgrade-blocked install. The body installs `entry` (the manifest's
            // plugin) regardless of which action routed here.
            _ => {
                // Download once, lazily, on the first install that needs it.
                if !downloaded {
                    if let Err(e) = ncp_net::download(
                        &client,
                        &entry.url,
                        entry.sha256,
                        entry.size_bytes,
                        &zip_path,
                    )
                    .await
                    {
                        // A download/verify failure is fatal for the whole run —
                        // no install can proceed without verified bytes.
                        let _ = std::fs::remove_file(&zip_path);
                        return Err(format!("plugin download/verify failed: {e}"));
                    }
                    downloaded = true;
                }
                match ncp_host::install_plugin_zip(&zip_path, &root) {
                    Ok(()) => {
                        state.installed_plugins.insert(
                            root_key.clone(),
                            ncp_planner::InstalledPlugin {
                                version: entry.version,
                                sha256: entry.sha256,
                                // Fingerprint the just-installed bytes so a later
                                // hand-swap to a different build is detectable.
                                content_hash: ncp_host::plugin_content_hash(&root),
                            },
                        );
                        state_dirty = true;
                        outcomes.push(PluginInstallOutcome {
                            root: root_key,
                            result: "installed",
                            detail: format!("build {}", entry.version),
                        });
                    }
                    // Access-denied = a protected location (Program Files). Defer
                    // to one elevated pass rather than failing; any other error is
                    // a genuine failure for this root.
                    Err(e) if is_permission_denied(&e) => {
                        denied_detail.push(e.to_string());
                        needs_elevation.push(root.clone());
                    }
                    Err(e) => {
                        // A filesystem failure that is not a permission denial is
                        // most often a file in use; name the program if Windows
                        // can.
                        let mut detail = e.to_string();
                        if matches!(e, ncp_host::PluginInstallError::Io(_)) {
                            if let Some(names) =
                                plugin_file_holders(&root).filter(|n| !n.is_empty())
                            {
                                detail.push_str(&format!(
                                    ". These programs have one of the plugin's files open: {}. \
                                     Close them and try again.",
                                    names.join(", ")
                                ));
                            }
                        }
                        outcomes.push(PluginInstallOutcome {
                            root: root_key,
                            result: "failed",
                            detail,
                        });
                    }
                }
            }
        }
    }

    // Elevated pass: one UAC prompt installs the plugin into every protected
    // root at once. The elevated child re-verifies the ZIP's SHA-256 itself.
    if !needs_elevation.is_empty() {
        // Stage the already-verified manifest + signatures as files for the
        // elevated child to re-verify against the trust root itself (it must not
        // trust a caller-supplied hash). Public data; removed right after.
        let staged =
            crate::elevated::StagedManifest::write("ncp-elev", &manifest_json, &signatures);
        let elevate_result = match &staged {
            Ok(staged) => elevate_install(&zip_path, staged, &state.channel, &needs_elevation),
            Err(e) => Err(AdminInstallFailure::NotRun(format!(
                "could not stage the manifest for the administrator install: {e}"
            ))),
        };
        drop(staged);
        match elevate_result {
            Ok(()) => {
                for root in &needs_elevation {
                    state.installed_plugins.insert(
                        root.to_string_lossy().to_string(),
                        ncp_planner::InstalledPlugin {
                            version: entry.version,
                            sha256: entry.sha256,
                            content_hash: ncp_host::plugin_content_hash(root),
                        },
                    );
                    state_dirty = true;
                    outcomes.push(PluginInstallOutcome {
                        root: root.to_string_lossy().into_owned(),
                        result: "installed",
                        detail: format!("build {} (administrator)", entry.version),
                    });
                }
            }
            Err(failure) => {
                // Only a pass that ran and failed on a folder is worth asking
                // "what has this folder's files open" about.
                let ran_and_failed_on_a_folder = matches!(
                    &failure,
                    AdminInstallFailure::Reported { code, .. } if *code < ADMIN_STOPPED_EARLY
                );
                for (root, normal_attempt) in needs_elevation.iter().zip(&denied_detail) {
                    let holders = if ran_and_failed_on_a_folder {
                        plugin_file_holders(root)
                    } else {
                        None
                    };
                    outcomes.push(PluginInstallOutcome {
                        root: root.to_string_lossy().into_owned(),
                        result: "failed",
                        detail: blocked_install_detail(
                            root,
                            normal_attempt,
                            &failure,
                            holders.as_deref(),
                        ),
                    });
                }
            }
        }
    }

    // Clean up the staged download and persist any recorded installs.
    let _ = std::fs::remove_file(&zip_path);
    if state_dirty {
        let path = state_path(&app)?;
        ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;
    }

    Ok(outcomes)
}

/// Result of a [`verify_plugin`] run, per install.
#[derive(Debug, Serialize)]
pub struct PluginVerifyOutcome {
    /// Install root acted on.
    pub root: String,
    /// `"current"` (on-disk bytes are the manifest build), `"outdated"` (present
    /// but a different/older build → an update is needed), `"skipped"` (already
    /// verified, or nothing on disk), or `"failed"`. Either way a fingerprint
    /// baseline is recorded so subsequent checks are local (no download).
    pub result: &'static str,
    /// Human-readable detail.
    pub detail: String,
}

/// The build number to record when baselining a present install: the manifest
/// build when the on-disk bytes match it, otherwise any prior recorded build — so
/// a genuinely-newer local build isn't clobbered down (which would defeat
/// [`ncp_planner::PluginAction::DowngradeBlocked`]) and we never assert an
/// unverified build downstream (e.g. the PUG bot's reported client build).
fn baseline_version(matches: bool, manifest_version: u32, prior_version: Option<u32>) -> u32 {
    if matches {
        manifest_version
    } else {
        prior_version.unwrap_or(manifest_version)
    }
}

#[cfg(test)]
mod baseline_version_tests {
    use super::baseline_version;

    #[test]
    fn keeps_a_newer_local_build_and_doesnt_fabricate() {
        // On-disk bytes ARE the manifest build → record it.
        assert_eq!(baseline_version(true, 327, Some(325)), 327);
        assert_eq!(baseline_version(true, 327, None), 327);
        // Mismatch → keep a prior version, incl. a NEWER local build (so
        // DowngradeBlocked survives) and an older one stays honestly old.
        assert_eq!(baseline_version(false, 327, Some(328)), 328);
        assert_eq!(baseline_version(false, 327, Some(325)), 325);
        // Mismatch, no prior (a fresh hand-install) → the manifest build is the
        // only number we have; plan_plugin reports it as an update anyway.
        assert_eq!(baseline_version(false, 327, None), 327);
    }
}

/// Establish a content-fingerprint baseline for a present NetcodePlus install the
/// launcher can't yet vouch for — one it never installed (no record), or one
/// recorded before fingerprints existed (a legacy record). Without this, a build
/// hand-swapped to an OLDER one whose recorded ZIP digest still "matches" the
/// manifest reads as falsely up to date, and a hand-installed CURRENT build reads
/// as falsely "not installed".
///
/// Downloads the manifest-pinned ZIP ONCE (streaming SHA-256 + size verified —
/// the same trust path as install), derives the build's EXPECTED on-disk
/// fingerprint from it ([`ncp_host::plugin_zip_content_hash`]), and records that
/// as each install's baseline `{version, sha256, content_hash = expected}`.
/// [`ncp_planner::plan_plugin`] then reports up to date when the on-disk bytes
/// match the baseline and "update" when they don't — so an outdated swap shows as
/// outdated and a current manual install as current, both on first launch with no
/// reinstall. The installed FILES are never touched, only the launcher's record.
/// Installs already baselined to the current build, or with no folder on disk, are
/// skipped (no download for them).
#[tauri::command]
pub async fn verify_plugin(
    app: AppHandle,
    roots: Option<Vec<String>>,
) -> Result<Vec<PluginVerifyOutcome>, String> {
    let (manifest, mut state, _, _) = fetch_verify(&app).await?;
    let channel = manifest.channels.get(&state.channel);
    let Some(entry) = channel.and_then(|c| c.plugin.as_ref()).cloned() else {
        return Ok(Vec::new()); // channel offers no plugin → nothing to verify
    };

    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let zip_path = std::env::temp_dir().join(format!("ncp-verify-{}.zip", std::process::id()));

    let mut outcomes: Vec<PluginVerifyOutcome> = Vec::new();
    let mut downloaded = false;
    // The build's expected on-disk fingerprint, derived from the verified ZIP once.
    let mut expected_hash: Option<String> = None;
    let mut state_dirty = false;

    for root in resolve_roots(roots) {
        let root_key = root.to_string_lossy().to_string();

        // Only a present, well-formed folder can be verified; a missing one is a
        // genuine install (don't download just to "verify" nothing).
        if !matches!(
            ncp_host::netcodeplus_status(&root),
            ncp_host::NetcodePlusStatus::Installed
        ) {
            outcomes.push(PluginVerifyOutcome {
                root: root_key,
                result: "skipped",
                detail: "no NetcodePlus folder on disk".into(),
            });
            continue;
        }
        // Already baselined to the current build → nothing to prove. It has a
        // fingerprint AND that build is the manifest's, so plan_plugin tracks any
        // later drift locally from here, no download.
        if state
            .installed_plugins
            .get(&root_key)
            .is_some_and(|rec| rec.sha256 == entry.sha256 && rec.content_hash.is_some())
        {
            outcomes.push(PluginVerifyOutcome {
                root: root_key,
                result: "skipped",
                detail: "already verified".into(),
            });
            continue;
        }

        // Download the verified ZIP lazily, once, and derive the build's EXPECTED
        // on-disk fingerprint from it.
        if !downloaded {
            if let Err(e) = ncp_net::download(
                &client,
                &entry.url,
                entry.sha256,
                entry.size_bytes,
                &zip_path,
            )
            .await
            {
                let _ = std::fs::remove_file(&zip_path);
                return Err(format!("plugin download/verify failed: {e}"));
            }
            downloaded = true;
            expected_hash = ncp_host::plugin_zip_content_hash(&zip_path);
        }

        // We need the build's expected fingerprint to baseline. If the ZIP
        // couldn't be fingerprinted (shouldn't happen for a signed, verified
        // plugin ZIP), DON'T record a content_hash:None baseline — that would
        // read as "up to date" without ever proving content. Skip and leave the
        // install unbaselined so a later run retries.
        let Some(expected) = expected_hash.clone() else {
            outcomes.push(PluginVerifyOutcome {
                root: root_key,
                result: "failed",
                detail: "could not read the plugin ZIP fingerprint".into(),
            });
            continue;
        };

        // Record the build's EXPECTED fingerprint as this install's baseline.
        // plan_plugin reports up to date iff the on-disk bytes match it, so an
        // install hand-swapped to an older build (recorded ZIP digest still
        // "matches" the manifest) now reads as outdated rather than up to date.
        let matches = ncp_host::plugin_matches_zip(&zip_path, &root).unwrap_or(false);
        // Record the manifest build number ONLY when the on-disk bytes are it.
        // Otherwise keep any prior recorded version: don't assert a build for bytes
        // we've proven are NOT it (a fabricated build would be forwarded to the PUG
        // bot), and don't clobber a genuinely-newer local build down to the
        // manifest's (which would silently defeat the DowngradeBlocked guard).
        let prior_version = state.installed_plugins.get(&root_key).map(|r| r.version);
        let version = baseline_version(matches, entry.version, prior_version);
        state.installed_plugins.insert(
            root_key.clone(),
            ncp_planner::InstalledPlugin {
                version,
                sha256: entry.sha256,
                content_hash: Some(expected),
            },
        );
        state_dirty = true;
        outcomes.push(PluginVerifyOutcome {
            root: root_key,
            result: if matches { "current" } else { "outdated" },
            detail: if matches {
                format!("on-disk plugin is build {}", entry.version)
            } else {
                format!(
                    "on-disk plugin is not build {} — update needed",
                    entry.version
                )
            },
        });
    }

    let _ = std::fs::remove_file(&zip_path);
    if state_dirty {
        let path = state_path(&app)?;
        ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;
    }
    Ok(outcomes)
}

/// Whether a plugin-install error is an OS permission denial (the signal that a
/// root lives in a protected location and needs elevation).
///
/// Checks both the portable `PermissionDenied` kind AND the raw Windows
/// `ERROR_ACCESS_DENIED` (5), because `fs::rename` / `remove_dir_all` on a
/// protected dir don't always map to the portable kind — we must not misclassify
/// a Program Files denial as a hard failure (it would skip elevation).
pub(crate) fn is_permission_denied(e: &ncp_host::PluginInstallError) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    matches!(
        e,
        ncp_host::PluginInstallError::Io(io)
            if io.kind() == std::io::ErrorKind::PermissionDenied
                || io.raw_os_error() == Some(ERROR_ACCESS_DENIED)
    )
}

/// Run the elevated install helper for `roots` (one UAC prompt). Re-launches
/// this exe with `--elevated-install`, passing the verified ZIP plus the signed
/// manifest + detached signatures (as file paths) and the channel. The elevated
/// child re-verifies the manifest against the compiled-in trust root itself and
/// takes the expected hash from the verified manifest, so it trusts none of
/// these arguments for integrity — they only tell it *what* to verify. Returns
/// `Ok(())` only if the child reports every root installed (exit code 0). A
/// non-zero exit comes back with the reason the child logged, when the parent
/// can read it; a declined prompt or a launch failure comes back as a
/// ready-made sentence.
fn elevate_install(
    zip_path: &std::path::Path,
    staged: &crate::elevated::StagedManifest,
    channel: &str,
    roots: &[std::path::PathBuf],
) -> std::result::Result<(), AdminInstallFailure> {
    let exe = std::env::current_exe()
        .map_err(|e| AdminInstallFailure::NotRun(format!("cannot locate launcher exe: {e}")))?;
    let mut args = vec![
        "--elevated-install".to_string(),
        "--zip".to_string(),
        zip_path.to_string_lossy().into_owned(),
        "--channel".to_string(),
        channel.to_string(),
    ];
    args.extend(staged.args());
    for root in roots {
        args.push("--root".to_string());
        args.push(root.to_string_lossy().into_owned());
    }
    // The child's log is only this run's if it was written after this point.
    let started = std::time::SystemTime::now();
    match ncp_host::run_elevated(&exe, &args) {
        Ok(0) => Ok(()),
        Ok(code) => {
            let log_path = crate::elevated::install_log_path();
            Err(AdminInstallFailure::Reported {
                code,
                lines: crate::elevated::fresh_failure_lines(&log_path, started),
                log_path,
            })
        }
        Err(ncp_host::ElevateError::Cancelled) => Err(AdminInstallFailure::NotRun(
            "you declined the administrator prompt, so the protected install \
                 was not updated"
                .to_string(),
        )),
        Err(e) => Err(AdminInstallFailure::NotRun(e.to_string())),
    }
}

/// Why the administrator pass did not install the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AdminInstallFailure {
    /// It never ran (the prompt was declined, or it could not be started). The
    /// string is the whole user-facing reason.
    NotRun(String),
    /// It ran and exited non-zero.
    Reported {
        /// Exit code: the number of install folders that failed, or 125 when it
        /// stopped before installing anything (it could not verify its inputs).
        code: u32,
        /// What it logged about the failure. `None` when the parent found no log
        /// from this run — typically because the prompt was approved with a
        /// different account, whose temp folder holds the log.
        lines: Option<Vec<String>>,
        /// Where the parent looked for the log.
        log_path: std::path::PathBuf,
    },
}

/// Exit code the administrator pass uses when it stops before installing
/// anything (see `elevated::run_elevated_install`).
const ADMIN_STOPPED_EARLY: u32 = 125;

/// The failure text for one install folder whose normal install was refused
/// and whose administrator install did not succeed either.
///
/// It replaces a fixed "close Unreal Tournament and any File Explorer window"
/// guess with what actually happened: the step and path each attempt was
/// refused on, and — when Windows can say — the programs that have one of the
/// plugin's files open. What to do comes first, the details after it.
///
/// `normal_attempt` is the error from the unelevated install. `holders` is the
/// answer to "which programs have a file open in the plugin folder": `None` when
/// that could not be asked, an empty list when it was asked and none was found.
pub(crate) fn blocked_install_detail(
    root: &std::path::Path,
    normal_attempt: &str,
    failure: &AdminInstallFailure,
    holders: Option<&[String]>,
) -> String {
    let (code, lines, log_path) = match failure {
        AdminInstallFailure::NotRun(reason) => return reason.clone(),
        AdminInstallFailure::Reported {
            code,
            lines,
            log_path,
        } => (*code, lines.as_deref(), log_path),
    };

    if code >= ADMIN_STOPPED_EARLY {
        return match lines {
            Some(lines) => format!(
                "the administrator install stopped before installing anything: {}",
                lines.join("; ")
            ),
            None => format!(
                "the administrator install stopped before installing anything, and its log \
                 was not found at {}",
                log_path.display()
            ),
        };
    }

    // The child labels each line with the folder it is about; keep this
    // folder's lines and drop the label. If none carries the label, show all.
    let root_text = root.to_string_lossy();
    let admin_reason = lines.map(|lines| {
        let label = format!("{root_text}: ");
        let mine: Vec<&str> = lines
            .iter()
            .filter(|l| l.contains(root_text.as_ref()))
            .map(|l| l.strip_prefix(label.as_str()).unwrap_or(l))
            .collect();
        if mine.is_empty() {
            lines.join("; ")
        } else {
            mine.join("; ")
        }
    });

    let mut out = String::from("the plugin folder could not be replaced, even as administrator.");

    // Whether the administrator pass is known to have been refused a write. A
    // folder it declined to touch is not a blocked write — its own line is the
    // explanation — and when its log is missing we do not know either way.
    let admin_write_refused = admin_reason.as_deref().map(|r| r.contains("I/O error"));
    match holders {
        // A program holding a plugin file is a fact worth stating unless the
        // administrator pass failed for an unrelated, known reason.
        Some(names) if !names.is_empty() && admin_write_refused != Some(false) => {
            out.push_str(&format!(
                " These programs have one of its files open: {}. Close them and try again.",
                names.join(", ")
            ));
        }
        // Only narrow it down when both attempts are known to be refused writes.
        Some(names) if names.is_empty() && admin_write_refused == Some(true) => out.push_str(
            " No program was found with one of its files open. What is left: security \
             software blocking the launcher (antivirus, or Windows \"Controlled folder \
             access\"), a program with the folder itself open, or the folder's permissions.",
        ),
        _ => {}
    }

    out.push_str(" Details: ");
    match admin_reason {
        Some(reason) if reason == normal_attempt => out.push_str(&format!(
            "with and without administrator rights: {normal_attempt}"
        )),
        Some(reason) => out.push_str(&format!(
            "without administrator rights: {normal_attempt}; with administrator rights: {reason}"
        )),
        None => out.push_str(&format!(
            "without administrator rights: {normal_attempt}; the administrator install's own \
             log was not found at {} (if the prompt was approved with another account's \
             password, the log is in that account's temp folder)",
            log_path.display()
        )),
    }
    out
}

/// How a program holding a plugin file is shown: the name Windows gives the
/// application, its image name when that adds something, and the process id.
pub(crate) fn holder_label(app_name: &str, image_name: Option<&str>, pid: u32) -> String {
    fn bare(s: &str) -> String {
        let lower = s.trim().to_ascii_lowercase();
        lower.trim_end_matches(".exe").to_string()
    }
    let app = app_name.trim();
    let image = image_name.map(str::trim).filter(|s| !s.is_empty());
    match (app.is_empty(), image) {
        (false, Some(image)) if bare(app) != bare(image) => format!("{app} ({image}, PID {pid})"),
        (false, _) => format!("{app} (PID {pid})"),
        (true, Some(image)) => format!("{image} (PID {pid})"),
        (true, None) => format!("PID {pid}"),
    }
}

/// The programs that have a file open in `root`'s NetcodePlus folder, labelled
/// for display. `None` when Windows could not be asked.
fn plugin_file_holders(root: &std::path::Path) -> Option<Vec<String>> {
    let holders = ncp_host::programs_holding_files_under(&ncp_host::netcodeplus_dir(root))?;
    if holders.is_empty() {
        return Some(Vec::new());
    }
    let mut sys = sysinfo::System::new();
    sys.refresh_processes();
    Some(
        holders
            .iter()
            .map(|h| {
                let image = sys
                    .process(sysinfo::Pid::from_u32(h.pid))
                    .map(|p| p.name().to_string());
                holder_label(&h.app_name, image.as_deref(), h.pid)
            })
            .collect(),
    )
}

#[cfg(test)]
mod blocked_install_tests {
    use super::{blocked_install_detail, holder_label, AdminInstallFailure};
    use std::path::{Path, PathBuf};

    const ROOT: &str = r"D:\Games\UnrealTournament";
    const DENIED: &str = r"plugin install I/O error: move existing aside: D:\Games\UnrealTournament\UnrealTournament\Plugins\NetcodePlus: Access is denied. (os error 5)";

    fn reported(code: u32, lines: Option<&[&str]>) -> AdminInstallFailure {
        AdminInstallFailure::Reported {
            code,
            lines: lines.map(|l| l.iter().map(|s| (*s).to_string()).collect()),
            log_path: PathBuf::from(r"C:\Temp\ncp-elevated-install.log"),
        }
    }

    #[test]
    fn a_program_holding_a_file_is_named_and_comes_before_the_details() {
        let admin = format!("{ROOT}: {DENIED}");
        let text = blocked_install_detail(
            Path::new(ROOT),
            DENIED,
            &reported(1, Some(&[&admin])),
            Some(&["Unreal Editor (UE4Editor.exe, PID 4242)".to_string()]),
        );
        let named = text
            .find("These programs have one of its files open: Unreal Editor (UE4Editor.exe, PID 4242). Close them and try again.")
            .expect(&text);
        let details = text.find("Details:").expect(&text);
        assert!(named < details, "{text}");
        // Same reason both times: said once, with the step and the path.
        assert!(
            text.ends_with(&format!("with and without administrator rights: {DENIED}")),
            "{text}"
        );
        assert!(!text.contains("File Explorer"), "{text}");
    }

    #[test]
    fn with_no_holder_found_it_lists_what_is_left_and_claims_no_cause() {
        let admin = format!(
            r"{ROOT}: plugin install I/O error: create the staging folder: {ROOT}\UnrealTournament\Plugins\.NetcodePlus.staging.7: Access is denied. (os error 5)"
        );
        let text = blocked_install_detail(
            Path::new(ROOT),
            DENIED,
            &reported(1, Some(&[&admin])),
            Some(&[]),
        );
        assert!(
            text.contains("No program was found with one of its files open."),
            "{text}"
        );
        assert!(text.contains("Controlled folder access"), "{text}");
        // The two attempts failed on different steps: both are shown.
        assert!(
            text.contains(&format!("without administrator rights: {DENIED}")),
            "{text}"
        );
        assert!(
            text.contains(
                "with administrator rights: plugin install I/O error: create the staging folder"
            ),
            "{text}"
        );
    }

    #[test]
    fn when_the_question_could_not_be_asked_nothing_is_said_about_holders() {
        let admin = format!("{ROOT}: {DENIED}");
        let text =
            blocked_install_detail(Path::new(ROOT), DENIED, &reported(1, Some(&[&admin])), None);
        assert!(!text.contains("files open"), "{text}");
        assert!(
            text.contains("Details: with and without administrator rights"),
            "{text}"
        );
    }

    #[test]
    fn a_missing_admin_log_is_reported_as_missing_not_guessed_at() {
        let text = blocked_install_detail(Path::new(ROOT), DENIED, &reported(1, None), Some(&[]));
        assert!(
            text.contains(&format!("without administrator rights: {DENIED}")),
            "{text}"
        );
        assert!(
            text.contains(r"log was not found at C:\Temp\ncp-elevated-install.log"),
            "{text}"
        );
        assert!(text.contains("another account's password"), "{text}");
        // Without the administrator pass's reason, nothing is narrowed down.
        assert!(!text.contains("What is left"), "{text}");
        // A program found holding a file is still a fact worth stating.
        let named = blocked_install_detail(
            Path::new(ROOT),
            DENIED,
            &reported(1, None),
            Some(&["Game (PID 9)".to_string()]),
        );
        assert!(
            named.contains("one of its files open: Game (PID 9)"),
            "{named}"
        );
    }

    #[test]
    fn a_folder_the_admin_pass_refused_gets_no_lock_hint() {
        let line = format!("REJECTED (not a UT4 install root): {ROOT}");
        let text = blocked_install_detail(
            Path::new(ROOT),
            DENIED,
            &reported(1, Some(&[&line])),
            Some(&["Something (PID 1)".to_string()]),
        );
        assert!(!text.contains("files open"), "{text}");
        assert!(text.contains("REJECTED (not a UT4 install root)"), "{text}");
    }

    #[test]
    fn only_this_folders_lines_are_shown_when_several_folders_failed() {
        let other = r"E:\Other\UnrealTournament";
        let mine = format!("{ROOT}: {DENIED}");
        let theirs = format!("{other}: plugin install I/O error: something else");
        let text = blocked_install_detail(
            Path::new(ROOT),
            DENIED,
            &reported(2, Some(&[&theirs, &mine])),
            None,
        );
        assert!(!text.contains("something else"), "{text}");
        assert!(!text.contains(other), "{text}");
    }

    #[test]
    fn a_pass_that_stopped_early_says_so_and_gives_its_reason() {
        let text = blocked_install_detail(
            Path::new(ROOT),
            DENIED,
            &reported(125, Some(&["manifest verification FAILED: expired"])),
            Some(&[]),
        );
        assert_eq!(
            text,
            "the administrator install stopped before installing anything: manifest verification FAILED: expired"
        );
        let unknown = blocked_install_detail(Path::new(ROOT), DENIED, &reported(125, None), None);
        assert!(unknown.contains("its log was not found at"), "{unknown}");
    }

    #[test]
    fn a_declined_prompt_keeps_its_own_sentence() {
        let failure = AdminInstallFailure::NotRun("you declined the administrator prompt".into());
        assert_eq!(
            blocked_install_detail(Path::new(ROOT), DENIED, &failure, Some(&[])),
            "you declined the administrator prompt"
        );
    }

    #[test]
    fn holder_labels_add_the_image_name_only_when_it_says_more() {
        assert_eq!(
            holder_label("Unreal Editor", Some("UE4Editor.exe"), 7),
            "Unreal Editor (UE4Editor.exe, PID 7)"
        );
        assert_eq!(
            holder_label("waitfor.exe", Some("waitfor.exe"), 7),
            "waitfor.exe (PID 7)"
        );
        assert_eq!(
            holder_label("Notepad", Some("notepad"), 7),
            "Notepad (PID 7)"
        );
        assert_eq!(holder_label("Notepad", None, 7), "Notepad (PID 7)");
        assert_eq!(holder_label("", Some("x.exe"), 7), "x.exe (PID 7)");
        assert_eq!(holder_label(" ", None, 7), "PID 7");
    }
}

// ===================================================================
// Stray NetcodePlus detection — misplaced copies that double-load or
// fail to load. Filesystem-only; no manifest/network involved.
// ===================================================================

/// One install's stray findings, for the UI.
#[derive(Debug, Serialize)]
pub struct InstallStrays {
    /// Install root scanned.
    pub root: String,
    /// Strays found in this install (empty when clean).
    pub strays: Vec<StrayReport>,
}

/// A stray copy, summarised for the UI (the kind, a plain-English reason, and
/// the path — echoed back to `remove_stray_plugin` unchanged).
#[derive(Debug, Serialize)]
pub struct StrayReport {
    /// One of the kind strings from `stray_kind_str`: `"engine_plugins"`,
    /// `"nested_too_deep"`, `"loose_in_plugins_root"`, `"content_pak"`,
    /// `"plugin_leftover"`, `"project_binaries_file"`, `"renamed_plugin_copy"`.
    pub kind: String,
    /// Non-technical explanation to show the user.
    pub explanation: String,
    /// Path that would be removed (round-tripped to remove_stray_plugin).
    pub path: String,
}

fn stray_kind_str(k: ncp_host::StrayKind) -> &'static str {
    match k {
        ncp_host::StrayKind::EnginePlugins => "engine_plugins",
        ncp_host::StrayKind::NestedTooDeep => "nested_too_deep",
        ncp_host::StrayKind::LooseInPluginsRoot => "loose_in_plugins_root",
        ncp_host::StrayKind::ContentPak => "content_pak",
        ncp_host::StrayKind::PluginLeftover => "plugin_leftover",
        ncp_host::StrayKind::ProjectBinariesFile => "project_binaries_file",
        ncp_host::StrayKind::RenamedPluginCopy => "renamed_plugin_copy",
    }
}

fn stray_kind_from_str(s: &str) -> Option<ncp_host::StrayKind> {
    match s {
        "engine_plugins" => Some(ncp_host::StrayKind::EnginePlugins),
        "nested_too_deep" => Some(ncp_host::StrayKind::NestedTooDeep),
        "loose_in_plugins_root" => Some(ncp_host::StrayKind::LooseInPluginsRoot),
        "content_pak" => Some(ncp_host::StrayKind::ContentPak),
        "plugin_leftover" => Some(ncp_host::StrayKind::PluginLeftover),
        "project_binaries_file" => Some(ncp_host::StrayKind::ProjectBinariesFile),
        "renamed_plugin_copy" => Some(ncp_host::StrayKind::RenamedPluginCopy),
        _ => None,
    }
}

/// Scan every detected install for stray / misplaced NetcodePlus copies.
/// Read-only. Returns only installs that actually have strays.
#[tauri::command]
pub fn scan_strays() -> Vec<InstallStrays> {
    ncp_host::detect_installs()
        .into_iter()
        .filter_map(|d| {
            let strays: Vec<StrayReport> = ncp_host::scan_strays(&d.install.root)
                .into_iter()
                .map(|s| StrayReport {
                    kind: stray_kind_str(s.kind).to_string(),
                    explanation: s.kind.explanation().to_string(),
                    path: s.path.to_string_lossy().into_owned(),
                })
                .collect();
            (!strays.is_empty()).then(|| InstallStrays {
                root: d.install.root.to_string_lossy().into_owned(),
                strays,
            })
        })
        .collect()
}

/// Remove one stray copy after the user confirmed it in the UI.
///
/// `root` + `kind` identify the stray; `ncp_host::remove_stray` recomputes the
/// expected stray location(s) under `root` for that kind — a fixed path for the
/// three plugin kinds, or a fresh re-scan of `Content/Paks` (`content_pak`) /
/// `Plugins/` (`plugin_leftover`) for the variable kinds — and refuses anything
/// else, so the webview cannot direct a delete to an arbitrary location. The
/// `path` from the scan is passed through for the safety re-check.
#[tauri::command]
pub fn remove_stray_plugin(root: String, kind: String, path: String) -> Result<(), String> {
    let kind = stray_kind_from_str(&kind).ok_or_else(|| "unknown stray kind".to_string())?;
    // A running game can hold these files locked (a mounted content pak, or a
    // leftover/loaded plugin DLL), so the delete would fail with a cryptic OS
    // sharing-violation. Refuse up front with a plain-English message — mirrors the
    // pak/plugin install guards so the whole delete surface behaves consistently.
    if crate::commands::shipping_client_running() {
        return Err("Close Unreal Tournament, then try again.".into());
    }
    let stray = ncp_host::StrayPlugin {
        kind,
        path: std::path::PathBuf::from(path),
    };
    ncp_host::remove_stray(std::path::Path::new(&root), &stray).map_err(|e| e.to_string())
}

// ===================================================================
// Launcher self-update. Compares the platform's advertised launcher
// version (Windows: `launcher`, the exe; Linux: `launcher_linux`, the
// AppImage) to this build. When the entry carries the signed SHA-256 +
// size, the launcher downloads, verifies, and relaunches itself
// (sibling exe on Windows, in-place AppImage swap on Linux); otherwise
// it is NOTIFY-ONLY — the UI hands the user a download URL and they
// fetch + run the new launcher themselves, the same trust path as
// their first install.
// ===================================================================

/// Whether a newer launcher is available, summarised for the UI banner.
///
/// Notify-only: `url` is a release page the user opens in their browser (via
/// the https-gated opener command), never an auto-applied download. The silent
/// state (`update_available: false`, `url: None`) covers both "the manifest
/// advertises no launcher" and "the advertised version is not newer than this
/// build".
#[derive(Debug, Serialize)]
pub struct LauncherUpdateResult {
    /// `true` when the manifest advertises a strictly newer launcher version.
    pub update_available: bool,
    /// This build's own version (`CARGO_PKG_VERSION`).
    pub current_version: String,
    /// The version the manifest advertises, if it advertises a launcher at all.
    pub available_version: Option<String>,
    /// HTTPS URL to download the new launcher — set only when `update_available`
    /// is true. The direct exe asset when `can_auto_update`, else a release page.
    pub url: Option<String>,
    /// `true` when the advertised launcher entry carries a SHA-256 + size, so the
    /// launcher can download + verify + relaunch the new exe itself
    /// ([`download_and_apply_launcher_update`]). `false` ⇒ notify-only (the user
    /// fetches and runs it from `url` themselves) — the back-compat path for
    /// manifests authored before the hash-pin hardening.
    pub can_auto_update: bool,
}

/// Check whether the signed manifest advertises a newer launcher than this
/// build (notify-only self-update).
///
/// Re-verifies the manifest in Rust via [`fetch_verify`] — the same trust path
/// as every other command, so nothing trusts a round-tripped value — then
/// compares the top-level [`ncp_manifest::LauncherEntry::version`] to this
/// build's `CARGO_PKG_VERSION` with semver, surfacing the download URL only
/// when the manifest's version is strictly greater.
///
/// This is meant to fire the banner *before* the manifest's
/// `min_launcher_version` hard-gate (enforced inside `load_and_verify`) would
/// reject an outdated launcher with `LauncherTooOld` — so a user sees "update
/// available" rather than a wall, as long as the launcher is still new enough
/// to parse and verify the manifest at all.
#[tauri::command]
pub async fn launcher_update_status(app: AppHandle) -> Result<LauncherUpdateResult, String> {
    let current = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("launcher version is not valid semver: {e}"))?;
    let (manifest, _state, _, _) = fetch_verify(&app).await?;

    // Each platform reads only its OWN entry: `launcher` is the Windows exe,
    // `launcher_linux` the AppImage. Selecting here means a Linux build is
    // never offered a Windows exe (or vice versa) — a manifest with only the
    // Windows entry is simply silent on Linux.
    #[cfg(windows)]
    let advertised = manifest.launcher;
    #[cfg(not(windows))]
    let advertised = manifest.launcher_linux;

    Ok(match advertised {
        Some(entry) if entry.version > current => {
            // Verified self-update is possible only when the entry carries BOTH
            // the digest and the size — the integrity material the download path
            // enforces. Either missing ⇒ notify-only.
            let can_auto_update = entry.sha256.is_some() && entry.size_bytes.is_some();
            // It also requires a writable install dir — the in-place swap can't
            // rename+replace the binary otherwise. Matches the backend gate in
            // the apply path (which errors on an unwritable dir), so the button
            // is hidden (notify-only) instead of offered-then-failing.
            // - Linux: the target is the AppImage; a deb install, dev run, or an
            //   AppImage in a root-owned spot like /opt stays notify-only.
            // - Windows: the target is the exe; a relocated install under
            //   Program Files stays notify-only.
            #[cfg(not(windows))]
            let can_auto_update = can_auto_update
                && running_appimage()
                    .as_deref()
                    .and_then(std::path::Path::parent)
                    .is_some_and(ncp_host::dir_writable);
            #[cfg(windows)]
            let can_auto_update = can_auto_update
                && std::env::current_exe()
                    .ok()
                    .as_deref()
                    .and_then(std::path::Path::parent)
                    .is_some_and(ncp_host::dir_writable);
            LauncherUpdateResult {
                update_available: true,
                current_version: current.to_string(),
                available_version: Some(entry.version.to_string()),
                url: Some(entry.url),
                can_auto_update,
            }
        }
        Some(entry) => LauncherUpdateResult {
            update_available: false,
            current_version: current.to_string(),
            available_version: Some(entry.version.to_string()),
            url: None,
            can_auto_update: false,
        },
        None => LauncherUpdateResult {
            update_available: false,
            current_version: current.to_string(),
            available_version: None,
            url: None,
            can_auto_update: false,
        },
    })
}

/// `launcher-download-progress` event payload. `phase` is `"download"` then
/// `"verify"` — mirrors the game-installer download so the UI renders the same
/// kind of progress bar.
#[derive(Clone, Serialize)]
struct LauncherDownloadProgress {
    phase: &'static str,
    done: u64,
    total: u64,
}

fn emit_progress(app: &AppHandle, phase: &'static str, done: u64, total: u64) {
    use tauri::Emitter;
    let _ = app.emit(
        "launcher-download-progress",
        LauncherDownloadProgress { phase, done, total },
    );
}

/// (Linux) The on-disk AppImage this process is running from, when it is one —
/// the only valid in-place self-update target. Comes from the `APPIMAGE` env
/// var the AppImage runtime sets (`current_exe()` would resolve into the
/// transient FUSE mount instead). `None` on a deb install or a dev run.
#[cfg(not(windows))]
fn running_appimage() -> Option<std::path::PathBuf> {
    let env = std::env::var("APPIMAGE").ok();
    let p = ncp_host::linux::appimage_path(env.as_deref())?;
    p.is_file().then_some(p)
}

/// Stream `url` to `<dest>.part` (size-enforced, progress on the
/// `launcher-download-progress` channel), hash the result against the SIGNED
/// digest, and commit the verified bytes to `dest`. Shared by both platforms'
/// in-place swap apply paths (`dest` is `<binary>.update`). On any failure the
/// partial/unverified file is removed and nothing is run.
async fn download_verified_launcher(
    app: &AppHandle,
    url: &str,
    expected_size: u64,
    expected_sha: ncp_manifest::Sha256Digest,
    dest: &std::path::Path,
) -> Result<(), String> {
    let part = std::path::PathBuf::from(format!("{}.part", dest.to_string_lossy()));
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;

    // Download — size-enforced, progress-reported. Not cancellable, and any
    // failure discards the partial rather than resuming it later: a launcher
    // binary is a few MB, so re-downloading beats managing stale partials.
    let app_dl = app.clone();
    static NEVER_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    ncp_net::download_resumable(&client, url, expected_size, &part, &NEVER_CANCEL, {
        move |done, total| emit_progress(&app_dl, "download", done, total)
    })
    .await
    .map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("couldn't download the new launcher: {e}")
    })?;

    // Final verification against the SIGNED digest. A mismatch ⇒ a swapped or
    // corrupted binary; discard it and refuse to run anything.
    let app_v = app.clone();
    let digest = ncp_net::hash_file(&part, move |done, total| {
        emit_progress(&app_v, "verify", done, total)
    })
    .await
    .map_err(|e| e.to_string())?;
    if digest != expected_sha {
        let _ = std::fs::remove_file(&part);
        return Err(
            "the downloaded launcher failed verification (its contents don't match the signed manifest) — it was discarded, nothing was run"
                .into(),
        );
    }

    // Verified — commit the `.part` to its final name.
    std::fs::rename(&part, dest).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("couldn't finalize the downloaded launcher: {e}")
    })
}

/// Download the manifest's advertised launcher exe, verify it against the
/// signed SHA-256 + size, then relaunch into the verified copy.
///
/// This is the hash-pinned counterpart to [`launcher_update_status`]'s
/// notify-only path. The whole point is that the digest lives **inside the
/// YubiKey-signed manifest**, so verifying the download against it makes the
/// signature transitively protect the binary — a swapped or tampered exe fails
/// the SHA-256 check and is discarded, never run.
///
/// Flow:
/// 1. Re-verify the manifest in Rust (never trust a round-tripped value), and
///    require an advertised launcher that is strictly newer than this build and
///    carries both `sha256` and `size_bytes`.
/// 2. Stream `url` to `<binary>.update.part` with size enforcement + progress
///    events, then hash it in a final pass and reject anything whose digest ≠
///    the signed one. Commit the verified bytes to `<binary>.update`.
/// 3. Swap it **in place** ([`ncp_host::apply_binary_swap`]): rename the running
///    binary aside to `<binary>.old`, rename `<binary>.update` onto the original
///    path. Both platforms do this — Windows allows renaming a running image
///    (the lock blocks overwriting its bytes, not moving the directory entry),
///    and an AppImage's FUSE mount holds the open inode across the rename. The
///    binary keeps its own on-disk path, so a shortcut / taskbar pin /
///    `.desktop` entry never goes stale and no duplicate icon is ever created.
/// 4. Spawn the swapped-in binary with `--post-update-wait <our-pid>` (so it
///    waits for us to release the single-instance lock) and exit. The next
///    start sweeps the `.old` rollback file.
///
/// Notify-only fallbacks (the button isn't offered, re-checked here for a stale
/// frontend): an AppImage in a non-writable dir like `/opt`, or a launcher not
/// running as an AppImage on Linux (a deb install).
#[tauri::command]
pub async fn download_and_apply_launcher_update(app: AppHandle) -> Result<(), String> {
    let current = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("launcher version is not valid semver: {e}"))?;
    let (manifest, _state, _, _) = fetch_verify(&app).await?;
    // Same per-platform entry selection as `launcher_update_status`.
    #[cfg(windows)]
    let advertised = manifest.launcher;
    #[cfg(not(windows))]
    let advertised = manifest.launcher_linux;
    let entry = advertised.ok_or("the update manifest advertises no launcher for this platform")?;
    if entry.version <= current {
        return Err("this launcher is already up to date".into());
    }
    // Verified self-update requires BOTH integrity fields. Absence is the
    // notify-only path (the UI never offers this button there), but re-check in
    // Rust so a stale frontend can't drive an unverified download.
    let (Some(expected_sha), Some(expected_size)) = (entry.sha256, entry.size_bytes) else {
        return Err(
            "this update can't be applied automatically (the manifest has no verified download) — use the download link instead"
                .into(),
        );
    };

    // The self-update target: the running binary's own on-disk path. Windows
    // can rename a running image (the lock blocks overwriting its bytes, not
    // moving the directory entry), so BOTH platforms swap in place — the path
    // never changes, so a shortcut / pin / .desktop entry never goes stale.
    #[cfg(windows)]
    let target = std::env::current_exe().map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let target = running_appimage().ok_or(
        "this launcher isn't running as an AppImage — download the new version manually instead",
    )?;

    // The install dir must be writable to stage + swap. On Windows this is
    // usually true (the launcher installs to a user folder); an AppImage in a
    // root-owned dir like /opt is notify-only (the UI never offers the button
    // there, but re-check for a stale frontend).
    if !target.parent().is_some_and(ncp_host::dir_writable) {
        return Err(
            "the folder holding this launcher isn't writable — download the new version manually instead"
                .into(),
        );
    }
    let dir = target
        .parent()
        .ok_or("can't locate the launcher's folder")?
        .to_path_buf();
    let (update_path, _old_path) = ncp_host::swap_paths(&target);

    download_verified_launcher(&app, &entry.url, expected_size, expected_sha, &update_path).await?;

    // The in-place swap (optional exec bit → current aside to `.old` → verified
    // file onto the original path, rollback + staging cleanup on failure) lives
    // in ncp_host so both CI runners exercise it for real. `executable` only
    // applies on unix (the AppImage); it's a no-op on Windows.
    #[cfg(windows)]
    let executable = false;
    #[cfg(not(windows))]
    let executable = true;
    ncp_host::apply_binary_swap(&target, &update_path, executable).map_err(|e| e.to_string())?;

    // Hand off: start the swapped-in binary (same path as before), telling it to
    // wait for THIS process to release the single-instance lock, then exit. A
    // failed spawn is surfaced, not exited on — the swap already happened, so
    // the user just starts the (updated) launcher themselves; the old build sits
    // at `.old` until the next start's sweep tidies it.
    let pid = std::process::id();
    std::process::Command::new(&target)
        .arg("--post-update-wait")
        .arg(pid.to_string())
        .current_dir(&dir)
        .spawn()
        .map_err(|e| {
            format!("the update was applied, but the new launcher couldn't be started automatically — start it yourself: {e}")
        })?;

    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod announcement_tests {
    use super::{announcement_seen_key, select_announcements};
    use chrono::{TimeZone, Utc};

    fn ann(id: &str, audience: &[&str], expires: Option<i64>) -> ncp_manifest::Announcement {
        ncp_manifest::Announcement {
            id: id.into(),
            title: format!("title {id}"),
            body: "body".into(),
            audience: audience.iter().map(|s| s.to_string()).collect(),
            expires_at: expires.map(|secs| Utc.timestamp_opt(secs, 0).unwrap()),
        }
    }

    fn ids(state: &ncp_host::LauncherState, all: &[ncp_manifest::Announcement]) -> Vec<String> {
        let now = Utc.timestamp_opt(1_000_000, 0).unwrap();
        select_announcements(all, state, now)
            .into_iter()
            .map(|a| a.id)
            .collect()
    }

    #[test]
    fn empty_audience_reaches_everyone() {
        let state = ncp_host::LauncherState::default();
        assert_eq!(ids(&state, &[ann("all", &[], None)]), vec!["all"]);
    }

    #[test]
    fn pug_audience_needs_a_linked_token_for_a_listed_community() {
        let pugs = [ann("pugs", &["instagibnation", "utpugs"], None)];
        let mut state = ncp_host::LauncherState::default();
        assert!(ids(&state, &pugs).is_empty(), "no tokens: hidden");

        state.launcher_token = Some("   ".into());
        assert!(ids(&state, &pugs).is_empty(), "blank token is not linked");

        state.unrealpugs_launcher_token = Some("tok".into());
        assert!(ids(&state, &pugs).is_empty(), "unlisted community: hidden");

        state.launcher_token = Some("tok".into());
        assert_eq!(ids(&state, &pugs), vec!["pugs"], "Instagib Nation token");

        let state = ncp_host::LauncherState {
            utpugs_launcher_token: Some("tok".into()),
            ..Default::default()
        };
        assert_eq!(ids(&state, &pugs), vec!["pugs"], "UTPugs token");
    }

    #[test]
    fn unknown_tags_never_match() {
        let state = ncp_host::LauncherState {
            launcher_token: Some("tok".into()),
            ..Default::default()
        };
        assert!(ids(&state, &[ann("future", &["some-new-community"], None)]).is_empty());
    }

    #[test]
    fn expired_dismissed_and_idless_notices_are_hidden() {
        let mut state = ncp_host::LauncherState::default();
        let all = [
            ann("old", &[], Some(999_999)),
            ann("live", &[], Some(1_000_001)),
            ann("seen", &[], None),
            ann("  ", &[], None),
        ];
        state
            .onboarding
            .mark_seen(vec![announcement_seen_key("seen")]);
        assert_eq!(ids(&state, &all), vec!["live"]);
    }
}

/// Checks against the real, published update channel. Ignored by default so CI
/// never depends on it. Run before releasing a launcher and after publishing a
/// manifest:
///
/// ```text
/// cargo test -p netcodeplus-launcher --lib live_channel -- --ignored --nocapture
/// ```
#[cfg(test)]
mod live_channel {
    use super::fetch_signed_manifest;

    #[test]
    #[ignore = "needs the network and the published manifest"]
    fn the_published_manifest_passes_both_signatures() {
        let (manifest, ..) = tauri::async_runtime::block_on(fetch_signed_manifest(0)).unwrap();
        println!(
            "live manifest seq {} verified; expires {}",
            manifest.sequence, manifest.expires_at
        );

        // The replay floor still applies on top of valid signatures.
        let err =
            tauri::async_runtime::block_on(fetch_signed_manifest(manifest.sequence + 1)).err();
        assert!(err.is_some(), "an older sequence must be refused");
    }
}

/// The `dev-manifest` test switch: it changes where the bytes come from and
/// nothing about what is trusted.
#[cfg(all(test, feature = "dev-manifest"))]
mod dev_manifest_tests {
    use super::{read_manifest_files, verify_signed_manifest};

    fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in files {
            std::fs::write(dir.path().join(name), body).unwrap();
        }
        dir
    }

    #[test]
    fn reads_the_three_files_byte_for_byte() {
        let dir = folder(&[
            ("manifest.json", "{\r\n  \"sequence\": 1\r\n}\r\n"),
            ("manifest.json.minisig", "sig one\n"),
            ("manifest.json.slhdsa", "sig two\n"),
        ]);
        let (json, signatures) = read_manifest_files(dir.path()).unwrap();
        assert_eq!(json, "{\r\n  \"sequence\": 1\r\n}\r\n");
        assert_eq!(signatures.minisig, "sig one\n");
        assert_eq!(signatures.slh_dsa, "sig two\n");
    }

    #[test]
    fn a_missing_signature_file_is_an_error_naming_it() {
        let dir = folder(&[
            ("manifest.json", "{}"),
            ("manifest.json.minisig", "sig one\n"),
        ]);
        let err = read_manifest_files(dir.path()).err().unwrap();
        assert!(err.contains("manifest.json.slhdsa"), "{err}");
    }

    #[test]
    fn an_unsigned_local_manifest_is_refused() {
        let dir = folder(&[
            ("manifest.json", "{\"schema_version\": 1}"),
            ("manifest.json.minisig", "not a signature\n"),
            ("manifest.json.slhdsa", "not a signature\n"),
        ]);
        let (json, signatures) = read_manifest_files(dir.path()).unwrap();
        assert!(verify_signed_manifest(json, signatures, 0).is_err());
    }

    /// Point `NCP_DEV_MANIFEST_DIR` at a folder holding a really signed
    /// manifest (a copy of the published three files will do) and run:
    ///
    /// ```text
    /// cargo test -p netcodeplus-launcher --features dev-manifest --lib dev_manifest -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "needs NCP_DEV_MANIFEST_DIR set to a folder with a signed manifest"]
    fn a_signed_local_manifest_verifies_like_a_download() {
        let (manifest, ..) =
            tauri::async_runtime::block_on(super::fetch_signed_manifest(0)).unwrap();
        println!("local manifest seq {} verified", manifest.sequence);
        let err =
            tauri::async_runtime::block_on(super::fetch_signed_manifest(manifest.sequence + 1))
                .err();
        assert!(err.is_some(), "the replay floor still applies");
    }
}
