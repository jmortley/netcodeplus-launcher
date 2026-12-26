//! Windows UAC elevation for the one operation that needs it: installing the
//! plugin into a protected location like `C:\Program Files\...`.
//!
//! The launcher runs at user level by design (no admin). Most installs are
//! user-writable and need none of this. But an Epic-default UT4 install lives
//! under Program Files, where writing requires elevation. Rather than run the
//! whole launcher (and therefore the game) as admin, we elevate **only** the
//! install step: spawn our own exe with an `--elevated-install` subcommand via
//! `ShellExecuteExW`'s `runas` verb, which raises a single UAC prompt, wait for
//! it, and read its exit code. The elevated child does the extract-and-swap and
//! nothing else — no network, no game launch.
//!
//! [`dir_writable`] is the probe the parent uses to decide whether elevation is
//! even needed (skip the prompt entirely for user-writable installs).

use std::path::Path;

/// Whether `dir` is writable by the current (unelevated) process — probed by
/// creating and immediately deleting a uniquely-named temp file inside it.
///
/// Used to decide if a plugin install needs elevation: a user-writable install
/// dir installs silently; a Program Files one comes back `false` and the caller
/// routes through [`run_elevated`]. A non-existent dir counts as not writable
/// here (the caller creates dirs separately).
#[must_use]
pub fn dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".ncp-write-probe.{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Errors from [`run_elevated`].
#[derive(Debug, thiserror::Error)]
pub enum ElevateError {
    /// The user dismissed the UAC prompt (chose "No"). Distinct so the UI can
    /// say "you declined the admin prompt" rather than a scary error.
    #[error("the administrator prompt was declined")]
    Cancelled,
    /// `ShellExecuteExW` failed to launch the elevated process (Win32 error).
    #[error("could not start the elevated helper (os error {0})")]
    Launch(u32),
    /// The elevated process started but we could not obtain its handle or exit
    /// code.
    #[error("lost track of the elevated helper process")]
    LostProcess,
    /// Only on non-Windows builds, where elevation is not implemented.
    #[error("elevation is only supported on Windows")]
    Unsupported,
}

/// Encode `s` as a NUL-terminated UTF-16 buffer for the `*W` Win32 APIs.
#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Quote a single argument per the `CommandLineToArgvW` rules, so the elevated
/// child's `std::env::args()` reconstructs it exactly. Critical because the
/// install roots contain spaces (e.g. `C:\Program Files\UnrealTournament`).
///
/// Rule: wrap in double quotes; a run of N backslashes immediately before a `"`
/// (or the closing quote) must be doubled to 2N, and a literal `"` becomes
/// `\"`. (See MSVC's argv parsing.)
#[cfg(windows)]
fn quote_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                // Double the preceding backslashes, then escape the quote.
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    // Trailing backslashes precede the closing quote → double them.
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Join args into a single `ShellExecuteExW` parameter string with correct
/// quoting. (`ShellExecuteExW` takes one parameter string, not an argv.)
#[cfg(windows)]
fn join_params(args: &[String]) -> String {
    args.iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Join args the way a plain spawn does: an argument is quoted only when it
/// has to be (it is empty, or holds a space, tab or quote). A game that reads
/// its raw command line then sees the same text either way it was started.
#[cfg(windows)]
fn join_params_as_spawned(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.is_empty() || a.contains([' ', '\t', '"']) {
                quote_arg(a)
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Relaunch `exe` elevated (UAC) with `args`, wait for it, and return its exit
/// code.
///
/// Raises one UAC prompt. The spawned process runs as administrator, so the
/// caller must pass a subcommand that does **only** the privileged work and
/// exits — never the normal GUI/game path.
///
/// # Errors
/// [`ElevateError::Cancelled`] if the user declines the prompt;
/// [`ElevateError::Launch`] / [`ElevateError::LostProcess`] on Win32 failures.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn run_elevated(exe: &Path, args: &[String]) -> Result<u32, ElevateError> {
    use std::os::raw::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};

    // Win32 constants (stable values; defined inline to avoid extra feature
    // surface). SEE_MASK_NOCLOSEPROCESS keeps hProcess valid so we can wait on
    // it; SW_HIDE because the elevated helper is headless. ERROR_CANCELLED is
    // what GetLastError returns when the user clicks "No" on the UAC prompt.
    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
    const SW_HIDE: i32 = 0;
    const ERROR_CANCELLED: u32 = 1223;

    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let params = wide(&join_params(args));

    // Zero-initialise the struct, then set the fields we use. All pointer
    // fields point into `verb`/`file`/`params`, which live until end of fn.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_HIDE;

    // SAFETY: `info` is fully zero-initialised then populated; cbSize is the
    // real struct size; lpVerb/lpFile/lpParameters point to NUL-terminated
    // UTF-16 buffers (`verb`/`file`/`params`) that outlive this call. We pass a
    // valid `&mut info`. ShellExecuteExW reads the struct and, with
    // SEE_MASK_NOCLOSEPROCESS, writes a process handle into `info.hProcess`.
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        // SAFETY: GetLastError takes no args and only reads thread-local state.
        let err = unsafe { GetLastError() };
        return Err(if err == ERROR_CANCELLED {
            ElevateError::Cancelled
        } else {
            ElevateError::Launch(err)
        });
    }

    let handle = info.hProcess;
    if handle.is_null() {
        return Err(ElevateError::LostProcess);
    }

    // SAFETY: `handle` is a live process handle (SEE_MASK_NOCLOSEPROCESS asked
    // ShellExecuteExW to leave it open). WaitForSingleObject only reads it.
    let waited = unsafe { WaitForSingleObject(handle, INFINITE) };
    let mut code: u32 = 0;
    let got = if waited == WAIT_OBJECT_0 {
        // SAFETY: `handle` still live; `&mut code` is a valid u32 out-param that
        // GetExitCodeProcess writes the child's exit code into.
        unsafe { GetExitCodeProcess(handle, &mut code) }
    } else {
        0
    };
    // SAFETY: closing the handle we own; not used afterwards.
    unsafe { CloseHandle(handle as *mut c_void) };

    if got == 0 {
        return Err(ElevateError::LostProcess);
    }
    Ok(code)
}

