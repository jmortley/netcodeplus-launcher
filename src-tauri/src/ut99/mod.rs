//! UT99 tab: trust root and fetch/verify of the signed UT99 manifest.
//!
//! # Trust root
//!
//! The UT99 manifest is signed with its own keys, separate from the UT4 trust
//! root in [`crate::trust_root`] on purpose: the two manifests are separate
//! documents with separate publishers, and neither publisher's keys can sign
//! for the other. A compromise or mistake on one side cannot push builds to
//! the other game.
//!
//! It is checked exactly as the UT4 manifest is, by the same code
//! ([`ncp_manifest::TrustRoot`]): two detached signatures, both required before
//! the JSON is parsed. `manifest.json.minisig` is a pre-hashed minisign
//! signature from an Ed25519 key ([`PUBLIC_KEY_B64`], the second line of its
//! `.pub` file); `manifest.json.slhdsa` is an SLH-DSA-SHA2-256s signature with
//! the manifest crate's context string ([`SLH_DSA_PUBLIC_KEY_B64`], base64 of
//! the raw 64-byte key). Rotating either key is a breaking change exactly like
//! the UT4 keys: installed launchers trust only the values baked in here.
//!
//! # Trust boundary
//!
//! Same as [`crate::updates`]: the manifest URLs are **untrusted** and the
//! signature is the gate. The verified manifest stays in Rust; the webview gets
//! only the small [`Ut99ManifestStatus`] summary. Fetching and verifying is
//! independent of the UT4 manifest — its own URLs, keys and replay floor — so a
//! failure of one never affects the other.
//!
//! # State
//!
//! What the tab remembers (install path, boxes, this replay floor) is in a
//! state file of its own next to `state.json`, behind its own lock
//! ([`state`]). The UT4 code never reads or writes it, so a UT4 save can't
//! undo a UT99 one.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use minisign_verify::PublicKey;
use ncp_host::ut99::vcruntime::RuntimeState;
use ncp_host::Ut99State;
use ncp_manifest::ut99::{Arch, Ut99Manifest};
use ncp_manifest::{ManifestSignatures, SlhDsaPublicKey, TrustRoot};
use semver::Version;
use serde::Serialize;
use tauri::AppHandle;

pub mod aimtrainer;
pub mod backup;
pub mod check;
pub mod content;
pub mod fill;
pub mod help;
pub mod import;
pub mod install;
pub mod log;
pub mod mouse;
pub mod process;
pub mod state;
pub mod verify;

#[cfg(test)]
mod boundary_tests;
#[cfg(test)]
mod tests_wire;

/// The UT99 manifest's minisign (Ed25519) public key, base64: the second line
/// of the `.pub` file.
pub const PUBLIC_KEY_B64: &str = "RWQx9fyXNuDqxVyZxpTHTlfHKp5GNce2X0IxEwUl+sCEjz7lNzuoLjGc";

/// The UT99 manifest's SLH-DSA-SHA2-256s public key: base64 of the raw 64
/// bytes.
pub const SLH_DSA_PUBLIC_KEY_B64: &str =
    "/gRdJKYoAWTm0A5Gqyu3B8nEgR7ziHxrjnmL14INpY16+C2SYOpwHVLs+lZAAFssQmeTnztWthVNYdxGwxEyBA==";

/// Where the signed UT99 manifest and its two detached signatures live.
///
/// Hosted by us, not on the launcher's GitHub releases. The host is untrusted
/// regardless; the signatures are the gate. Baked into the binary like the
/// keys they are paired with.
const MANIFEST_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json";
const MANIFEST_MINISIG_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json.minisig";
const MANIFEST_SLH_DSA_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json.slhdsa";

/// How long one small metadata request (the manifest, either signature, the
/// content index, a tree list, the settings list, the help) may take, from
/// connecting to the end of its body.
///
/// These files are kilobytes; the largest, the SLH-DSA signature, is about
/// 40 KB, which arrives in a few seconds even at 16 KB/s. A request still
/// unfinished after this has stalled; without it the client's own limit
/// (half an hour, sized for the game's downloads) would hold the check that
/// long. It leaves room for the 15 s connect limit, and the three manifest
/// requests together stay within a minute. On expiry the request fails like
/// any other network error.
pub(crate) const METADATA_TIMEOUT: Duration = Duration::from_secs(20);

/// A client for small metadata requests: each request, body included, ends
/// after `timeout` (the client's total request timeout also covers reading
/// the body, not only the headers).
pub(crate) fn metadata_client(timeout: Duration) -> Result<ncp_net::Client, ncp_net::NetError> {
    net_client(ncp_net::ClientConfig {
        request_timeout: timeout,
        ..ncp_net::ClientConfig::default()
    })
}

/// The client of every request the tab makes: no UT99 code reaches the
/// network without one from here, so a test can count the tab's network
/// work ([`net_count`]).
pub(super) fn net_client(
    config: ncp_net::ClientConfig,
) -> Result<ncp_net::Client, ncp_net::NetError> {
    #[cfg(test)]
    net_count::NETWORK.with(|n| n.set(n.get() + 1));
    ncp_net::Client::with_config(config)
}

/// The clients [`net_client`] made on this thread, for the tests that prove
/// a path makes no network call.
#[cfg(test)]
pub(super) mod net_count {
    use std::cell::Cell;

    thread_local! {
        pub(in crate::ut99) static NETWORK: Cell<usize> = const { Cell::new(0) };
    }

    /// The clients made on this thread so far.
    pub(crate) fn now() -> usize {
        NETWORK.with(Cell::get)
    }
}

/// What the tab says when a metadata request (the manifest, a signature, an
/// index) got no complete answer within its deadline. The client reports a
/// body that stopped arriving as "error decoding response body", which says
/// nothing to a player.
pub(crate) const TIMED_OUT: &str =
    "PG's files didn't answer in time. Click Check for updates to try again.";

