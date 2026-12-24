//! Convergence installation status and voice-ticket enrollment.
//!
//! Checks managed installation state against the signed manifest and redeems
//! one-time exchange codes with the ticket service. Credentials are checked
//! against the signed-in account and stored in SDK-compatible DPAPI files.

use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The current signed offer and managed install state. When no offer is
/// published, installation state is unknown rather than presumed absent.
#[derive(Serialize)]
pub struct ConvergenceStatus {
    offered: bool,
    version: Option<String>,
    installed: Option<bool>,
    preview: bool,
}

fn status_for_entry(
    root: &Path,
    entry: Option<&ncp_manifest::ConvergenceEntry>,
) -> Result<ConvergenceStatus, String> {
    match entry {
        None => Ok(ConvergenceStatus {
            offered: false,
            version: None,
            installed: None,
            preview: false,
        }),
        Some(entry) => Ok(ConvergenceStatus {
            offered: true,
            preview: false,
            version: Some(entry.version.clone()),
            installed: Some(
                ncp_host::convergence_install::installed_current_with_evidence(
                    root,
                    entry,
                    &crate::trust_root::trust_root(),
                )
                .map_err(|error| error.to_string())?,
            ),
        }),
    }
}

/// Debug-only preview of the Convergence card when the currently published
/// launcher manifest has not activated the offer yet. The preview metadata is
/// kept identical to `tools/convergence-manifest-entry.json`, but debug installs
/// use `NCP_DEV_CONVERGENCE_PACKAGE` (or the local build output) rather than the
/// URL. Release builds always require the signed manifest entry.
#[cfg(debug_assertions)]
fn local_preview_entry() -> ncp_manifest::ConvergenceEntry {
    let digest =
        |hex: &str| ncp_manifest::Sha256Digest::from_hex(hex).expect("dev preview hash is valid");
    ncp_manifest::ConvergenceEntry {
        version: "1.0.0".to_string(),
        url: "https://github.com/CounterRebel/voicebypass/releases/download/convergence-v1.0.0/Convergence.zip".to_string(),
        sha256: digest("CFD66B3C3456B51DB9AA6DB6604AE9F4865330E5D7AA44A4BC4E9B80105C613F"),
        size_bytes: 556742,
        version_dll_sha256: digest(
            "E8CF12B8E00A789D58135F25298C16433717942411AF2BCB1B7A4D479A21ED30",
        ),
        vivox_dll_sha256: digest(
            "E109DA657E32E9281C580B5CADA0ECB5DFE95FB12DFCE8AE2BECF07A42F0CEF6",
        ),
        approved_original_vivox_sha256: vec![digest(
            "D20E2C41624A0722B14DF77E44B3B812120741697B3A6E37D2577416FB7B9E91",
        )],
        approved_version_dll_sha256: vec![digest(
            "362679F9405B9CAAEDF2D7F4C7DFE20604E74D048A143FFDEDABD3BB98133C74",
        )],
    }
}

#[cfg(debug_assertions)]
pub(crate) fn dev_preview_entry() -> Option<ncp_manifest::ConvergenceEntry> {
    (std::env::var("NCP_DEV_CONVERGENCE").as_deref() == Ok("1")).then(local_preview_entry)
}

/// Check a selected game against the current verified Convergence offer.
/// A changed manifest or inconsistent local state is reported as an error,
/// not as a valid installation. This command does not change game files.
#[tauri::command]
pub async fn convergence_status(
    app: tauri::AppHandle,
    root: String,
) -> Result<ConvergenceStatus, String> {
    #[cfg(debug_assertions)]
    if let Some(entry) = dev_preview_entry() {
        let installed = ncp_host::convergence_install::installed(Path::new(&root), &entry)
            .map_err(|error| error.to_string())?;
        return Ok(ConvergenceStatus {
            offered: true,
            version: Some(entry.version),
            installed: Some(installed),
            preview: true,
        });
    }
    let (manifest, _, _, _) = crate::updates::fetch_verify(&app).await?;
    status_for_entry(Path::new(&root), manifest.convergence.as_ref())
}

fn convergence_operation_error(error: ncp_host::convergence_install::ConvergenceError) -> String {
    match error {
        ncp_host::convergence_install::ConvergenceError::Io(ref io)
            if io.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            // Release builds hand a `PermissionDenied` write off to the
            // elevated worker before this mapper ever sees it (see
            // `convergence_install`/`convergence_restore`); reaching here in
            // a release build means the elevation attempt itself failed
            // (e.g. UAC was declined) rather than that it is unsupported.
            #[cfg(debug_assertions)]
            {
                format!("Convergence cannot modify this protected game folder; administrator-assisted installation and restore require a release build. Preserve any existing backup. {error}")
            }
            #[cfg(not(debug_assertions))]
            {
                format!("Convergence cannot modify this protected game folder and the administrator-assisted install/restore did not complete. Preserve any existing backup. {error}")
            }
        }
        _ => error.to_string(),
    }
}

