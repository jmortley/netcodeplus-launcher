//! Convergence installation status against the signed manifest.

use serde::Serialize;
use std::path::Path;
#[cfg(debug_assertions)]
use std::path::PathBuf;

/// The current signed offer and managed install state. Historical evidence is
/// tracked separately so a withdrawn or changed offer cannot hide restore controls.
#[derive(Serialize)]
pub struct ConvergenceStatus {
    offered: bool,
    version: Option<String>,
    installed: Option<bool>,
    restorable: bool,
    preview: bool,
    session_mode_supported: bool,
}

fn status_for_entry(
    root: &Path,
    entry: Option<&ncp_manifest::ConvergenceEntry>,
) -> Result<ConvergenceStatus, String> {
    let trust = crate::trust_root::trust_root();
    let restorable = match ncp_host::convergence_install::restorable_with_evidence(root, &trust) {
        Ok(restorable) => restorable,
        Err(error) if entry.is_none() => {
            eprintln!("[convergence_status] restore state unavailable without an offer: {error}");
            false
        }
        Err(error) => return Err(error.to_string()),
    };
    match entry {
        None => Ok(ConvergenceStatus {
            offered: false,
            version: None,
            installed: restorable.then_some(false),
            restorable,
            preview: false,
            session_mode_supported: false,
        }),
        Some(entry) => {
            let installed = match ncp_host::convergence_install::installed_current_with_evidence(
                root, entry, &trust,
            ) {
                Ok(installed) => installed,
                Err(error) if restorable => {
                    eprintln!("[convergence_status] current offer differs from installed evidence: {error}");
                    false
                }
                Err(error) => return Err(error.to_string()),
            };
            Ok(ConvergenceStatus {
                offered: true,
                preview: false,
                version: Some(entry.version.clone()),
                installed: Some(installed),
                restorable,
                // The signed, trust-rooted manifest entry is the DLL's approval:
                // `installed` already means the on-disk vivoxsdk_x64.dll matches
                // `entry.vivox_dll_sha256` from that verified entry, so no
                // separate, launcher-source-baked allowlist is needed here. An
                // add-on update therefore only needs a new signed manifest
                // entry, never a new launcher release. Session mode also needs
                // complete signed service and relay endpoints.
                session_mode_supported: installed
                    && entry
                        .voice_service_url
                        .as_deref()
                        .is_some_and(crate::voice_session::service_url_valid)
                    && crate::voice_session::relay_configuration_valid(
                        entry.voice_relay_host.as_deref().unwrap_or_default(),
                        entry.voice_relay_port.unwrap_or_default(),
                    ),
            })
        }
    }
}

/// Debug-only preview of the Convergence card when the currently published
/// launcher manifest has not activated the offer yet. The DLL hashes identify
/// the maintainer's Convergence 1.0.11 build, and the ZIP fields point at the
/// maintainer-hosted package of that build.
/// Debug installs use `NCP_DEV_CONVERGENCE_PACKAGE`; release builds require
/// the signed manifest entry before downloading this URL.
#[cfg(debug_assertions)]
fn local_preview_entry() -> ncp_manifest::ConvergenceEntry {
    let digest =
        |hex: &str| ncp_manifest::Sha256Digest::from_hex(hex).expect("dev preview hash is valid");
    ncp_manifest::ConvergenceEntry {
        version: "1.0.11".to_string(),
        url: "https://github.com/jmortley/netcodeplus-launcher/releases/download/convergence-1.0.11/Convergence.zip".to_string(),
        sha256: digest("2D42492D2DAE326E63B0245C55981B8DF1081C0DAC9A882E9C7412BA4177A31C"),
        size_bytes: 542295,
        voice_service_url: Some("https://voice.ut4convergence.com".to_string()),
        voice_relay_host: Some("45.66.136.15".to_string()),
        voice_relay_port: Some(52020),
        version_dll_sha256: digest(
            "DA03A3A1F62913369939A7E58A8BF3330238987CA7122194732BA77D25BD73AA",
        ),
        vivox_dll_sha256: digest(
            "157743E125F8DEC36CB645C66295DCBB01FEB8A864AC28C3266A6EA2C587970C",
        ),
        // The game's own Vivox DLL (UT4 build 3525360), the only file an
        // install may back up and later put back.
        approved_original_vivox_sha256: vec![digest(
            "E9922005BC604965CE578FE763066CCD67349AA3085324D3F060E78E343B3228",
        )],
        // No earlier launcher-managed overlay exists, and a stock game has no
        // `version.dll` in this folder.
        approved_version_dll_sha256: Vec::new(),
    }
}

#[cfg(debug_assertions)]
pub(crate) fn dev_preview_entry() -> Option<ncp_manifest::ConvergenceEntry> {
    (std::env::var("NCP_DEV_CONVERGENCE").as_deref() == Ok("1")).then(local_preview_entry)
}

/// Check a selected game against the current verified Convergence offer and
/// historical restore evidence. A changed offer is reported as a stale install,
/// not as a valid current installation. This command does not change game files.
#[tauri::command]
pub async fn convergence_status(
    app: tauri::AppHandle,
    root: String,
) -> Result<ConvergenceStatus, String> {
    let (manifest, _, _, _) = crate::updates::fetch_verify(&app).await?;
    #[cfg(debug_assertions)]
    let preview = dev_preview_entry();
    #[cfg(debug_assertions)]
    let entry = preview.clone().or(manifest.convergence);
    #[cfg(not(debug_assertions))]
    let entry = manifest.convergence;
    let result = status_for_entry(Path::new(&root), entry.as_ref());
    #[cfg(debug_assertions)]
    if preview.is_some() {
        return match result {
            Ok(mut status) => {
                status.preview = true;
                Ok(status)
            }
            Err(error) => {
                eprintln!("[convergence_status] preview state unavailable: {error}");
                Ok(ConvergenceStatus {
                    offered: true,
                    version: entry.as_ref().map(|offer| offer.version.clone()),
                    installed: Some(false),
                    restorable: false,
                    preview: true,
                    session_mode_supported: false,
                })
            }
        };
    }
    result
}

