//! Free-disk-space probe — used to warn before the large game-installer
//! download (~10 GB) instead of failing partway through.

use std::path::Path;

/// Bytes available to the caller on the volume containing `dir` (walking up to
/// its nearest existing ancestor, since a not-yet-created download folder still
/// sits on a real volume). `None` when it can't be determined — the caller
/// should then proceed rather than block on an unknown.
#[cfg(windows)]
#[allow(unsafe_code)]
#[must_use]
pub fn available_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut probe = dir;
    while !probe.exists() {
        probe = probe.parent()?;
    }

    let wide: Vec<u16> = probe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_to_caller: u64 = 0;
    // SAFETY: `wide` is a NUL-terminated UTF-16 path; `&mut free_to_caller` is a
    // valid u64 out-param. The other two out-params are optional (NULL is allowed
    // by the API) and unused. GetDiskFreeSpaceExW only reads the path and writes
    // the free-bytes value.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_to_caller,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        None
    } else {
        Some(free_to_caller)
    }
}

/// As on Windows: what this user may still write, which on most Linux file
/// systems is a little less than what is free.
#[cfg(target_os = "linux")]
#[must_use]
pub fn available_space(dir: &Path) -> Option<u64> {
    let mut probe = dir;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    // The parent of a plain relative name is the empty path, for the folder
    // this program runs in.
    if probe.as_os_str().is_empty() {
        probe = Path::new(".");
    }
    let drive = rustix::fs::statvfs(probe).ok()?;
    drive.f_bavail.checked_mul(drive.f_frsize)
}

/// Not asked on other systems, which no launcher is made for.
#[cfg(not(any(windows, target_os = "linux")))]
#[must_use]
pub fn available_space(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn the_space_of_a_folder_that_is_not_there_yet_is_that_of_its_drive() {
        let dir = tempfile::tempdir().expect("a folder");
        let free = available_space(dir.path()).expect("a real drive");
        assert!(free > 0);
        let later = available_space(&dir.path().join("not/there/yet")).expect("the same drive");
        // Other programs write meanwhile, but not half a drive.
        assert!(later > free / 2 && free > later / 2, "{free} {later}");
    }
}