/// Download and install the Convergence package from the current signed offer.
/// Re-verifies the archive, DLLs and installation evidence; `consent` permits
/// backing up the existing Vivox DLL. No elevation is performed, and the game
/// must not be running.
#[tauri::command]
pub async fn convergence_install(
    app: tauri::AppHandle,
    root: String,
    consent: bool,
) -> Result<(), String> {
    let root_path = Path::new(&root);
    #[cfg(debug_assertions)]
    if let Some(entry) = dev_preview_entry() {
        let zip_path =
            match std::env::var_os("NCP_DEV_CONVERGENCE_PACKAGE") {
                Some(path) => PathBuf::from(path),
                None => return Err(
                    "set NCP_DEV_CONVERGENCE_PACKAGE to a local Convergence.zip to test an install"
                        .into(),
                ),
            };
        if !zip_path.is_file() {
            return Err(format!(
                "local Convergence package is missing: {}",
                zip_path.display()
            ));
        }
        if !ncp_host::dir_writable(&root_path.join("Engine\\Binaries\\Win64"))
            || !ncp_host::dir_writable(
                &root_path
                    .join("UnrealTournament\\Plugins\\NotForLicensees\\Vivox\\Binaries\\Win64"),
            )
        {
            return elevate_dev_install(&root, &zip_path.to_string_lossy(), consent);
        }
        return ncp_host::convergence_install::install(
            root_path,
            &zip_path,
            &entry,
            consent,
            ncp_host::convergence_install::shipping_client_running,
        )
        .map_err(|error| error.to_string());
    }

    if !consent {
        return Err("Convergence install requires explicit consent".into());
    }
    let (manifest, _, json, signatures) = crate::updates::fetch_verify(&app).await?;
    let entry = manifest
        .convergence
        .ok_or_else(|| "Convergence is not currently offered".to_string())?;
    let state_path = crate::commands::state_path(&app)?;
    let zip_path = std::env::temp_dir().join(format!("ncp-convergence-{}.zip", std::process::id()));
    let client = ncp_net::Client::new().map_err(|error| error.to_string())?;
    if let Err(error) = ncp_net::download(
        &client,
        &entry.url,
        entry.sha256,
        entry.size_bytes,
        &zip_path,
    )
    .await
    {
        let _ = std::fs::remove_file(&zip_path);
        return Err(format!("Convergence download/verify failed: {error}"));
    }
    let result = (|| {
        let guard =
            ncp_host::game_folder_lock::acquire(root_path, std::time::Duration::from_secs(2))
                .map_err(|error| format!("could not acquire the game-folder lock: {error}"))?;
        let state = ncp_host::state::read(&state_path)
            .map_err(|error| format!("could not read the manifest replay floor: {error}"))?
            .ok_or("manifest replay floor is unavailable")?;
        let version = semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .map_err(|error| format!("invalid launcher version: {error}"))?;
        let trust = crate::trust_root::trust_root();
        let evidence = ncp_manifest::ConvergenceInstallationEvidence::capture(
            json.as_bytes(),
            &signatures,
            &trust,
            chrono::Utc::now(),
            &version,
            state.highest_manifest_sequence,
        )
        .map_err(|error| format!("could not verify installation evidence: {error}"))?;
        let canonical_root = guard.canonical_root().to_path_buf();
        let outcome = ncp_host::convergence_install::install_with_evidence(
            &canonical_root,
            &zip_path,
            &entry,
            &evidence,
            &trust,
            consent,
            ncp_host::convergence_install::shipping_client_running,
        );
        // A protected (e.g. `Program Files`) install denies the write; hand the
        // operation to the elevated worker rather than reporting it unsupported.
        // The cooperative lock must not be held across the elevation boundary
        // (see `game_folder_lock` docs), so it is dropped before relaunching;
        // the elevated worker acquires its own for the duration of its
        // one-shot transaction.
        #[cfg(not(debug_assertions))]
        if let Err(ncp_host::convergence_install::ConvergenceError::Io(io_error)) = &outcome {
            if io_error.kind() == std::io::ErrorKind::PermissionDenied {
                drop(guard);
                let staged = crate::elevated::StagedManifest::write(
                    "ncp-convergence-manifest",
                    &json,
                    &signatures,
                )
                .map_err(|error| format!("could not stage manifest for elevation: {error}"))?;
                return elevate_convergence_install(&canonical_root, &zip_path, &staged, consent);
            }
        }
        outcome.map_err(convergence_operation_error)
    })();
    let _ = std::fs::remove_file(&zip_path);
    result
}

/// Check only whether signed historical evidence and backups permit a restore.
#[tauri::command]
pub fn convergence_restorable(root: String) -> Result<bool, String> {
    ncp_host::convergence_install::restorable_with_evidence(
        Path::new(&root),
        &crate::trust_root::trust_root(),
    )
    .map_err(|error| error.to_string())
}

