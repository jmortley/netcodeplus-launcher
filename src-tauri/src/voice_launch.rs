//! Separate Windows-only launch path for a verified isolated voice SDK.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use tauri::Manager;

#[derive(serde::Serialize)]
pub struct VoiceLaunchOutcome {
    warning: Option<String>,
    deferred_window_action: Option<String>,
}

/// The backend revalidates the signed offer and installation before touching
/// account state. Failure here occurs before spawn and permits a normal launch.
#[tauri::command]
pub async fn launch_game_with_voice(
    app: tauri::AppHandle,
    root: String,
    args: Vec<String>,
    priority: String,
    affinity_mask_hex: Option<String>,
    window_action: String,
) -> Result<VoiceLaunchOutcome, String> {
    let install = ncp_host::check_install(
        Path::new(&root),
        ncp_host::default_mod_paks_dir().ok_or("mod directory unavailable")?,
    )
    .ok_or("not a UT4 install")?;
    let voice_offer = crate::convergence::voice_offer(&app, &install.root)
        .await
        .map_err(|_| "VOICE_UNSUPPORTED: signed voice status could not be verified")?
        .ok_or("VOICE_UNSUPPORTED: isolated voice is not approved for this installation")?;
    let service_url = voice_offer
        .voice_service_url
        .as_deref()
        .ok_or("VOICE_UNSUPPORTED: signed voice offer has no service URL")?;
    let relay_host = voice_offer
        .voice_relay_host
        .as_deref()
        .ok_or("VOICE_UNSUPPORTED: signed voice offer has no relay host")?;
    let relay_port = voice_offer
        .voice_relay_port
        .filter(|port| *port != 0)
        .ok_or("VOICE_UNSUPPORTED: signed voice offer has no relay port")?;
    let configured = crate::voice_session::service_configuration_verified(service_url)
        .await
        .map_err(|_| "VOICE_UNSUPPORTED: voice service configuration could not be verified")?;
    if !configured {
        return Err("VOICE_UNSUPPORTED: voice service configuration is not approved".into());
    }
    let path = crate::commands::shadow_gate(&install.executable)?;
    let mask = affinity_mask_hex
        .as_deref()
        .map(ncp_host::parse_mask_hex)
        .transpose()
        .map_err(|e| format!("invalid affinity mask: {e}"))?
        .flatten();
    let saved = ncp_host::state::read(&crate::commands::state_path(&app)?)
        .ok()
        .flatten();
    let args = ncp_host::with_window_mode(
        ncp_host::with_dx12(args, saved.as_ref().is_some_and(|s| s.launch_dx12)),
        saved.as_ref().is_some_and(|s| s.launch_windowed),
    );
    let mut args = args;
    let mut auth_env = None;
    let mut warning = None;
    let (auth, credentials) = if crate::auth::ut4_auth_status(app.clone())?.logged_in {
        match crate::auth::prepare_voice_launch(&app, service_url).await {
            Ok((auth, credentials)) => (Some(auth), credentials),
            Err(_) => {
                warning = Some(
                    "Convergence voice is disabled: enrollment is unavailable. This game launched without voice."
                        .to_string(),
                );
                (
                    Some(crate::auth::ut4_prepare_launch(app.clone()).await?),
                    Err(crate::voice_session::EnrollmentError::RequestFailed),
                )
            }
        }
    } else {
        warning = Some(crate::voice_session::EnrollmentError::SignedOut.warning());
        (None, Err(crate::voice_session::EnrollmentError::SignedOut))
    };
    if let Some(auth) = auth {
        args.push(format!("-AUTH_LOGIN={}", auth.username));
        args.push("-AUTH_TYPE=exchangecode".to_string());
        if ncp_host::plugin_supports_env_auth(&install.root) {
            auth_env = Some(auth.exchange_code);
        } else {
            args.push(format!("-AUTH_PASSWORD={}", auth.exchange_code));
        }
        if !auth.account_id.is_empty() {
            args.push(format!("-epicuserid={}", auth.account_id));
        }
    }
    let mut lease = match credentials {
        Ok(mut data) => {
            let result = create_session_file(&data);
            data.fill(0);
            match result {
                Ok(lease) => Some(lease),
                Err(reason) => {
                    warning = Some(format!("Convergence voice is disabled: {reason}"));
                    None
                }
            }
        }
        Err(reason) if warning.is_none() => {
            warning = Some(reason.warning());
            None
        }
        Err(_) => None,
    };
    let session_path = if let Some(session) = &lease {
        let handoff = crate::voice_session::session_directory()
            .ok_or("local data directory unavailable".to_string())
            .and_then(|dir| sdk_session_path(&dir, session.path()));
        match session_handoff(handoff, session.path(), |file| std::fs::remove_file(file)) {
            Ok(path) => Some(path),
            Err(text) => {
                lease = None;
                warning = Some(text);
                None
            }
        }
    } else {
        None
    };
    let mut command = Command::new(&install.executable);
    command
        .args(&args)
        .current_dir(install.executable.parent().unwrap_or(&install.root));
    configure_voice_environment(
        &mut command,
        session_path.as_deref(),
        Some((relay_host, relay_port)),
    );
    if let Some(path) = path {
        command.env("PATH", path);
    }
    if let Some(code) = auth_env {
        command.env("NCP_AUTH_PASSWORD", code);
    }
    match ncp_host::priority_from_label(&priority) {
        ncp_host::Priority::High => {
            command.creation_flags(0x0000_0080);
        }
        ncp_host::Priority::RealTime => {
            command.creation_flags(0x0000_0100);
        }
        ncp_host::Priority::Normal => {}
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            if let Some(lease) = lease {
                let _ = std::fs::remove_file(lease.path());
            }
            return Err(error.to_string());
        }
    };
    if let Some(mask) = mask {
        if apply_affinity(&child, mask).is_err() {
            add_warning(
                &mut warning,
                "Game launched, but the requested CPU affinity could not be applied.",
            );
        }
    }
    if let Some(lease) = lease {
        if crate::voice_session::start_cleanup_worker(&lease, child.id()).is_err() {
            add_warning(&mut warning, "Game launched; the encrypted voice session file could not be scheduled for cleanup.");
        }
    }
    let deferred_window_action = if warning.is_none() {
        apply_window_action(&app, &window_action);
        None
    } else {
        Some(window_action)
    };
    Ok(VoiceLaunchOutcome {
        warning,
        deferred_window_action,
    })
}