/// The tab's text for a failed metadata request: [`TIMED_OUT`] when it ran
/// out of time, the client's own words otherwise.
pub(crate) fn metadata_error(e: ncp_net::NetError) -> String {
    match &e {
        ncp_net::NetError::Http(http) if http.is_timeout() => TIMED_OUT.into(),
        _ => e.to_string(),
    }
}

/// The UT99 trust root: both compiled-in keys.
///
/// A key that does not parse is an error, not a panic, so a build without
/// valid keys refuses every manifest instead of crashing. The
/// `production_keys_are_set` test keeps such a build from being released.
pub fn trust_root() -> Result<TrustRoot, String> {
    let minisign = PublicKey::from_base64(PUBLIC_KEY_B64)
        .map_err(|e| format!("this launcher build has no valid UT99 manifest key: {e}"))?;
    let slh_dsa = SlhDsaPublicKey::from_base64(SLH_DSA_PUBLIC_KEY_B64)
        .map_err(|e| format!("this launcher build has no valid UT99 manifest key: {e}"))?;
    Ok(TrustRoot {
        minisign,
        slh_dsa: vec![slh_dsa],
    })
}

/// Fetch the UT99 manifest and both its signatures, verify against the UT99
/// keys, and advance the persisted UT99 replay floor.
///
/// Returns the verified [`Ut99Manifest`] together with the tab's state
/// (already reflecting the advanced floor). The state file is written only
/// when the floor actually moved. No state is held across the fetches; see
/// [`apply_manifest`].
pub(crate) async fn fetch_verify(app: &AppHandle) -> Result<(Ut99Manifest, Ut99State), String> {
    let verified = log::scope(fetch_verify_at(&state::path(app)?)).await?;
    content::note_manifest(
        verified.0.content.as_ref(),
        verified.0.sequence,
        verified.0.expires_at,
    );
    check::note_manifest(&verified.0);
    // One line per manifest the launcher fetched, so the log shows how
    // many requests a click made.
    tracing::info!(
        sequence = verified.0.sequence,
        "UT99 manifest fetched and verified"
    );
    Ok(verified)
}

/// [`fetch_verify`] against the tab's state file at `path`.
async fn fetch_verify_at(path: &Path) -> Result<(Ut99Manifest, Ut99State), String> {
    fetch_verify_from(
        path,
        [MANIFEST_URL, MANIFEST_MINISIG_URL, MANIFEST_SLH_DSA_URL],
        METADATA_TIMEOUT,
    )
    .await
}

/// [`fetch_verify_at`] with the manifest and its two signatures fetched from
/// `urls` (manifest, minisign, SLH-DSA), each request ending after `timeout`.
async fn fetch_verify_from(
    path: &Path,
    urls: [&str; 3],
    timeout: Duration,
) -> Result<(Ut99Manifest, Ut99State), String> {
    // Without valid keys nothing could verify: fail before any network work.
    let keys = trust_root()?;

    // Fetch the manifest JSON and its two detached signatures. All are small
    // (the SLH-DSA signature is about 40 KB, far under the 4 MiB cap); the
    // bounded fetch caps the body so a hostile host cannot stream us
    // gigabytes, and `timeout` keeps a stalled one from holding the check.
    // The URLs are untrusted — the signatures are the gate.
    let [manifest_url, minisig_url, slh_dsa_url] = urls;
    let client = metadata_client(timeout).map_err(|e| e.to_string())?;
    let json = ncp_net::fetch_text(&client, manifest_url, ncp_net::DEFAULT_MAX_MANIFEST_BYTES)
        .await
        .map_err(metadata_error)?;
    let minisig = ncp_net::fetch_text(&client, minisig_url, ncp_net::DEFAULT_MAX_MANIFEST_BYTES)
        .await
        .map_err(metadata_error)?;
    let slh_dsa = ncp_net::fetch_text(&client, slh_dsa_url, ncp_net::DEFAULT_MAX_MANIFEST_BYTES)
        .await
        .map_err(metadata_error)?;
    let signatures = ManifestSignatures { minisig, slh_dsa };

    // The current launcher version arms the min-launcher gate.
    let current_version = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("launcher version is not valid semver: {e}"))?;
    apply_manifest(
        path,
        json.as_bytes(),
        &signatures,
        &keys,
        Utc::now(),
        &current_version,
    )
}

/// Verify fetched UT99 manifest bytes against the replay floor in the tab's
/// state file at `path`, and advance that floor.
///
/// The state is read here, after the fetch, not before it. A copy read before
/// the fetch would be written back over anything another command saved while
/// the fetch ran, and a slow check finishing after a faster, newer one would
/// lower the floor again. Reading the file, verifying against the floor just
/// read and writing it back happen under the state lock with no await in
/// between ([`state::try_update`]), and only the floor changes.
///
/// A manifest older than the floor is rejected with the manifest crate's
/// `SequenceTooOld` error and nothing is written. One equal to the floor is
/// accepted without a write.
fn apply_manifest(
    path: &Path,
    json: &[u8],
    signatures: &ManifestSignatures,
    trust_root: &TrustRoot,
    now: DateTime<Utc>,
    launcher_version: &Version,
) -> Result<(Ut99Manifest, Ut99State), String> {
    state::try_update(path, |state| {
        // Verify both signatures first, then all invariants, against the
        // UT99 keys. The floor just read arms the replay/downgrade defense.
        let manifest = Ut99Manifest::load_and_verify(
            json,
            signatures,
            trust_root,
            now,
            launcher_version,
            state.highest_manifest_sequence,
        )
        .map_err(|e| e.to_string())?;
        // Verified and passed every invariant. Advance the replay floor, so a
        // later run rejects any lower-sequence replay; the file is written
        // only when it moved.
        state.record_manifest_sequence(manifest.sequence);
        Ok(manifest)
    })
}