/// Restore the pre-install DLLs using the signed evidence captured at install
/// time. The game must not be running. Historical evidence authorizes restore
/// even if the currently published offer has since changed or disappeared.
#[tauri::command]
pub async fn convergence_restore(root: String) -> Result<(), String> {
    let root_path = Path::new(&root);
    #[cfg(debug_assertions)]
    if let Some(entry) = dev_preview_entry() {
        if !ncp_host::dir_writable(&root_path.join("Engine\\Binaries\\Win64"))
            || !ncp_host::dir_writable(
                &root_path
                    .join("UnrealTournament\\Plugins\\NotForLicensees\\Vivox\\Binaries\\Win64"),
            )
        {
            return elevate_dev_restore(&root);
        }
        return ncp_host::convergence_install::restore(
            root_path,
            &entry,
            ncp_host::convergence_install::shipping_client_running,
        )
        .map_err(|error| error.to_string());
    }
    let guard = ncp_host::game_folder_lock::acquire(root_path, std::time::Duration::from_secs(2))
        .map_err(|error| format!("could not acquire the game-folder lock: {error}"))?;
    let canonical_root = guard.canonical_root().to_path_buf();
    let outcome = ncp_host::convergence_install::restore_with_evidence(
        &canonical_root,
        &crate::trust_root::trust_root(),
        ncp_host::convergence_install::shipping_client_running,
    );
    // Same protected-folder handoff as install: drop the cooperative lock
    // before relaunching elevated (it is not held across that boundary), and
    // let the elevated worker re-verify the signed historical evidence itself
    // straight off disk.
    #[cfg(not(debug_assertions))]
    if let Err(ncp_host::convergence_install::ConvergenceError::Io(io_error)) = &outcome {
        if io_error.kind() == std::io::ErrorKind::PermissionDenied {
            drop(guard);
            return elevate_convergence_restore(&canonical_root);
        }
    }
    outcome.map_err(convergence_operation_error)
}

#[cfg(debug_assertions)]
fn elevate_dev_restore(root: &str) -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|error| format!("cannot locate launcher: {error}"))?;
    let args = vec![
        "--elevated-convergence-restore".to_string(),
        "--root".to_string(),
        root.to_string(),
    ];
    match ncp_host::run_elevated(&exe, &args) {
        Ok(0) => Ok(()),
        Ok(code) => Err(format!(
            "elevated Convergence restore failed (exit code {code})"
        )),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(debug_assertions)]
fn elevate_dev_install(root: &str, zip: &str, consent: bool) -> Result<(), String> {
    if !consent {
        return Err("Convergence install requires explicit consent".into());
    }
    let exe =
        std::env::current_exe().map_err(|error| format!("cannot locate launcher: {error}"))?;
    let args = vec![
        "--elevated-convergence-install".to_string(),
        "--root".to_string(),
        root.to_string(),
        "--zip".to_string(),
        zip.to_string(),
    ];
    match ncp_host::run_elevated(&exe, &args) {
        Ok(0) => Ok(()),
        Ok(code) => Err(format!(
            "elevated Convergence install failed (exit code {code})"
        )),
        Err(error) => Err(error.to_string()),
    }
}

/// Headless debug worker for the local Convergence payload preview. Release
/// builds never expose this path; production installs must use a signed offer
/// and its independently verified evidence envelope.
#[cfg(debug_assertions)]
pub fn run_elevated_dev_restore(args: &[String]) -> i32 {
    let mut root = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--root" {
            root = args.get(i + 1).cloned();
            i += 2;
        } else {
            i += 1;
        }
    }
    let Some(root) = root else { return 2 };
    let entry = local_preview_entry();
    match ncp_host::convergence_install::restore(
        Path::new(&root),
        &entry,
        ncp_host::convergence_install::shipping_client_running,
    ) {
        Ok(()) => 0,
        Err(error) => {
            let _ = std::fs::write(
                std::env::temp_dir().join("ncp-elevated-convergence.log"),
                error.to_string(),
            );
            1
        }
    }
}

#[cfg(debug_assertions)]
pub fn run_elevated_dev_install(args: &[String]) -> i32 {
    let mut root = None;
    let mut zip = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                root = args.get(i + 1).cloned();
                i += 2;
            }
            "--zip" => {
                zip = args.get(i + 1).cloned();
                i += 2;
            }
            _ => i += 1,
        }
    }
    let (Some(root), Some(zip)) = (root, zip) else {
        return 2;
    };
    let entry = local_preview_entry();
    match ncp_host::convergence_install::install(
        Path::new(&root),
        Path::new(&zip),
        &entry,
        true,
        ncp_host::convergence_install::shipping_client_running,
    ) {
        Ok(()) => 0,
        Err(error) => {
            let _ = std::fs::write(
                std::env::temp_dir().join("ncp-elevated-convergence.log"),
                error.to_string(),
            );
            1
        }
    }
}