/// Called only after the frontend has displayed a successful launch warning.
#[tauri::command]
pub fn finish_voice_window_action(app: tauri::AppHandle, window_action: String) {
    apply_window_action(&app, &window_action);
}

fn apply_window_action(app: &tauri::AppHandle, action: &str) {
    match action {
        "close" => app.exit(0),
        "minimize" => {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.minimize();
            }
        }
        _ => {}
    }
}

fn safe_file_error(stage: &str, error: &std::io::Error) -> String {
    let os = error
        .raw_os_error()
        .map(|n| format!(", OS error {n}"))
        .unwrap_or_default();
    format!("{stage} failed ({:?}{os}).", error.kind())
}

fn create_session_file(
    data: &[u8; crate::voice_session::BLOB_LENGTH],
) -> Result<crate::voice_session::SessionFile, String> {
    let directory =
        crate::voice_session::session_directory().ok_or("local data directory unavailable")?;
    std::fs::create_dir_all(&directory)
        .map_err(|e| safe_file_error("session directory creation", &e))?;
    crate::voice_session::SessionFile::create(&directory, data)
        .map_err(|e| safe_file_error(e.stage, &e.source))
}

fn sdk_session_path(directory: &Path, canonical_path: &Path) -> Result<std::path::PathBuf, String> {
    use std::path::{Component, Prefix};

    // Windows canonicalize returns a verbatim path, which the shipped SDK rejects.
    let name = canonical_path
        .file_name()
        .ok_or("session filename unavailable")?;
    let candidate = directory.join(name);
    if !candidate.is_absolute()
        || !matches!(candidate.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(_, _)))
    {
        return Err("session directory has no SDK-compatible absolute path".into());
    }
    let resolved = std::fs::canonicalize(&candidate)
        .map_err(|error| safe_file_error("session path verification", &error))?;
    if resolved != canonical_path {
        return Err("session path does not resolve to the created file".into());
    }
    Ok(candidate)
}