/// The build the manifest selects for this player, summarised for the UI.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99SelectedBuild {
    /// OldUnreal's release tag.
    pub tag: String,
    /// Which architecture's archive was chosen.
    pub arch: Arch,
    /// SHA-256 of that archive: with the tag and architecture, what the tab
    /// sends back as the build it offered.
    pub sha256: ncp_manifest::Sha256Digest,
    /// Download size in bytes of the patch archive.
    pub size_bytes: u64,
    /// The build's own frame rate limiter is the weak one of releases
    /// before 469f RC8 ([`weak_frame_limiter`]).
    pub weak_frame_limiter: bool,
    /// What a fresh install of this build downloads besides the patch.
    pub downloads: Ut99FreshDownloads,
}

/// The bytes a fresh install (first install or Reinstall) of the selected
/// build downloads, by part, each counted in full: what an earlier attempt
/// left in the downloads folder is not subtracted, and no installed tree is
/// looked at. The patch archive is [`Ut99SelectedBuild::size_bytes`].
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Ut99FreshDownloads {
    /// The game's CD image.
    pub base: u64,
    /// PG's settings preset for the build and its settings index; `0` when
    /// the build has neither.
    pub preset: u64,
    /// Visual C++ files or installer for this machine, if required.
    pub runtime: u64,
    /// The zips of every PG map, server package and add-on the content index
    /// names (not the index itself). `0` when the manifest names no index;
    /// `None` when its size is not known (the index could not be fetched or
    /// checked); the install does not wait for it either way.
    pub content: Option<u64>,
}

/// Outcome of a UT99 manifest check, summarised for the UI.
///
/// Deliberately small: it never carries the raw manifest or download URLs.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99ManifestStatus {
    /// Monotonic publish sequence of the verified manifest.
    pub sequence: u64,
    /// RFC 3339 expiry instant carried by the manifest.
    pub expires_at: String,
    /// Tag of the stable release.
    pub stable_tag: String,
    /// Tag of the testing release, if one is published.
    pub testing_tag: Option<String>,
    /// The build for this player, or `None` when the release has no archive
    /// this machine can run.
    pub selected: Option<Ut99SelectedBuild>,
    /// `true` when the installed build already is the selected one.
    pub up_to_date: bool,
    /// `true` only when the selected build is a later OldUnreal release than
    /// the installed one, judged by their tags. The tab says "update" for
    /// that and nothing else: a move to an older release, to the other
    /// architecture, to a re-issued archive of the same release, or to a tag
    /// this launcher cannot read is a plain "switch", whatever caused it.
    pub newer: bool,
    /// What Update brings of PG's maps and files for the installed game, as
    /// the check found it; `None` with no game the launcher built installed,
    /// or when they could not be checked ([`Self::files_error`]).
    pub files: Option<content::Ut99Files>,
    /// Why PG's files could not be checked, in plain words for the tab.
    pub files_error: Option<String>,
    /// The settings check of the installed game, against this manifest's
    /// settings index; `None` with no game installed or when it could not
    /// be made ([`Self::settings_error`]).
    pub settings_check: Option<check::Ut99SettingsCheck>,
    /// Why the settings could not be checked, in plain words for the tab.
    pub settings_error: Option<String>,
}

/// Build the UI summary from a verified manifest and the UT99 state.
///
/// `machine_64bit` is whether this machine can run 64-bit programs; the
/// player's `prefer_32bit` choice can only narrow it. `system_runtime` is what
/// [`install::system_runtime`] found, `content` what
/// [`content::fresh_install_bytes`] answered; both are passed in so tests do
/// not depend on the machine or the network.
fn status(
    manifest: &Ut99Manifest,
    state: &Ut99State,
    machine_64bit: bool,
    system_runtime: Option<RuntimeState>,
    content: Option<u64>,
) -> Ut99ManifestStatus {
    let allow_64bit = !state.prefer_32bit && machine_64bit;
    let selected = manifest.select_build(state.testing_channel, allow_64bit);
    let up_to_date = match (selected, &state.installed_build) {
        (Some(sel), Some(installed)) => installed.sha256 == sel.artifact.sha256,
        _ => false,
    };
    let newer = match (selected, &state.installed_build) {
        (Some(sel), Some(installed)) => {
            matches!(
                (release_rank(&sel.build.tag), release_rank(&installed.tag)),
                (Some(new), Some(old)) if new > old
            )
        }
        _ => false,
    };
    Ut99ManifestStatus {
        sequence: manifest.sequence,
        expires_at: manifest.expires_at.to_rfc3339(),
        stable_tag: manifest.stable.tag.clone(),
        testing_tag: manifest.testing.as_ref().map(|b| b.tag.clone()),
        selected: selected.map(|sel| Ut99SelectedBuild {
            tag: sel.build.tag.clone(),
            arch: sel.arch,
            sha256: sel.artifact.sha256,
            size_bytes: sel.artifact.size_bytes,
            weak_frame_limiter: weak_frame_limiter(&sel.build.tag),
            downloads: Ut99FreshDownloads {
                base: manifest.base_game.size_bytes,
                preset: [&sel.build.preset, &sel.build.preset_settings]
                    .into_iter()
                    .flatten()
                    .fold(0, |total: u64, a| total.saturating_add(a.size_bytes)),
                runtime: install::fresh_runtime_bytes(manifest, sel.arch, system_runtime),
                content,
            },
        }),
        up_to_date,
        newer,
        files: None,
        files_error: None,
        settings_check: None,
        settings_error: None,
    }
}

/// Where an OldUnreal release tag sits in release order: `v469e` before
/// `v469f-rc7` before `v469f-rc8` before `v469f`. `None` for a tag of any
/// other shape, which is then never called newer or older than anything.
fn release_rank(tag: &str) -> Option<(u32, char, u32)> {
    let rest = tag.strip_prefix('v')?;
    let (release, candidate) = match rest.split_once("-rc") {
        Some((release, n)) => (release, n.parse::<u32>().ok()?),
        // A final release comes after every candidate for it.
        None => (rest, u32::MAX),
    };
    let letter = release
        .chars()
        .next_back()
        .filter(char::is_ascii_lowercase)?;
    let number = release[..release.len() - 1].parse::<u32>().ok()?;
    Some((number, letter, candidate))
}