/// Re-launch the current (unelevated) process with `runas` to run the
/// production elevated Convergence install worker, passing only file *paths*:
/// the staged, already-downloaded zip and the staged manifest/signatures. The
/// worker (release builds only, see [`run_elevated_convergence_install`])
/// re-verifies all of it from scratch; nothing here is trusted by the worker.
#[cfg(not(debug_assertions))]
fn elevate_convergence_install(
    root: &Path,
    zip_path: &Path,
    staged: &crate::elevated::StagedManifest,
    consent: bool,
) -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|error| format!("cannot locate launcher: {error}"))?;
    let mut args = vec![
        "--elevated-convergence-install".to_string(),
        "--root".to_string(),
        root.to_string_lossy().into_owned(),
        "--zip".to_string(),
        zip_path.to_string_lossy().into_owned(),
    ];
    args.extend(staged.args());
    args.push("--consent".to_string());
    args.push(if consent { "1".into() } else { "0".into() });
    match ncp_host::run_elevated(&exe, &args) {
        Ok(0) => Ok(()),
        Ok(code) => Err(format!(
            "elevated Convergence install failed (exit code {code})"
        )),
        Err(error) => Err(error.to_string()),
    }
}

/// Same handoff for restore. No manifest is staged: the worker reads the
/// signed historical evidence from the backup on disk and verifies it itself
/// against the compiled-in trust root, exactly as the unelevated path does.
#[cfg(not(debug_assertions))]
fn elevate_convergence_restore(root: &Path) -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|error| format!("cannot locate launcher: {error}"))?;
    let args = vec![
        "--elevated-convergence-restore".to_string(),
        "--root".to_string(),
        root.to_string_lossy().into_owned(),
    ];
    match ncp_host::run_elevated(&exe, &args) {
        Ok(0) => Ok(()),
        Ok(code) => Err(format!(
            "elevated Convergence restore failed (exit code {code})"
        )),
        Err(error) => Err(error.to_string()),
    }
}

/// Production elevated Convergence install worker. Runs at HIGH integrity but
/// is invoked by a LOWER integrity caller, so — exactly like the workers in
/// `elevated.rs` — it trusts nothing it was handed except file *paths*, and
/// re-derives every security-relevant fact itself:
///
/// 1. Re-verifies the staged manifest + both signatures against the
///    compiled-in trust root and the persisted replay floor (read
///    independently, not taken as an argument), then takes the Convergence
///    entry from the *verified* manifest.
/// 2. Re-captures the installation evidence itself from that same verified
///    manifest data, rather than trusting any evidence file the caller might
///    hand over.
/// 3. Only ever writes into a root that [`ncp_host::check_install`] confirms
///    is a genuine UT4 install — an attacker cannot fabricate one in a
///    protected location they could not already write to.
/// 4. Delegates the actual file transaction to
///    [`ncp_host::convergence_install::install_with_evidence`], which
///    independently re-verifies the evidence against the entry before
///    touching any file. `consent` only permits backing up the existing
///    Vivox DLL; it cannot widen what gets written.
///
/// Returns a process exit code: `0` on success. Diagnostics are written to
/// `%TEMP%\ncp-elevated-convergence.log` (the elevated child is a
/// GUI-subsystem process, so stderr is invisible to the parent).
#[cfg(not(debug_assertions))]
pub fn run_elevated_convergence_install(args: &[String]) -> i32 {
    let log_path = std::env::temp_dir().join("ncp-elevated-convergence.log");
    let mut root: Option<String> = None;
    let mut zip: Option<String> = None;
    let mut manifest_path: Option<String> = None;
    let mut sig_path: Option<String> = None;
    let mut pq_sig_path: Option<String> = None;
    let mut consent = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                root = args.get(i + 1).cloned();
                i += 2;
            }
            "--zip" => {
                zip = args.get(i + 1).cloned();
                i += 2;
            }
            "--manifest" => {
                manifest_path = args.get(i + 1).cloned();
                i += 2;
            }
            "--sig" => {
                sig_path = args.get(i + 1).cloned();
                i += 2;
            }
            "--pq-sig" => {
                pq_sig_path = args.get(i + 1).cloned();
                i += 2;
            }
            "--consent" => {
                consent = args.get(i + 1).map(|v| v == "1").unwrap_or(false);
                i += 2;
            }
            _ => i += 1,
        }
    }
    let (Some(root), Some(zip), Some(manifest_path), Some(sig_path), Some(pq_sig_path)) =
        (root, zip, manifest_path, sig_path, pq_sig_path)
    else {
        let _ = std::fs::write(
            &log_path,
            "elevated-convergence-install: missing --root/--zip/--manifest/--sig/--pq-sig\n",
        );
        return 2;
    };

    let trust = crate::trust_root::trust_root();
    let version = match semver::Version::parse(env!("CARGO_PKG_VERSION")) {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::write(&log_path, format!("invalid launcher version: {e}\n"));
            return 2;
        }
    };
    let json_bytes = match std::fs::read(&manifest_path) {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::write(
                &log_path,
                format!("cannot read manifest {manifest_path}: {e}\n"),
            );
            return 2;
        }
    };
    let read_sig = |path: &str| {
        std::fs::read_to_string(path).map_err(|e| format!("cannot read signature {path}: {e}"))
    };
    let (minisig, slh_dsa) = match (read_sig(&sig_path), read_sig(&pq_sig_path)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            let _ = std::fs::write(&log_path, format!("{e}\n"));
            return 2;
        }
    };
    let signatures = ncp_manifest::ManifestSignatures { minisig, slh_dsa };
    let floor = crate::elevated::persisted_replay_floor();
    let manifest = match ncp_manifest::Manifest::load_and_verify(
        &json_bytes,
        &signatures,
        &trust,
        chrono::Utc::now(),
        &version,
        floor,
    ) {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::write(&log_path, format!("manifest verification FAILED: {e}\n"));
            return 3;
        }
    };
    let Some(entry) = manifest.convergence.clone() else {
        let _ = std::fs::write(
            &log_path,
            "verified manifest advertises no Convergence package\n",
        );
        return 3;
    };
    let evidence = match ncp_manifest::ConvergenceInstallationEvidence::capture(
        &json_bytes,
        &signatures,
        &trust,
        chrono::Utc::now(),
        &version,
        floor,
    ) {
        Ok(e) => e,
        Err(e) => {
            let _ = std::fs::write(
                &log_path,
                format!("could not build installation evidence: {e}\n"),
            );
            return 3;
        }
    };

    let root_path = Path::new(&root);
    let mod_paks = ncp_host::default_mod_paks_dir().unwrap_or_default();
    if ncp_host::check_install(root_path, mod_paks).is_none() {
        let _ = std::fs::write(
            &log_path,
            format!("REJECTED (not a UT4 install root): {root}\n"),
        );
        return 4;
    }

    // The parent's cooperative lock is not held across the elevation boundary
    // (see `game_folder_lock` docs); acquire our own briefly for the duration
    // of this one-shot transaction.
    let guard =
        match ncp_host::game_folder_lock::acquire(root_path, std::time::Duration::from_secs(5)) {
            Ok(g) => g,
            Err(e) => {
                let _ = std::fs::write(
                    &log_path,
                    format!("could not acquire game-folder lock: {e}\n"),
                );
                return 5;
            }
        };
    let result = ncp_host::convergence_install::install_with_evidence(
        guard.canonical_root(),
        Path::new(&zip),
        &entry,
        &evidence,
        &trust,
        consent,
        ncp_host::convergence_install::shipping_client_running,
    );
    match result {
        Ok(()) => {
            let _ = std::fs::write(&log_path, "done: install\n");
            0
        }
        Err(e) => {
            let _ = std::fs::write(&log_path, format!("FAILED: {e}\n"));
            1
        }
    }
}