/// The path to hand the SDK for a created session file, or the warning to show
/// when no usable path exists. The unusable file is then removed, best effort:
/// a removal that fails is added to the warning and never stops the launch,
/// because by now the game's own sign-in code has been minted and the player
/// asked to play. The file is encrypted for the current Windows user.
fn session_handoff(
    handoff: Result<std::path::PathBuf, String>,
    session_file: &Path,
    remove: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<std::path::PathBuf, String> {
    let reason = match handoff {
        Ok(path) => return Ok(path),
        Err(reason) => reason,
    };
    let mut text = format!("Convergence voice is disabled: {reason}");
    if let Err(error) = remove(session_file) {
        if !text.ends_with('.') {
            text.push('.');
        }
        text.push_str(" The encrypted voice session file could not be removed: ");
        text.push_str(&safe_file_error("session cleanup", &error));
    }
    Err(text)
}

fn configure_voice_environment(
    command: &mut Command,
    session: Option<&Path>,
    relay: Option<(&str, u16)>,
) {
    command
        .env_remove("NCP_CONVERGENCE_MODE")
        .env_remove("NCP_CONVERGENCE_SESSION_FILE")
        .env_remove("VIVOX_RELAY_HOST")
        .env_remove("VIVOX_RELAY_PORT");
    if let (Some(path), Some((host, port))) = (session, relay) {
        command
            .env("NCP_CONVERGENCE_MODE", "session")
            .env("NCP_CONVERGENCE_SESSION_FILE", path)
            .env("VIVOX_RELAY_HOST", host)
            .env("VIVOX_RELAY_PORT", port.to_string());
    } else {
        command.env("NCP_CONVERGENCE_MODE", "disabled");
    }
}
fn add_warning(warning: &mut Option<String>, text: &str) {
    if let Some(existing) = warning {
        existing.push(' ');
        existing.push_str(text);
    } else {
        *warning = Some(text.to_string());
    }
}

#[allow(unsafe_code)]
fn apply_affinity(child: &std::process::Child, mask: u64) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::SetProcessAffinityMask;
    // SAFETY: the live child owns a valid process handle for the duration of this call.
    if unsafe { SetProcessAffinityMask(child.as_raw_handle() as _, mask as usize) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_environment_fixture() {
        let Ok(expected) = std::env::var("NCP_TEST_VOICE_EXPECT") else {
            return;
        };
        assert_eq!(std::env::var("NCP_CONVERGENCE_MODE").unwrap(), expected);
        if expected == "disabled" {
            assert!(std::env::var_os("NCP_CONVERGENCE_SESSION_FILE").is_none());
            assert!(std::env::var_os("VIVOX_RELAY_HOST").is_none());
            assert!(std::env::var_os("VIVOX_RELAY_PORT").is_none());
        } else {
            assert_eq!(
                std::env::var_os("NCP_CONVERGENCE_SESSION_FILE"),
                std::env::var_os("NCP_TEST_VOICE_PATH")
            );
            assert_eq!(
                std::env::var("VIVOX_RELAY_HOST").unwrap(),
                "relay.example.test"
            );
            assert_eq!(std::env::var("VIVOX_RELAY_PORT").unwrap(), "52020");
        }
    }

    #[test]
    fn child_handoff_overrides_stale_environment_for_disabled_and_session() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("target")
            .join("voice-\u{00e9}-fixture.bin");
        for session in [None, Some(path.as_path())] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "voice_launch::tests::game_environment_fixture"])
                .env("NCP_CONVERGENCE_MODE", "session")
                .env("NCP_CONVERGENCE_SESSION_FILE", "stale")
                .env("VIVOX_RELAY_HOST", "stale.example.test")
                .env("VIVOX_RELAY_PORT", "1")
                .env(
                    "NCP_TEST_VOICE_EXPECT",
                    if session.is_some() {
                        "session"
                    } else {
                        "disabled"
                    },
                )
                .env("NCP_TEST_VOICE_PATH", &path);
            configure_voice_environment(&mut child, session, Some(("relay.example.test", 52020)));
            assert!(child.status().unwrap().success());
        }
    }

    #[test]
    fn session_handoff_uses_sdk_compatible_path_to_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("voice-test.bin");
        std::fs::write(&file, b"test").unwrap();
        let canonical = std::fs::canonicalize(&file).unwrap();
        let handoff = sdk_session_path(dir.path(), &canonical).unwrap();
        assert_eq!(handoff, file);
        assert_eq!(std::fs::canonicalize(handoff).unwrap(), canonical);
        assert!(sdk_session_path(Path::new("relative"), &canonical).is_err());
        assert!(sdk_session_path(dir.path().parent().unwrap(), &canonical).is_err());
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("voice-test.bin"), b"other").unwrap();
        assert!(sdk_session_path(other.path(), &canonical).is_err());
    }

    #[test]
    fn a_usable_session_path_is_handed_over_and_the_file_is_kept() {
        let file = Path::new(r"C:\sessions\voice-1-0.bin");
        let handed = session_handoff(Ok(file.to_path_buf()), file, |_| {
            panic!("a usable session file must not be removed")
        });
        assert_eq!(handed, Ok(file.to_path_buf()));
    }

    #[test]
    fn an_unusable_session_path_removes_the_file_and_warns() {
        let file = Path::new(r"C:\sessions\voice-1-0.bin");
        let removed = std::cell::RefCell::new(Vec::new());
        let handed = session_handoff(Err("no usable path".into()), file, |path| {
            removed.borrow_mut().push(path.to_path_buf());
            Ok(())
        });
        assert_eq!(
            handed,
            Err("Convergence voice is disabled: no usable path".to_string())
        );
        assert_eq!(*removed.borrow(), vec![file.to_path_buf()]);
    }

    /// The case that used to fail the whole launch: the file cannot be removed.
    /// It must come back as a warning, which the caller shows after the game
    /// has started, never as an error.
    #[test]
    fn a_session_file_that_cannot_be_removed_is_a_warning_not_a_failed_launch() {
        let file = Path::new(r"C:\sessions\voice-1-0.bin");
        let handed = session_handoff(Err("no usable path".into()), file, |_| {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        let warning = handed.unwrap_err();
        assert!(
            warning.starts_with("Convergence voice is disabled: no usable path."),
            "{warning}"
        );
        assert!(
            warning.contains("The encrypted voice session file could not be removed: session cleanup failed (PermissionDenied"),
            "{warning}"
        );
    }

    #[test]
    fn warning_does_not_hide_enrollment_failure() {
        let mut warning = Some("voice disabled".to_string());
        add_warning(&mut warning, "affinity failed");
        assert_eq!(warning.as_deref(), Some("voice disabled affinity failed"));
    }

    #[test]
    fn file_error_gives_stage_and_kind_without_disclosing_paths_or_secrets() {
        let error =
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "sensitive/path/token");
        let message = safe_file_error("session file protection or creation", &error);
        assert!(message.contains("session file protection or creation"));
        assert!(message.contains("PermissionDenied"));
        assert!(!message.contains("sensitive"));
        let os_message = safe_file_error(
            "session directory creation",
            &std::io::Error::from_raw_os_error(5),
        );
        assert!(os_message.contains("OS error 5"));
    }
}
