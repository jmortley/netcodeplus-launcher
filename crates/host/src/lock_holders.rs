//! Find out which programs have files open under a folder.
//!
//! Replacing the plugin folder fails with a bare "Access is denied" when any
//! program has a file inside it open — and that error does not say which
//! program. Windows can: the Restart Manager (the service installers use to
//! find "files in use") lists the processes holding a given set of files. This
//! module asks it, so an install failure can name the program to close instead
//! of guessing.
//!
//! It only ever **asks**. No process is shut down or restarted, and the query
//! needs no elevation.
//!
//! Limits, so a caller does not read more into an empty answer than is there:
//! - Only files can be registered, not folders. A program that merely has the
//!   folder open (a console whose working directory is inside it) is invisible.
//! - Security software that *refuses* the write holds no file open, so it is
//!   never listed.
//! - An unelevated query may not see every process of another user.

use std::path::{Path, PathBuf};

/// A program the Restart Manager reports as having one of the files open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHolder {
    /// Process id.
    pub pid: u32,
    /// The name Windows gives the application (its description, or the image
    /// name when it has none). May be empty.
    pub app_name: String,
}

/// Cap on how many files are registered for one query. A plugin folder holds a
/// few dozen files; the cap only bounds a pathological tree.
const MAX_FILES: usize = 512;

/// The programs that have a file open anywhere under `dir`.
///
/// `None` means the question could not be asked (not Windows, or the Restart
/// Manager refused); `Some(vec![])` means it was asked and no program was
/// reported — see the module docs for what that does and does not rule out.
#[must_use]
pub fn programs_holding_files_under(dir: &Path) -> Option<Vec<LockHolder>> {
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    if files.is_empty() {
        // Nothing to register: no file under here can be open.
        return Some(Vec::new());
    }
    query(&files)
}

/// Every file under `dir`, depth-first, up to [`MAX_FILES`]. Unreadable
/// directories are skipped.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_FILES {
            return;
        }
        let path = entry.path();
        // `file_type` does not follow links, so a junction or symlink inside the
        // folder is never walked into.
        match entry.file_type() {
            Ok(t) if t.is_dir() => collect_files(&path, out),
            Ok(t) if t.is_file() => out.push(path),
            _ => {}
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn query(files: &[PathBuf]) -> Option<Vec<LockHolder>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
        RM_PROCESS_INFO,
    };

    const ERROR_SUCCESS: u32 = 0;
    const ERROR_MORE_DATA: u32 = 234;

    // NUL-terminated UTF-16 copies of the paths, and the pointer array the API
    // takes. `wide` owns the buffers `ptrs` points into; both live to the end of
    // this function.
    let wide: Vec<Vec<u16>> = files
        .iter()
        .map(|p| {
            p.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        })
        .collect();
    let ptrs: Vec<*const u16> = wide.iter().map(|w| w.as_ptr()).collect();
    let count = u32::try_from(ptrs.len()).ok()?;

    let mut session: u32 = 0;
    // The API writes a session key of CCH_RM_SESSION_KEY characters plus a NUL.
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: `session` is a valid out-param; `key` is a writable buffer of the
    // documented size (CCH_RM_SESSION_KEY + 1 UTF-16 units).
    if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != ERROR_SUCCESS {
        return None;
    }

    let mut result = None;
    // SAFETY: `session` is the live session from RmStartSession. `ptrs` holds
    // `count` pointers to NUL-terminated UTF-16 strings that outlive the call.
    // No applications or services are registered, so those arrays are null with
    // a zero count, which the API accepts.
    let registered = unsafe {
        RmRegisterResources(
            session,
            count,
            ptrs.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    };
    if registered == ERROR_SUCCESS {
        let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
        // The list can grow between the sizing call and the fetch, so retry a
        // few times with the size the API asks for.
        for _ in 0..4 {
            let mut needed: u32 = 0;
            let mut have = u32::try_from(infos.len()).unwrap_or(0);
            let mut reboot_reasons: u32 = 0;
            let buffer = if infos.is_empty() {
                std::ptr::null_mut()
            } else {
                infos.as_mut_ptr()
            };
            // SAFETY: `session` is live. `needed`, `have` and `reboot_reasons`
            // are valid out-params. `buffer` is either null with `have == 0`
            // (the sizing call) or points to `have` initialised RM_PROCESS_INFO
            // slots that the API may overwrite.
            let rc =
                unsafe { RmGetList(session, &mut needed, &mut have, buffer, &mut reboot_reasons) };
            if rc == ERROR_SUCCESS {
                infos.truncate(have as usize);
                result = Some(
                    infos
                        .iter()
                        .map(|info| LockHolder {
                            pid: info.Process.dwProcessId,
                            app_name: utf16_until_nul(&info.strAppName),
                        })
                        .collect(),
                );
                break;
            }
            if rc != ERROR_MORE_DATA {
                break;
            }
            // SAFETY: RM_PROCESS_INFO is a plain C struct of integers and
            // fixed-size arrays, for which all-zero bytes is a valid value.
            let zero: RM_PROCESS_INFO = unsafe { std::mem::zeroed() };
            infos.clear();
            infos.resize(needed as usize + 4, zero);
        }
    }

    // SAFETY: ending the session we started; the handle is not used afterwards.
    unsafe { RmEndSession(session) };
    result
}