/// Production elevated Convergence restore worker. No manifest is staged: the
/// worker reads the signed historical evidence straight out of the backup on
/// disk and verifies it itself against the compiled-in trust root, via
/// [`ncp_host::convergence_install::restore_with_evidence`] — the same
/// historical-evidence-only authority the unelevated path uses.
#[cfg(not(debug_assertions))]
pub fn run_elevated_convergence_restore(args: &[String]) -> i32 {
    let log_path = std::env::temp_dir().join("ncp-elevated-convergence.log");
    let mut root: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--root" {
            root = args.get(i + 1).cloned();
            i += 2;
        } else {
            i += 1;
        }
    }
    let Some(root) = root else {
        let _ = std::fs::write(&log_path, "elevated-convergence-restore: missing --root\n");
        return 2;
    };
    let root_path = Path::new(&root);
    let mod_paks = ncp_host::default_mod_paks_dir().unwrap_or_default();
    if ncp_host::check_install(root_path, mod_paks).is_none() {
        let _ = std::fs::write(
            &log_path,
            format!("REJECTED (not a UT4 install root): {root}\n"),
        );
        return 4;
    }
    let guard =
        match ncp_host::game_folder_lock::acquire(root_path, std::time::Duration::from_secs(5)) {
            Ok(g) => g,
            Err(e) => {
                let _ = std::fs::write(
                    &log_path,
                    format!("could not acquire game-folder lock: {e}\n"),
                );
                return 5;
            }
        };
    let trust = crate::trust_root::trust_root();
    match ncp_host::convergence_install::restore_with_evidence(
        guard.canonical_root(),
        &trust,
        ncp_host::convergence_install::shipping_client_running,
    ) {
        Ok(()) => {
            let _ = std::fs::write(&log_path, "done: restore\n");
            0
        }
        Err(e) => {
            let _ = std::fs::write(&log_path, format!("FAILED: {e}\n"));
            1
        }
    }
}

const ENROLL_URL: &str = "https://45-66-136-15.sslip.io/enroll";
const RESPONSE_MAX_BYTES: u64 = 16 * 1024;
const TICKET_VERSION: u8 = 1;
const ACCOUNT_ID_BYTES: usize = 16;
const TICKET_BYTES: usize = 1 + ACCOUNT_ID_BYTES + 8 + 32;
const RELAY_KEY_BYTES: usize = 32;

#[derive(Deserialize)]
struct EnrollmentResponse {
    ticket: String,
    relay_key: String,
}

struct EnrollmentCredentials {
    ticket: Vec<u8>,
    relay_key: [u8; RELAY_KEY_BYTES],
    expires_at: u64,
}

pub(crate) struct VoiceEnrollment {
    pub expires_at: u64,
}