#[cfg(any(windows, test))]
const VOICE_MANIFEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(any(windows, test))]
async fn verified_voice_manifest<T, F, Fut>(
    enabled: bool,
    fetch: F,
    timeout: std::time::Duration,
) -> Result<Option<T>, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    if !enabled {
        return Ok(None);
    }
    tokio::time::timeout(timeout, fetch())
        .await
        .map_err(|_| "voice manifest verification timed out".to_string())?
        .map(Some)
}

#[cfg(windows)]
pub(crate) async fn voice_offer(
    app: &tauri::AppHandle,
    root: &Path,
) -> Result<Option<ncp_manifest::ConvergenceEntry>, String> {
    let Some((manifest, _, _, _)) = verified_voice_manifest(
        true,
        || crate::updates::fetch_verify(app),
        VOICE_MANIFEST_TIMEOUT,
    )
    .await?
    else {
        return Ok(None);
    };
    let Some(entry) = manifest.convergence.clone() else {
        return Ok(None);
    };
    if entry.voice_service_url.is_none()
        || !crate::voice_session::relay_configuration_valid(
            entry.voice_relay_host.as_deref().unwrap_or_default(),
            entry.voice_relay_port.unwrap_or_default(),
        )
    {
        return Ok(None);
    }
    if status_for_entry(root, Some(&entry))?.session_mode_supported {
        Ok(Some(entry))
    } else {
        Ok(None)
    }
}

#[cfg(windows)]
pub(crate) async fn voice_supported(app: &tauri::AppHandle, root: &Path) -> Result<bool, String> {
    Ok(voice_offer(app, root).await?.is_some())
}

#[cfg(windows)]
#[tauri::command]
pub async fn voice_launch_supported(app: tauri::AppHandle, root: String) -> Result<bool, String> {
    voice_supported(&app, Path::new(&root)).await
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
        let canonical_root = root_path
            .canonicalize()
            .map_err(|error| format!("could not resolve game folder: {error}"))?;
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
        #[cfg(not(debug_assertions))]
        if let Err(ncp_host::convergence_install::ConvergenceError::Io(io_error)) = &outcome {
            if io_error.kind() == std::io::ErrorKind::PermissionDenied {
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
    let canonical_root = root_path
        .canonicalize()
        .map_err(|error| format!("could not resolve game folder: {error}"))?;
    let outcome = ncp_host::convergence_install::restore_with_evidence(
        &canonical_root,
        &crate::trust_root::trust_root(),
        ncp_host::convergence_install::shipping_client_running,
    );
    // The elevated worker re-verifies the signed historical evidence itself.
    #[cfg(not(debug_assertions))]
    if let Err(ncp_host::convergence_install::ConvergenceError::Io(io_error)) = &outcome {
        if io_error.kind() == std::io::ErrorKind::PermissionDenied {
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

    let result = ncp_host::convergence_install::install_with_evidence(
        root_path,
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
    let trust = crate::trust_root::trust_root();
    match ncp_host::convergence_install::restore_with_evidence(
        root_path,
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

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn absent_signed_offer_is_not_reported_as_installed_or_available() {
        let status = status_for_entry(Path::new("nonexistent-install"), None).unwrap();
        assert!(!status.offered);
        assert!(status.version.is_none());
        assert!(status.installed.is_none());
        assert!(!status.restorable);
        assert!(!status.preview);
        assert!(!status.session_mode_supported);
    }

    #[test]
    fn disabled_voice_does_not_fetch_a_manifest() {
        let result = tauri::async_runtime::block_on(verified_voice_manifest(
            false,
            || async {
                panic!("disabled voice must not fetch");
                #[allow(unreachable_code)]
                Ok::<(), String>(())
            },
            std::time::Duration::from_millis(20),
        ));
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn voice_manifest_timeout_and_errors_are_not_success() {
        let timeout = tauri::async_runtime::block_on(verified_voice_manifest(
            true,
            || async { std::future::pending::<Result<(), String>>().await },
            std::time::Duration::from_millis(20),
        ));
        assert_eq!(
            timeout,
            Err("voice manifest verification timed out".to_string())
        );
        let failure = tauri::async_runtime::block_on(verified_voice_manifest(
            true,
            || async { Err::<(), String>("verification failed".to_string()) },
            std::time::Duration::from_millis(20),
        ));
        assert_eq!(failure, Err("verification failed".to_string()));
        let success = tauri::async_runtime::block_on(verified_voice_manifest(
            true,
            || async { Ok::<_, String>(42) },
            std::time::Duration::from_millis(20),
        ));
        assert_eq!(success, Ok(Some(42)));
    }

    #[test]
    fn production_voice_manifest_timeout_is_five_seconds() {
        let start = std::time::Instant::now();
        let result = tauri::async_runtime::block_on(verified_voice_manifest(
            true,
            || async { std::future::pending::<Result<(), String>>().await },
            VOICE_MANIFEST_TIMEOUT,
        ));
        assert_eq!(
            result,
            Err("voice manifest verification timed out".to_string())
        );
        assert!(start.elapsed() >= std::time::Duration::from_secs(5));
        assert!(start.elapsed() < std::time::Duration::from_secs(15));
    }
}