#[cfg(not(windows))]
fn query(_files: &[PathBuf]) -> Option<Vec<LockHolder>> {
    None
}

/// Decode a fixed-size UTF-16 buffer up to its first NUL.
#[cfg(windows)]
fn utf16_until_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_or_missing_folder_reports_no_holders() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert_eq!(programs_holding_files_under(tmp.path()), Some(Vec::new()));
        assert_eq!(
            programs_holding_files_under(&tmp.path().join("missing")),
            Some(Vec::new())
        );
    }

    #[test]
    fn collect_files_walks_subfolders_and_stops_at_the_cap() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sub = tmp.path().join("Binaries").join("Win64");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(tmp.path().join("NetcodePlus.uplugin"), b"{}").unwrap();
        std::fs::write(sub.join("a.dll"), b"x").unwrap();
        let mut found = Vec::new();
        collect_files(tmp.path(), &mut found);
        found.sort();
        assert_eq!(
            found,
            vec![sub.join("a.dll"), tmp.path().join("NetcodePlus.uplugin")]
        );

        let many = tmp.path().join("many");
        std::fs::create_dir_all(&many).unwrap();
        for i in 0..(MAX_FILES + 20) {
            std::fs::write(many.join(format!("{i}.bin")), b"").unwrap();
        }
        let mut capped = Vec::new();
        collect_files(&many, &mut capped);
        assert_eq!(capped.len(), MAX_FILES);
    }

    /// The real thing: another process holds a file under the folder open, and
    /// the query names that process. The holder is a child that keeps the file
    /// as its standard input, which is the simplest way to make a second process
    /// hold a handle for as long as the test needs. `waitfor` is a single
    /// process that just waits, so killing it releases the file at once.
    #[cfg(windows)]
    #[test]
    fn a_program_holding_a_file_open_is_named() {
        use std::process::{Command, Stdio};

        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Binaries");
        std::fs::create_dir_all(&dir).unwrap();
        let held = dir.join("held.dll");
        std::fs::write(&held, b"x").unwrap();
        std::fs::write(tmp.path().join("free.txt"), b"y").unwrap();

        // Nothing holds anything yet.
        assert_eq!(programs_holding_files_under(tmp.path()), Some(Vec::new()));

        let handle = std::fs::File::open(&held).unwrap();
        let signal = format!("NcpLockTest{}", std::process::id());
        let mut child = Command::new("waitfor")
            .args(["/t", "60", &signal])
            .stdin(Stdio::from(handle))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let holders = programs_holding_files_under(tmp.path());
        let _ = child.kill();
        let _ = child.wait();

        let holders = holders.expect("the Restart Manager answered");
        assert!(
            holders.iter().any(|h| h.pid == child.id()),
            "expected pid {} among {holders:?}",
            child.id()
        );
    }
}