/// Enrolls the supplied one-time code for `expected_account_id` and persists
/// both credentials in the SDK-compatible current-user credential files. Returns
/// the validated ticket expiry as Unix seconds after successful storage.
///
/// The code is consumed by the service; callers should supply a freshly minted
/// code and must not retry this function with the same code after an ambiguous
/// network failure.
#[cfg(not(windows))]
pub async fn enroll_voice_ticket(
    _exchange_code: &str,
    _expected_account_id: &str,
) -> Result<VoiceEnrollment, String> {
    Err("voice ticket enrollment is only supported on Windows".into())
}

#[cfg(windows)]
pub async fn enroll_voice_ticket(
    exchange_code: &str,
    expected_account_id: &str,
) -> Result<VoiceEnrollment, String> {
    let expected_account = parse_hex::<ACCOUNT_ID_BYTES>(expected_account_id)
        .map_err(|_| "expected account id must be exactly 32 hexadecimal characters".to_string())?;
    if exchange_code.is_empty() || exchange_code.len() > 256 {
        return Err("enrollment exchange code is missing or exceeds 256 bytes".into());
    }

    let client = ncp_net::Client::credential_client().map_err(|error| {
        format!(
            "could not initialize the ticket-service HTTP client: {}",
            network_error(error, exchange_code)
        )
    })?;
    let body = serde_json::json!({ "exchange_code": exchange_code }).to_string();
    let response = ncp_net::post_json(&client, ENROLL_URL, &[], body, RESPONSE_MAX_BYTES)
        .await
        .map_err(|error| {
            format!(
                "ticket-service enrollment request failed: {}",
                network_error(error, exchange_code)
            )
        })?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is before the Unix epoch".to_string())?
        .as_secs();
    let mut credentials = parse_enrollment_response(&response, &expected_account, now)?;
    let stored = store_credentials(&credentials.ticket, &credentials.relay_key);
    credentials.ticket.fill(0);
    credentials.relay_key.fill(0);
    stored.map(|()| VoiceEnrollment {
        expires_at: credentials.expires_at,
    })
}

// Never include response bodies or redirected URLs in diagnostics. Reqwest can
// attach a redirect URL, so discard URL-bearing source messages as well.
fn network_error(error: ncp_net::NetError, code: &str) -> String {
    use std::error::Error;
    match error {
        ncp_net::NetError::Http(error) => {
            let error = error.without_url();
            let mut messages = vec![error.to_string()];
            let mut source = error.source();
            while let Some(cause) = source {
                let message = cause.to_string();
                let lower = message.to_ascii_lowercase();
                if !lower.contains("http://") && !lower.contains("https://") {
                    messages.push(message);
                }
                source = cause.source();
            }
            messages.join(": ").replace(code, "[redacted]")
        }
        ncp_net::NetError::HttpStatus { status, .. } => format!("HTTP status {status}"),
        ncp_net::NetError::ResponseTooLarge { max, .. } => format!("response exceeded {max} bytes"),
        ncp_net::NetError::NotUtf8 { .. } => "response was not UTF-8".into(),
        ncp_net::NetError::Io(error) => format!("network I/O error: {error}"),
        _ => "unexpected network error".into(),
    }
}

fn parse_enrollment_response(
    response: &str,
    expected_account: &[u8; ACCOUNT_ID_BYTES],
    now_unix: u64,
) -> Result<EnrollmentCredentials, String> {
    let response: EnrollmentResponse = serde_json::from_str(response)
        .map_err(|_| "ticket service returned malformed enrollment JSON".to_string())?;

    let ticket = decode_hex(&response.ticket, TICKET_BYTES)
        .map_err(|_| "ticket service returned a malformed ticket encoding".to_string())?;
    if ticket[0] != TICKET_VERSION {
        return Err("ticket service returned an unsupported ticket version".into());
    }

    let account_start = 1;
    let account_end = account_start + ACCOUNT_ID_BYTES;
    if ticket[account_start..account_end] != expected_account[..] {
        return Err("ticket account does not match the expected account".into());
    }

    let expiry_start = account_end;
    let expiry_end = expiry_start + 8;
    let expires_at = u64::from_be_bytes(
        ticket[expiry_start..expiry_end]
            .try_into()
            .expect("ticket size was checked"),
    );
    if expires_at <= now_unix {
        return Err("ticket service returned an expired ticket".into());
    }

    let relay_key = parse_hex::<RELAY_KEY_BYTES>(&response.relay_key)
        .map_err(|_| "ticket service did not provide a valid 32-byte relay key".to_string())?;

    Ok(EnrollmentCredentials {
        ticket,
        relay_key,
        expires_at,
    })
}

fn decode_hex(text: &str, expected_bytes: usize) -> Result<Vec<u8>, ()> {
    if text.len() != expected_bytes * 2 || !text.is_ascii() {
        return Err(());
    }
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(expected_bytes);
    for pair in bytes.chunks_exact(2) {
        let high = hex_nibble(pair[0]).ok_or(())?;
        let low = hex_nibble(pair[1]).ok_or(())?;
        decoded.push((high << 4) | low);
    }
    Ok(decoded)
}

