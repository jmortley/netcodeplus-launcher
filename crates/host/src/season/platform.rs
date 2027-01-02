//! What kind of PC this is, and the places its system gives a program.

use std::path::{Path, PathBuf};

use ncp_manifest::season::Target;

/// The folder the game keeps its settings in, below the user's own data: one
/// folder for each profile version. The packages' own start scripts use it too.
const PROFILES: &str = "UT4-Season6";

/// The system whose package can run here. `None` where none can: another
/// processor, another system, or Wine, where the Windows game would run in a
/// way nobody has tried.
#[must_use]
pub fn host() -> Option<Target> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        (is_x64() && !is_wine()).then_some(Target::Windows)
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(Target::Linux)
    } else {
        None
    }
}

/// Whether the processor is a 64-bit Intel or AMD one, and not one that only
/// acts like it for this program.
#[cfg(windows)]
#[allow(unsafe_code)]
fn is_x64() -> bool {
    use windows_sys::Win32::System::SystemInformation::IMAGE_FILE_MACHINE_AMD64;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};
    let (mut process, mut native) = (0, 0);
    // SAFETY: the handle is the constant for this process and needs no closing;
    // both numbers are valid places for the call to write its answer.
    let asked = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) };
    // No answer means a Windows from before there were other processors.
    asked == 0 || native == IMAGE_FILE_MACHINE_AMD64
}

#[cfg(not(windows))]
fn is_x64() -> bool {
    false
}

/// Wine keeps its own settings in the registry it shows to programs.
#[cfg(windows)]
fn is_wine() -> bool {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .any(|root| {
            winreg::RegKey::predef(root)
                .open_subkey(r"Software\Wine")
                .is_ok()
        })
}

#[cfg(not(windows))]
fn is_wine() -> bool {
    false
}

/// Where a program for one user goes by default: a folder that is there, and
/// the name of the one in it, which may not be.
#[must_use]
pub fn usual_folder() -> Option<(PathBuf, &'static str)> {
    if cfg!(windows) {
        Some((dirs::data_local_dir()?, "Programs"))
    } else {
        Some((dirs::home_dir()?, "Games"))
    }
}

/// The folder all of the season game's profiles are in, on this system.
/// `%LOCALAPPDATA%\UT4-Season6`, or `$XDG_DATA_HOME/UT4-Season6` with
/// `~/.local/share` where that isn't set.
#[must_use]
pub fn profiles() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join(PROFILES))
}

/// Something that is the same for two folders exactly when they are on the same
/// drive. For a folder that isn't there yet, that of the one it will be in.
#[must_use]
pub fn drive(folder: &Path) -> Option<u64> {
    let mut there = folder;
    while !there.exists() {
        there = there.parent()?;
    }
    drive_of(there)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn drive_of(folder: &Path) -> Option<u64> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let folder = std::fs::OpenOptions::new()
        // Asks for nothing but what the folder is.
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .ok()?;
    // SAFETY: all-zero bytes are a valid value of this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for as long as `folder` lives, and `info` is a
    // valid place for the call to write its answer.
    let asked = unsafe { GetFileInformationByHandle(folder.as_raw_handle(), &mut info) };
    (asked != 0).then_some(info.dwVolumeSerialNumber.into())
}

#[cfg(unix)]
fn drive_of(folder: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    Some(std::fs::metadata(folder).ok()?.dev())
}

/// Whether the drive `folder` is on was mounted so that no program on it can be
/// started. Only Linux has that.
#[must_use]
pub fn forbids_programs(folder: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut there = folder;
        while !there.exists() {
            let Some(parent) = there.parent() else {
                return false;
            };
            there = parent;
        }
        rustix::fs::statvfs(there)
            .is_ok_and(|drive| drive.f_flag.contains(rustix::fs::StatVfsMountFlags::NOEXEC))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = folder;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_pc_gets_the_package_of_its_own_system() {
        // The PCs that run these tests are all 64-bit Intel or AMD.
        if cfg!(all(windows, target_arch = "x86_64")) {
            assert_eq!(host(), Some(Target::Windows));
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(host(), Some(Target::Linux));
        }
    }

    #[test]
    fn two_folders_on_one_drive_are_on_one_drive() {
        let dir = tempfile::tempdir().expect("a folder");
        let one = drive(dir.path()).expect("a real drive");
        assert_eq!(drive(&dir.path().join("not/there/yet")), Some(one));
        assert!(!forbids_programs(dir.path()));
    }

    #[test]
    fn games_and_settings_are_in_different_places() {
        let (base, name) = usual_folder().expect("a user has one");
        let profiles = profiles().expect("a user has one");
        assert!(!base.join(name).starts_with(&profiles));
        assert!(!profiles.starts_with(base.join(name)));
    }
}