/// Launch `exe` through the shell with working directory `work_dir`,
/// fire-and-forget. Used to start the downloaded UT4 game installer: unlike a
/// plain `CreateProcess` spawn, `ShellExecuteExW` honours the target's embedded
/// manifest, so a `requireAdministrator` program (which the installer is) raises
/// the normal UAC prompt and runs elevated **on its own** — the launcher itself
/// never elevates. A plain spawn would instead fail with
/// `ERROR_ELEVATION_REQUIRED` (740). Returns once the program has been started
/// (or the prompt declined); it does NOT wait for it to exit.
///
/// # Errors
/// [`ElevateError::Cancelled`] if the user declines the UAC prompt;
/// [`ElevateError::Launch`] on a Win32 failure.
#[cfg(windows)]
pub fn shell_launch(exe: &Path, work_dir: &Path) -> Result<(), ElevateError> {
    shell_launch_args(exe, &[], work_dir)
}

/// [`shell_launch`] with arguments for the program. Used to start a game its
/// owner has set to "Run as administrator": a plain spawn of one fails with
/// `ERROR_ELEVATION_REQUIRED` (740), while the shell applies the owner's own
/// setting and shows Windows' prompt. The launcher asks for no elevation
/// itself (the default verb, never `runas`): a program without that setting
/// starts as usual.
///
/// # Errors
/// As [`shell_launch`].
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn shell_launch_args(exe: &Path, args: &[String], work_dir: &Path) -> Result<(), ElevateError> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};

    // SW_SHOWNORMAL so the installer's window appears. A NULL lpVerb (the
    // default verb) makes ShellExecuteExW honour the exe's manifest, so a
    // requireAdministrator installer self-elevates via UAC. ERROR_CANCELLED is
    // what GetLastError returns when the user clicks "No" on that prompt.
    const SW_SHOWNORMAL: i32 = 1;
    const ERROR_CANCELLED: u32 = 1223;

    let file = wide(&exe.to_string_lossy());
    let dir = wide(&work_dir.to_string_lossy());
    let params = wide(&join_params_as_spawned(args));

    // Zero-initialise the struct, then set only the fields we use. lpVerb
    // stays NULL (default verb), and lpParameters too when there are no
    // arguments; we don't ask for SEE_MASK_NOCLOSEPROCESS because we don't
    // wait on or inspect the child.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.lpFile = file.as_ptr();
    info.lpDirectory = dir.as_ptr();
    if !args.is_empty() {
        info.lpParameters = params.as_ptr();
    }
    info.nShow = SW_SHOWNORMAL;

    // SAFETY: `info` is fully zero-initialised then populated; cbSize is the
    // real struct size; lpFile/lpDirectory/lpParameters point to NUL-terminated
    // UTF-16 buffers (`file`/`dir`/`params`) that outlive this call; lpVerb is
    // NULL, as lpParameters may be, which ShellExecuteExW accepts. We pass a
    // valid `&mut info`. Without SEE_MASK_NOCLOSEPROCESS it writes no process
    // handle back.
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        // SAFETY: GetLastError takes no args and only reads thread-local state.
        let err = unsafe { GetLastError() };
        return Err(if err == ERROR_CANCELLED {
            ElevateError::Cancelled
        } else {
            ElevateError::Launch(err)
        });
    }
    Ok(())
}