fn parse_hex<const N: usize>(text: &str) -> Result<[u8; N], ()> {
    let bytes = decode_hex(text, N)?;
    bytes.try_into().map_err(|_| ())
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(windows)]
fn prepare_voice_directory() -> Result<std::path::PathBuf, String> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "could not resolve LOCALAPPDATA for voice credentials".to_string())?;
    let directory = std::path::PathBuf::from(local_app_data).join("UT4VoiceRelay");
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("could not create the voice credential directory: {error}"))?;
    ensure_connection_config(
        &directory,
        std::env::var_os("VIVOX_RELAY_HOST"),
        std::env::var_os("VIVOX_RELAY_PORT"),
    )?;
    Ok(directory)
}

/// Validate per-user settings before minting an enrollment exchange code.
#[cfg(windows)]
pub(crate) fn prepare_voice_configuration() -> Result<(), String> {
    prepare_voice_directory().map(|_| ())
}

#[cfg(not(windows))]
pub(crate) fn prepare_voice_configuration() -> Result<(), String> {
    Err("voice ticket enrollment is only supported on Windows".into())
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn replace_credential_file(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both paths are live, NUL-terminated UTF-16 buffers. The staged
    // file is in the destination directory, so replacement stays on one volume.
    if unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn store_credentials(ticket: &[u8], relay_key: &[u8; RELAY_KEY_BYTES]) -> Result<(), String> {
    static STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = STORE_LOCK
        .lock()
        .map_err(|_| "voice credential store lock is poisoned".to_string())?;
    let directory = prepare_voice_directory()?;
    let protected_ticket = protect(ticket)?;
    let protected_key = protect(relay_key)?;
    store_protected(
        &directory,
        &protected_ticket,
        &protected_key,
        replace_credential_file,
    )
}

// Files contain only DPAPI ciphertext. Each is created exclusively in the
// destination directory, so replacement stays on the same filesystem.
#[cfg(any(windows, test))]
struct StagedFile {
    path: std::path::PathBuf,
    preserve: bool,
}

#[cfg(any(windows, test))]
impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.preserve {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(any(windows, test))]
fn stage_file(directory: &std::path::Path) -> std::io::Result<(StagedFile, std::fs::File)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            ".convergence-{}-{sequence}.stage",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => {
                return Ok((
                    StagedFile {
                        path,
                        preserve: false,
                    },
                    file,
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a unique staging file",
    ))
}

#[cfg(any(windows, test))]
fn stage_bytes(directory: &std::path::Path, data: &[u8]) -> std::io::Result<StagedFile> {
    use std::io::Write;
    let (staged, mut file) = stage_file(directory)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(staged)
}

#[cfg(windows)]
fn validate_endpoint(host: &str, port: &str) -> Result<(), String> {
    if host.is_empty()
        || host.len() >= 255
        || !host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
    {
        return Err("invalid relay host in voice connection configuration".into());
    }
    if port.is_empty()
        || port.len() >= 15
        || !port.bytes().all(|c| c.is_ascii_digit())
        || !matches!(port.parse::<u32>(), Ok(1..=65535))
    {
        return Err("invalid relay port in voice connection configuration".into());
    }
    Ok(())
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn validate_connection_config(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::System::WindowsProgramming::GetPrivateProfileStringW;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("could not inspect voice connection configuration: {error}"))?;
    if !metadata.file_type().is_file() || metadata.file_attributes() & 0x400 != 0 {
        return Err("voice connection configuration is not a regular file".into());
    }
    let absolute = std::fs::canonicalize(path)
        .map_err(|error| format!("could not resolve voice connection configuration: {error}"))?;
    let path: Vec<u16> = absolute.as_os_str().encode_wide().chain(Some(0)).collect();
    let read = |key: &str, size: usize| -> Result<String, String> {
        let section: Vec<u16> = "Connection".encode_utf16().chain(Some(0)).collect();
        let key: Vec<u16> = key.encode_utf16().chain(Some(0)).collect();
        let empty = [0u16];
        let mut value = vec![0u16; size];
        // SAFETY: all strings are NUL-terminated and the output buffer is sized for the call.
        let length = unsafe {
            GetPrivateProfileStringW(
                section.as_ptr(),
                key.as_ptr(),
                empty.as_ptr(),
                value.as_mut_ptr(),
                size as u32,
                path.as_ptr(),
            )
        } as usize;
        if length == 0 || length >= size - 1 {
            return Err("voice connection configuration requires relay_host and relay_port".into());
        }
        String::from_utf16(&value[..length])
            .map_err(|_| "invalid voice connection configuration encoding".into())
    };
    validate_endpoint(&read("relay_host", 256)?, &read("relay_port", 16)?)
}

#[cfg(windows)]
fn ensure_connection_config(
    directory: &std::path::Path,
    host: Option<std::ffi::OsString>,
    port: Option<std::ffi::OsString>,
) -> Result<(), String> {
    let destination = directory.join("connection.ini");
    match std::fs::symlink_metadata(&destination) {
        Ok(_) => return validate_connection_config(&destination),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "could not inspect voice connection configuration: {error}"
            ));
        }
    }
    let setting = |value: Option<std::ffi::OsString>, default: &str| -> Result<String, String> {
        match value {
            Some(value) if !value.is_empty() => value
                .into_string()
                .map_err(|_| "legacy relay setting is not valid Unicode".into()),
            _ => Ok(default.to_string()),
        }
    };
    let host = setting(host, "45.66.136.15")?;
    let port = setting(port, "52020")?;
    validate_endpoint(&host, &port)?;
    let contents = format!("[Connection]\r\nrelay_host={host}\r\nrelay_port={port}\r\n");
    let staged = stage_bytes(directory, contents.as_bytes())
        .map_err(|error| format!("could not stage voice connection configuration: {error}"))?;
    match std::fs::hard_link(&staged.path, &destination) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(format!(
                "could not save voice connection configuration: {error}"
            ));
        }
    }
    validate_connection_config(&destination)
}