/// The first release whose own frame rate limiter PG recommends.
const GOOD_FRAME_LIMITER: &str = "v469f-rc8";

/// The game build `tag` has the weak frame rate limiter of every release
/// before 469f RC8, by [`release_rank`]'s order. A tag it can't read counts
/// as weak, so the tab keeps saying to cap the frame rate in the driver.
pub(crate) fn weak_frame_limiter(tag: &str) -> bool {
    match (release_rank(tag), release_rank(GOOD_FRAME_LIMITER)) {
        (Some(build), Some(good)) => build < good,
        _ => true,
    }
}

/// Whether this machine can run the 64-bit game build. The one answer both
/// the tab's preview and the installer use, so they can never disagree.
///
/// The launcher is a 64-bit program on every target it ships for, so if it
/// runs, the machine can run 64-bit programs. A 32-bit build of the launcher
/// (none exists) would answer `false` even on 64-bit Windows; if one is ever
/// shipped, this is the place for a real probe (`IsWow64Process2`).
pub(crate) fn machine_64bit() -> bool {
    cfg!(target_pointer_width = "64")
}

/// The tab's one check: fetch and verify the signed UT99 manifest, summarise
/// it for the UT99 tab and, with a game installed, survey PG's maps and
/// files against the index it names ([`content::check_files`]) and check
/// the game's settings against the settings index it names
/// ([`check::settings_check`]). Both use this one manifest: a refresh
/// fetches it once. Runs only when the tab is opened or refreshed and on
/// Check for updates; never on a timer.
///
/// Any verification failure or transport error of the manifest is surfaced
/// as a stringified error — the manifest is never partially trusted. PG's
/// files or the settings failing to be checked is reported in
/// [`Ut99ManifestStatus::files_error`] and
/// [`Ut99ManifestStatus::settings_error`] instead: the game build's answer
/// stands without them.
///
/// The content part of the fresh-install sizes may fetch the content index,
/// but only while nothing is installed (and the build has an archive here);
/// with an install the index the files check verified is used.
#[tauri::command]
pub async fn ut99_manifest_status(app: AppHandle) -> Result<Ut99ManifestStatus, String> {
    let (manifest, state) = fetch_verify(&app).await?;
    let state_file = state::path(&app)?;
    let machine_64bit = machine_64bit();
    let selected =
        manifest.select_build(state.testing_channel, machine_64bit && !state.prefer_32bit);
    // The settings check runs beside the files check.
    let settings = state.installed_build.is_some().then(|| {
        let (state_file, manifest) = (state_file.clone(), manifest.clone());
        tauri::async_runtime::spawn(log::scope(async move {
            check::settings_check(&state_file, &manifest).await
        }))
    });
    let (files, files_error) = if state.installed_build.is_some() {
        match content::check_files(&state_file, manifest.content.as_ref()).await {
            Ok(files) => (files, None),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, None)
    };
    let (settings_check, settings_error) = match settings {
        None => (None, None),
        Some(task) => match task.await {
            Ok(Ok(checked)) => (Some(checked), None),
            Ok(Err(e)) => (None, Some(e)),
            Err(e) => (None, Some(format!("the settings check failed to run: {e}"))),
        },
    };
    let may_fetch = selected.is_some() && state.installed_build.is_none();
    let content = content::fresh_install_bytes(manifest.content.as_ref(), may_fetch).await;
    let system_runtime = selected
        .filter(|sel| sel.arch == Arch::WindowsAmd64)
        .and_then(|_| install::system_runtime());
    Ok(Ut99ManifestStatus {
        files,
        files_error,
        settings_check,
        settings_error,
        ..status(&manifest, &state, machine_64bit, system_runtime, content)
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use fips205::slh_dsa_sha2_256s as slh;
    use fips205::traits::{SerDes, Signer};
    use minisign::{sign, KeyPair, PublicKeyBox, SignatureBox};
    use ncp_host::InstalledBuild;
    use ncp_manifest::slh_dsa;

    use super::*;

    /// What the two key constants hold until the release keys are made.
    const PLACEHOLDER: &str = "SET_BY_INTEGRATOR_BEFORE_MERGE";

    /// The release keys must be filled in, and must parse, before this tab
    /// ships: a build without them refuses every manifest.
    #[test]
    fn production_keys_are_set() {
        assert_ne!(
            PUBLIC_KEY_B64, PLACEHOLDER,
            "make the UT99 manifest keys and fill in PUBLIC_KEY_B64"
        );
        assert_ne!(
            SLH_DSA_PUBLIC_KEY_B64, PLACEHOLDER,
            "make the UT99 manifest keys and fill in SLH_DSA_PUBLIC_KEY_B64"
        );
        trust_root().expect("the compiled-in UT99 keys must parse");
    }

    /// Neither publisher can sign for the other game.
    #[test]
    fn the_ut99_keys_are_not_the_ut4_keys() {
        assert_ne!(PUBLIC_KEY_B64, crate::trust_root::PUBLIC_KEY_B64);
        assert!(!crate::trust_root::SLH_DSA_PUBLIC_KEYS_B64.contains(&SLH_DSA_PUBLIC_KEY_B64));
    }

    /// A manifest shaped like the first real one: stable 469e (32-bit only),
    /// testing 469f-rc7 (both architectures).
    fn manifest() -> Ut99Manifest {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-15T00:00:00Z",
            "expires_at": "2027-01-15T00:00:00Z",
            "sequence": 7,
            "min_launcher_version": "0.1.0",
            "base_game": {
                "urls": ["https://files.oldunreal.net/UT_GOTY_CD1.ISO"],
                "sha256": "e184984ca88f001c5ddd52035d76cd64e266e26c74975161b5ed72366c74704f",
                "size_bytes": 649633792u64
            },
            "stable": {
                "tag": "v469e",
                "windows_x86": {
                    "url": "https://example.invalid/469e-x86.zip",
                    "sha256": "8c94eb7e990f5480b1fb7bcb1bd15c2512da134dbf01bfa16e7f99f0a8a0ee86",
                    "size_bytes": 106165760u64
                }
            },
            "testing": {
                "tag": "v469f-rc7",
                "windows_amd64": {
                    "url": "https://example.invalid/469f-amd64.zip",
                    "sha256": "b32335f3d37091c3e3b994aa3249372403af8fe6a42b952c30a5ac84a3428114",
                    "size_bytes": 108232989u64
                },
                "windows_x86": {
                    "url": "https://example.invalid/469f-x86.zip",
                    "sha256": "668e09a9bb21ef095e6ed564978ecef4231ac8b6e59a657d25f15586d6a1f8ac",
                    "size_bytes": 111386372u64
                }
            }
        }))
        .expect("test manifest parses")
    }

    fn installed(m: &Ut99Manifest, tag: &str, arch: Arch) -> InstalledBuild {
        let build = if m.stable.tag == tag {
            &m.stable
        } else {
            m.testing.as_ref().unwrap()
        };
        let artifact = match arch {
            Arch::WindowsAmd64 => build.windows_amd64.as_ref(),
            Arch::WindowsX86 => build.windows_x86.as_ref(),
        };
        InstalledBuild {
            tag: tag.to_string(),
            arch,
            sha256: artifact.unwrap().sha256,
        }
    }

    #[test]
    fn stable_player_gets_32bit_469e_and_no_install_is_not_up_to_date() {
        let m = manifest();
        let s = status(&m, &Ut99State::default(), true, None, Some(42));
        assert_eq!(s.sequence, 7);
        assert_eq!(s.expires_at, "2027-01-15T00:00:00+00:00");
        assert_eq!(s.stable_tag, "v469e");
        assert_eq!(s.testing_tag.as_deref(), Some("v469f-rc7"));
        assert_eq!(
            s.selected,
            Some(Ut99SelectedBuild {
                tag: "v469e".to_string(),
                arch: Arch::WindowsX86,
                sha256: m.stable.windows_x86.as_ref().unwrap().sha256,
                size_bytes: 106165760,
                weak_frame_limiter: true,
                downloads: Ut99FreshDownloads {
                    base: 649633792,
                    preset: 0,
                    runtime: 0,
                    content: Some(42),
                },
            })
        );
        assert!(!s.up_to_date);
    }

    /// The fresh-install sizes follow the selected build: its own preset
    /// and settings index, and the runtime files only for the 64-bit build
    /// where the install fetches them by itself.
    #[test]
    fn fresh_downloads_follow_the_selected_build_and_this_machine() {
        let mut m = manifest();
        let artifact = |name: &str, sha256, size_bytes| ncp_manifest::ut99::Artifact {
            url: format!("https://example.invalid/{name}"),
            sha256,
            size_bytes,
        };
        let byte = |b: u8| ncp_manifest::Sha256Digest::from_bytes([b; 32]);
        let approved = ncp_manifest::Sha256Digest::from_hex(
            ncp_host::ut99::vcruntime::APPROVED_RUNTIME_FILES[0],
        )
        .unwrap();
        let testing = m.testing.as_mut().unwrap();
        testing.preset = Some(artifact("preset.zip", byte(1), 1_000));
        testing.preset_settings = Some(artifact("settings.json", byte(2), 200));
        m.vc_runtime_files_amd64 = Some(artifact("vc-runtime.zip", approved, 5_000));
        m.vc_redist_amd64 = Some(artifact("VC_redist.x64.exe", byte(3), 25_000_000));

        let on = |m: &Ut99Manifest, testing_channel, prefer_32bit, system| {
            let state = Ut99State {
                testing_channel,
                prefer_32bit,
                ..Ut99State::default()
            };
            let sel = status(m, &state, true, system, None).selected.unwrap();
            (sel.arch, sel.downloads)
        };
        let wine = Some(RuntimeState::WineBuiltin);

        let (arch, d) = on(&m, true, false, wine);
        assert_eq!(arch, Arch::WindowsAmd64);
        assert_eq!(
            d,
            Ut99FreshDownloads {
                base: 649633792,
                preset: 1_200,
                runtime: 5_000,
                content: None,
            }
        );
        // A missing or old runtime downloads the installer, but only
        // when this launcher trusts the digest in the manifest.
        let missing = Some(RuntimeState::Missing);
        assert_eq!(on(&m, true, false, missing).1.runtime, 0);
        let digest = ncp_host::ut99::vcruntime::APPROVED_INSTALLERS[0];
        let installer = ncp_manifest::Sha256Digest::from_hex(digest).unwrap();
        m.vc_redist_amd64 = Some(artifact("VC_redist.x64.exe", installer, 25_000_000));
        for system in [missing, Some(RuntimeState::TooOld)] {
            assert_eq!(on(&m, true, false, system).1.runtime, 25_000_000);
        }
        for system in [Some(RuntimeState::Ok), None] {
            assert_eq!(on(&m, true, false, system).1.runtime, 0, "{system:?}");
        }
        // The 32-bit build of the same release needs no runtime; the preset
        // serves both architectures.
        let (arch, d) = on(&m, true, true, wine);
        assert_eq!(arch, Arch::WindowsX86);
        assert_eq!((d.preset, d.runtime), (1_200, 0));
        // Stable has no preset of its own.
        assert_eq!(on(&m, false, false, wine).1.preset, 0);

        // A runtime zip this launcher would not unpack is never fetched.
        m.vc_runtime_files_amd64 = Some(artifact("vc-runtime.zip", byte(4), 5_000));
        assert_eq!(on(&m, true, false, wine).1.runtime, 0);
        m.vc_runtime_files_amd64 = None;
        assert_eq!(on(&m, true, false, wine).1.runtime, 0);
    }

    #[test]
    fn testing_player_on_64bit_machine_gets_amd64() {
        let m = manifest();
        let state = Ut99State {
            testing_channel: true,
            ..Ut99State::default()
        };
        let sel = status(&m, &state, true, None, None).selected.unwrap();
        assert_eq!(
            (sel.tag.as_str(), sel.arch),
            ("v469f-rc7", Arch::WindowsAmd64)
        );
    }

    #[test]
    fn prefer_32bit_or_32bit_machine_gets_x86() {
        let m = manifest();
        let prefer = Ut99State {
            testing_channel: true,
            prefer_32bit: true,
            ..Ut99State::default()
        };
        assert_eq!(
            status(&m, &prefer, true, None, None).selected.unwrap().arch,
            Arch::WindowsX86
        );
        let testing = Ut99State {
            testing_channel: true,
            ..Ut99State::default()
        };
        assert_eq!(
            status(&m, &testing, false, None, None)
                .selected
                .unwrap()
                .arch,
            Arch::WindowsX86
        );
    }

    #[test]
    fn up_to_date_only_when_installed_digest_matches_selection() {
        let m = manifest();
        let mut state = Ut99State {
            testing_channel: true,
            installed_build: Some(installed(&m, "v469f-rc7", Arch::WindowsAmd64)),
            ..Ut99State::default()
        };
        assert!(status(&m, &state, true, None, None).up_to_date);
        // Same release, other architecture selected: an update is due.
        state.prefer_32bit = true;
        assert!(!status(&m, &state, true, None, None).up_to_date);
        // Switching back to stable: also due.
        state.prefer_32bit = false;
        state.testing_channel = false;
        assert!(!status(&m, &state, true, None, None).up_to_date);
    }

    #[test]
    fn release_order_follows_oldunreal_tags() {
        let rank = |t| release_rank(t).unwrap();
        assert!(rank("v469e") < rank("v469f-rc7"));
        assert!(rank("v469f-rc7") < rank("v469f-rc8"));
        assert!(rank("v469f-rc8") < rank("v469f-rc10"));
        assert!(rank("v469f-rc10") < rank("v469f"));
        assert!(rank("v469f") < rank("v470a-rc1"));
        for odd in [
            "",
            "469f",
            "v469",
            "vf",
            "v469f-rc",
            "v469f-rcx",
            "v469F",
            "latest",
        ] {
            assert_eq!(release_rank(odd), None, "{odd}");
        }
    }

    #[test]
    fn the_frame_rate_limiter_is_weak_before_469f_rc8() {
        assert!(weak_frame_limiter("v469e"));
        assert!(weak_frame_limiter("v469f-rc7"));
        assert!(!weak_frame_limiter("v469f-rc8"));
        assert!(!weak_frame_limiter("v469f-rc10"));
        assert!(!weak_frame_limiter("v469f"));
        assert!(!weak_frame_limiter("v470a-rc1"));
        // A tag this launcher can't read keeps the warnings.
        for odd in ["", "nightly", "469f", "v469f-rcx"] {
            assert!(weak_frame_limiter(odd), "{odd}");
        }
    }

    /// "Update" is said only for a later release. The cause is never guessed.
    /// Only the tags are judged here; whether a change is due at all is the
    /// digest's business (`up_to_date`).
    #[test]
    fn newer_only_for_a_later_release() {
        let m = manifest();
        let on = |tag: &str, arch, testing| {
            let mut build = installed(&m, "v469f-rc7", Arch::WindowsAmd64);
            build.tag = tag.to_owned();
            build.arch = arch;
            let state = Ut99State {
                testing_channel: testing,
                installed_build: Some(build),
                ..Ut99State::default()
            };
            status(&m, &state, true, None, None)
        };
        // Installed 469e, testing selects RC7.
        assert!(on("v469e", Arch::WindowsX86, true).newer);
        // The community rolled back: installed RC8, the manifest offers RC7.
        assert!(!on("v469f-rc8", Arch::WindowsAmd64, true).newer);
        // Unticking the testing box selects the older 469e.
        assert!(!on("v469f-rc7", Arch::WindowsAmd64, false).newer);
        // Same release: the other architecture, or a re-issued archive.
        assert!(!on("v469f-rc7", Arch::WindowsX86, true).newer);
        // A tag this launcher cannot read.
        assert!(!on("nightly", Arch::WindowsAmd64, true).newer);
        // Nothing installed.
        assert!(!status(&m, &Ut99State::default(), true, None, None).newer);
    }

    // ---------- applying a fetched manifest to the state file ----------

    /// Throwaway keys of both kinds, made the way the manifest crate's tests
    /// make theirs.
    struct TestKeys {
        keypair: KeyPair,
        slh_secret: slh::PrivateKey,
        trust: TrustRoot,
    }

    fn fresh_keys() -> TestKeys {
        let keypair = KeyPair::generate_unencrypted_keypair().expect("keypair generation");
        let pk_box: PublicKeyBox = keypair.pk.to_box().expect("pk to box");
        let minisign = PublicKey::decode(&pk_box.to_string()).expect("pubkey round trip");
        let (slh_public, slh_secret) =
            slh::try_keygen_with_rng(&mut rand_core::OsRng).expect("slh-dsa keygen");
        let slh_public = SlhDsaPublicKey::from_base64(&STANDARD.encode(slh_public.into_bytes()))
            .expect("slh-dsa key round trip");
        TestKeys {
            keypair,
            slh_secret,
            trust: TrustRoot {
                minisign,
                slh_dsa: vec![slh_public],
            },
        }
    }

    /// The test manifest at `sequence`, serialised and signed both ways: what
    /// a fetch returns.
    fn fetched(keys: &TestKeys, sequence: u64) -> (Vec<u8>, ManifestSignatures) {
        let mut m = manifest();
        m.sequence = sequence;
        let json = serde_json::to_vec(&m).unwrap();
        let minisig: SignatureBox = sign(None, &keys.keypair.sk, Cursor::new(&json), None, None)
            .expect("signing should not fail");
        let slh_sig = keys
            .slh_secret
            .try_sign_with_rng(&mut rand_core::OsRng, &json, slh_dsa::CONTEXT, true)
            .expect("slh-dsa signing should not fail");
        let signatures = ManifestSignatures {
            minisig: minisig.into_string(),
            slh_dsa: format!("{}\n{}\n", slh_dsa::ALGORITHM, STANDARD.encode(slh_sig)),
        };
        (json, signatures)
    }

    fn apply(
        path: &Path,
        keys: &TestKeys,
        (json, signatures): &(Vec<u8>, ManifestSignatures),
    ) -> Result<(Ut99Manifest, Ut99State), String> {
        // Inside the test manifest's validity window.
        let now: DateTime<Utc> = "2026-12-20T00:00:00Z".parse().unwrap();
        apply_manifest(
            path,
            json,
            signatures,
            &keys.trust,
            now,
            &Version::new(1, 0, 0),
        )
    }

    /// The tab's state file in `dir`, and the launcher's beside it.
    fn files(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        (
            dir.join(ncp_host::ut99::state::STATE_FILE),
            dir.join("state.json"),
        )
    }

    fn on_disk(path: &Path) -> Ut99State {
        state::read(path).unwrap()
    }

    /// Two checks overlap and the newer one finishes first: the older one is
    /// rejected instead of writing its lower floor back.
    #[test]
    fn an_older_check_finishing_last_does_not_lower_the_floor() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = files(dir.path());
        let keys = fresh_keys();
        // Both fetched before either is applied.
        let (five, six) = (fetched(&keys, 5), fetched(&keys, 6));

        let (_, state) = apply(&path, &keys, &six).unwrap();
        assert_eq!(state.highest_manifest_sequence, 6);
        let err = apply(&path, &keys, &five).unwrap_err();
        let too_old = ncp_manifest::Error::SequenceTooOld { got: 5, minimum: 6 };
        assert_eq!(err, too_old.to_string());
        assert_eq!(on_disk(&path).highest_manifest_sequence, 6);
    }

    /// What the tab saves while the fetch runs survives the apply; only the
    /// floor changes. The launcher's own state file is never written.
    #[test]
    fn a_change_saved_during_the_fetch_survives() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (path, launcher) = files(dir.path());
        let keys = fresh_keys();
        state::update(&path, |s| s.highest_manifest_sequence = 3).unwrap();
        std::fs::write(&launcher, br#"{"highest_manifest_sequence":40}"#).unwrap();

        // The fetch starts; meanwhile the player turns on the testing box.
        let seven = fetched(&keys, 7);
        state::update(&path, |s| s.testing_channel = true).unwrap();

        // Then the fetch completes.
        let (_, returned) = apply(&path, &keys, &seven).unwrap();
        let expected = Ut99State {
            testing_channel: true,
            highest_manifest_sequence: 7,
            ..Ut99State::default()
        };
        assert_eq!(on_disk(&path), expected);
        assert_eq!(returned, expected);
        assert_eq!(
            std::fs::read(&launcher).unwrap(),
            br#"{"highest_manifest_sequence":40}"#
        );
    }

    /// A UT4 save that read the launcher's state file before the tab's check
    /// and writes it back after it can't undo the tab's floor: the two are
    /// separate files.
    #[test]
    fn a_ut4_save_finishing_last_keeps_the_ut99_floor() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (path, launcher) = files(dir.path());
        let keys = fresh_keys();
        ncp_host::state::write(&launcher, &ncp_host::LauncherState::default()).unwrap();
        // UT4 reads its state and starts a slow fetch.
        let mut ut4 = ncp_host::state::read(&launcher).unwrap().unwrap();
        // The tab's check completes meanwhile.
        apply(&path, &keys, &fetched(&keys, 8)).unwrap();
        // UT4 writes the copy it read before.
        ut4.highest_manifest_sequence = 41;
        ncp_host::state::write(&launcher, &ut4).unwrap();
        assert_eq!(on_disk(&path).highest_manifest_sequence, 8);
    }

    /// Re-fetching the manifest already accepted is fine and writes nothing.
    #[test]
    fn an_equal_sequence_is_accepted_without_a_write() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = files(dir.path());
        let keys = fresh_keys();
        // Compact JSON, unlike the launcher's pretty-printed writes, so any
        // rewrite would change the bytes.
        let before = br#"{"highest_manifest_sequence":7}"#;
        std::fs::write(&path, before).unwrap();

        let (m, state) = apply(&path, &keys, &fetched(&keys, 7)).unwrap();
        assert_eq!(m.sequence, 7);
        assert_eq!(state.highest_manifest_sequence, 7);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// The first check on a fresh machine creates the state file, and its
    /// directory, with the floor set.
    #[test]
    fn a_first_run_creates_the_state_file() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = files(&dir.path().join("app-data"));
        let keys = fresh_keys();

        let (_, returned) = apply(&path, &keys, &fetched(&keys, 3)).unwrap();
        let expected = Ut99State {
            highest_manifest_sequence: 3,
            ..Ut99State::default()
        };
        assert_eq!(on_disk(&path), expected);
        assert_eq!(returned, expected);
    }

    /// A manifest with either signature made by another key is refused and
    /// leaves the state file exactly as it was: the floor does not move.
    #[test]
    fn a_manifest_failing_either_signature_changes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = files(dir.path());
        let before = br#"{"highest_manifest_sequence":3}"#;
        std::fs::write(&path, before).unwrap();
        let keys = fresh_keys();
        let (json, good) = fetched(&keys, 9);
        // The same bytes, signed by someone else's keys.
        let (_, theirs) = fetched(&fresh_keys(), 9);

        for signatures in [
            ManifestSignatures {
                minisig: theirs.minisig.clone(),
                ..good.clone()
            },
            ManifestSignatures {
                slh_dsa: theirs.slh_dsa.clone(),
                ..good.clone()
            },
        ] {
            assert!(apply(&path, &keys, &(json.clone(), signatures)).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        // The pair as published still applies.
        let (m, _) = apply(&path, &keys, &(json, good)).unwrap();
        assert_eq!(m.sequence, 9);
    }

    #[test]
    fn a_manifest_request_that_stops_sending_gives_up_at_the_deadline() {
        let (base, served) = stalled::server();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        let deadline = Duration::from_millis(300);
        let state_file = path.clone();
        let (result, took) = stalled::within(Duration::from_secs(10), move || {
            let urls = [
                "manifest.json",
                "manifest.json.minisig",
                "manifest.json.slhdsa",
            ]
            .map(|name| format!("{base}/{name}"));
            tauri::async_runtime::block_on(fetch_verify_from(
                &state_file,
                [&urls[0], &urls[1], &urls[2]],
                deadline,
            ))
        });
        let error = result.expect_err("a stalled manifest is an error");
        println!("after {took:?}: {error}");
        assert_eq!(error, TIMED_OUT);
        assert!(took >= deadline, "gave up after {took:?}");
        // The first request stalled; the check ended there and wrote nothing.
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!path.exists());
    }
}