/// Non-Windows stub: elevation is Windows-only (Linux/Proton support is post-v1
/// and uses a native install path anyway).
///
/// # Errors
/// Always [`ElevateError::Unsupported`].
#[cfg(not(windows))]
pub fn run_elevated(_exe: &Path, _args: &[String]) -> Result<u32, ElevateError> {
    Err(ElevateError::Unsupported)
}

/// Non-Windows stub: shell-launch is Windows-only.
///
/// # Errors
/// Always [`ElevateError::Unsupported`].
#[cfg(not(windows))]
pub fn shell_launch(_exe: &Path, _work_dir: &Path) -> Result<(), ElevateError> {
    Err(ElevateError::Unsupported)
}

/// Non-Windows stub: shell-launch is Windows-only.
///
/// # Errors
/// Always [`ElevateError::Unsupported`].
#[cfg(not(windows))]
pub fn shell_launch_args(
    _exe: &Path,
    _args: &[String],
    _work_dir: &Path,
) -> Result<(), ElevateError> {
    Err(ElevateError::Unsupported)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn shell_params_are_quoted_only_when_needed() {
        let args = |list: &[&str]| list.iter().map(|a| (*a).to_string()).collect::<Vec<_>>();
        // A server address reaches the game exactly as a plain spawn passes it.
        assert_eq!(
            join_params_as_spawned(&args(&["66.135.17.5:7777?SpectatorOnly=1"])),
            "66.135.17.5:7777?SpectatorOnly=1"
        );
        assert_eq!(
            join_params_as_spawned(&args(&["-a", "two words", ""])),
            "-a \"two words\" \"\""
        );
        assert_eq!(join_params_as_spawned(&[]), "");
    }

    /// Starts a real program through the shell, so it is not part of the
    /// normal run: `cargo test -p ncp-host shell_launch_args -- --ignored`.
    #[test]
    #[ignore = "starts a real program through the shell"]
    fn shell_launch_args_passes_its_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = std::path::PathBuf::from(std::env::var("ComSpec").unwrap());
        let args = vec!["/c".to_string(), "echo started>marker.txt".to_string()];
        shell_launch_args(&cmd, &args, dir.path()).unwrap();
        let marker = dir.path().join("marker.txt");
        for _ in 0..50 {
            if marker.is_file() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "started");
    }

    #[test]
    fn quote_plain_arg() {
        assert_eq!(quote_arg("hello"), "\"hello\"");
    }

    #[test]
    fn quote_path_with_spaces() {
        assert_eq!(
            quote_arg(r"C:\Program Files\UnrealTournament"),
            "\"C:\\Program Files\\UnrealTournament\""
        );
    }

    #[test]
    fn quote_trailing_backslash_is_doubled() {
        // A trailing backslash before the closing quote must be doubled so the
        // child doesn't read it as escaping the quote.
        assert_eq!(quote_arg(r"C:\dir\"), "\"C:\\dir\\\\\"");
    }

    #[test]
    fn quote_embedded_quote_is_escaped() {
        assert_eq!(quote_arg(r#"a"b"#), "\"a\\\"b\"");
    }

    #[test]
    fn join_params_quotes_each() {
        let args = vec!["--root".to_string(), r"C:\Program Files\X".to_string()];
        assert_eq!(join_params(&args), "\"--root\" \"C:\\Program Files\\X\"");
    }
}

#[cfg(test)]
mod writable_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn writable_dir_probes_true() {
        let tmp = TempDir::new().unwrap();
        assert!(dir_writable(tmp.path()));
    }

    #[test]
    fn missing_dir_probes_false() {
        let tmp = TempDir::new().unwrap();
        assert!(!dir_writable(&tmp.path().join("does-not-exist")));
    }
}