#[cfg(any(windows, test))]
fn store_protected(
    directory: &std::path::Path,
    ticket: &[u8],
    key: &[u8],
    mut replace: impl FnMut(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> Result<(), String> {
    use std::io::ErrorKind;
    let ticket_path = directory.join("relay-ticket.bin");
    let key_path = directory.join("relay-ticket.bin.transport-key");
    let staged_ticket =
        stage_bytes(directory, ticket).map_err(|e| format!("could not stage voice ticket: {e}"))?;
    let staged_key =
        stage_bytes(directory, key).map_err(|e| format!("could not stage relay key: {e}"))?;

    let mut backup = match std::fs::File::open(&ticket_path) {
        Ok(mut old) => {
            let (backup, mut file) = stage_file(directory)
                .map_err(|e| format!("could not create ticket backup: {e}"))?;
            std::io::copy(&mut old, &mut file)
                .and_then(|_| file.sync_all())
                .map_err(|e| format!("could not back up voice ticket: {e}"))?;
            Some(backup)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(format!("could not read existing voice ticket: {e}")),
    };
    replace(&staged_ticket.path, &ticket_path)
        .map_err(|e| format!("could not replace voice ticket: {e}"))?;
    if let Err(error) = replace(&staged_key.path, &key_path) {
        let rollback = match backup.as_mut() {
            Some(old) => match replace(&old.path, &ticket_path) {
                Ok(()) => Ok(()),
                Err(error) => {
                    old.preserve = true;
                    Err(format!(
                        "{error}; encrypted backup retained at {}",
                        old.path.display()
                    ))
                }
            },
            None => std::fs::remove_file(&ticket_path).map_err(|e| e.to_string()),
        };
        return match rollback {
            Ok(()) => Err(format!(
                "could not replace relay key: {error}; ticket rolled back"
            )),
            Err(rollback) => Err(format!(
                "could not replace relay key: {error}; ticket rollback failed: {rollback}"
            )),
        };
    }
    Ok(())
}

/// Protects bytes with DPAPI's default CurrentUser scope in the raw blob
/// format used by the SDK. The unsafe blocks only call Windows and copy the
/// OS-owned output while its pointer is live.
#[cfg(windows)]
#[allow(unsafe_code)]
fn protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let description: Vec<u16> = "UT4VoiceRelay ticket\0".encode_utf16().collect();
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| "credential data exceeds the DPAPI size limit".to_string())?,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: input and description point to live, sized buffers; optional
    // entropy/prompt pointers are null; output is initialized for the API to
    // fill. On success Windows owns output.pbData and it is released below.
    let protected = unsafe {
        CryptProtectData(
            &input,
            description.as_ptr(),
            std::ptr::null(),
            std::ptr::null::<c_void>(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if protected == 0 {
        return Err(format!(
            "Windows DPAPI could not protect voice credentials: {}",
            std::io::Error::last_os_error()
        ));
    }
    if output.pbData.is_null() || output.cbData == 0 {
        if !output.pbData.is_null() {
            // SAFETY: output.pbData was allocated by CryptProtectData.
            unsafe { LocalFree(output.pbData.cast::<c_void>() as HLOCAL) };
        }
        return Err("Windows DPAPI returned an empty protected credential".into());
    }

    // SAFETY: DPAPI returned a non-null allocation of cbData bytes. Copy it
    // before freeing the OS allocation; the file receives its raw blob format.
    let protected_bytes =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    // SAFETY: output.pbData is the allocation returned by CryptProtectData.
    unsafe { LocalFree(output.pbData.cast::<c_void>() as HLOCAL) };

    Ok(protected_bytes)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn credential_renewal_replaces_ticket_and_relay_key() {
        let directory = tempfile::tempdir().unwrap();
        let ticket = directory.path().join("relay-ticket.bin");
        let key = directory.path().join("relay-ticket.bin.transport-key");
        std::fs::write(&ticket, b"old-ticket").unwrap();
        std::fs::write(&key, b"old-key").unwrap();

        store_protected(
            directory.path(),
            b"renewed-ticket",
            b"rotated-key",
            replace_credential_file,
        )
        .unwrap();

        assert_eq!(std::fs::read(ticket).unwrap(), b"renewed-ticket");
        assert_eq!(std::fs::read(key).unwrap(), b"rotated-key");
    }
}