/// A local HTTP server whose responses stop part way through the body, for
/// the tests of the metadata deadline.
#[cfg(test)]
pub(super) mod stalled {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    /// The 40 body bytes the servers here promise; [`server`] sends the
    /// first 9 of them.
    pub(crate) const BODY: &[u8] = b"{\"partial\":\"the rest arrives on retry.\"}";

    /// Answers every request with a 200 whose headers promise 40 body
    /// bytes, sends the first few and then keeps the connection open without
    /// sending more. Returns the base URL and the count of requests answered.
    pub(crate) fn server() -> (String, Arc<AtomicUsize>) {
        answering(b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\n\r\n{\"partial".to_vec())
    }

    /// Reads every request and sends nothing back, not even headers, keeping
    /// the connection open. Returns the base URL and the count of requests
    /// read.
    pub(crate) fn silent() -> (String, Arc<AtomicUsize>) {
        answering(Vec::new())
    }

    /// A server that stalls, with the bytes of [`BODY`] it sends first.
    pub(crate) type Stall = (fn() -> (String, Arc<AtomicUsize>), u64);

    /// A stall before the headers ([`silent`]) and one after the first
    /// bytes of the body ([`server`]).
    pub(crate) const STALLS: [Stall; 2] = [(silent, 0), (server, 9)];

    /// Answers every request with [`BODY`] from byte `from` on: all of it
    /// with a 200 from 0, the rest with a 206 otherwise.
    pub(crate) fn resuming(from: usize) -> (String, Arc<AtomicUsize>) {
        let rest = &BODY[from..];
        let head = if from == 0 {
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", rest.len())
        } else {
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\n\r\n",
                rest.len(),
                BODY.len() - 1,
                BODY.len()
            )
        };
        answering([head.as_bytes(), rest].concat())
    }

    /// Sends `reply` to every request and keeps the connection open.
    fn answering(reply: Vec<u8>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&served);
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for mut stream in listener.incoming().flatten() {
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
                    request.push(byte[0]);
                }
                count.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(&reply);
                let _ = stream.flush();
                held.push(stream);
            }
        });
        (base, served)
    }

    /// Waits, at most `limit`, until the file at `path` holds `len` bytes.
    pub(crate) fn until_len(path: &std::path::Path, len: u64, limit: Duration) {
        let start = Instant::now();
        while std::fs::metadata(path).map_or(0, |m| m.len()) != len {
            assert!(start.elapsed() < limit, "the first bytes never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `work` started on a thread of its own; the receiver gets its output
    /// and how long it took.
    pub(crate) fn started<T: Send + 'static>(
        work: impl FnOnce() -> T + Send + 'static,
    ) -> mpsc::Receiver<(T, Duration)> {
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || {
            let start = Instant::now();
            let out = work();
            let _ = done.send((out, start.elapsed()));
        });
        result
    }

    /// `work` on a thread of its own, with how long it took; panics when it
    /// has not ended after `limit`, so a wait that never ends fails the test
    /// instead of hanging it.
    pub(crate) fn within<T: Send + 'static>(
        limit: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> (T, Duration) {
        started(work)
            .recv_timeout(limit)
            .expect("the wait did not end in time")
    }

    /// Waits, at most `limit`, until `served` counts `n` requests.
    pub(crate) fn until_served(served: &AtomicUsize, n: usize, limit: Duration) {
        let start = Instant::now();
        while served.load(Ordering::SeqCst) < n {
            assert!(start.elapsed() < limit, "the request never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Checks against the real, published UT99 manifest, through the launcher's
/// own client and fetch-and-verify code. Ignored by default so CI never
/// depends on it. Run after publishing a manifest, after a change to
/// `ncp_net`'s client, and before releasing a launcher:
///
/// ```text
/// cargo test -p netcodeplus-launcher --features ut99 --lib ut99::live_manifest -- --ignored --nocapture
/// ```
#[cfg(test)]
mod live_manifest {
    use super::fetch_verify_at;

    #[test]
    #[ignore = "needs the network and the published UT99 manifest"]
    fn the_published_ut99_manifest_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        let (manifest, state) = tauri::async_runtime::block_on(fetch_verify_at(&path)).unwrap();
        println!(
            "live UT99 manifest seq {} verified; expires {}",
            manifest.sequence, manifest.expires_at
        );
        assert_eq!(state.highest_manifest_sequence, manifest.sequence);
    }
}
