//! Cooperative serialization for a game install's launch and mutation.
//!
//! The headless voice worker and supported direct Windows launcher path use
//! this lock; installers and elevated, wrapper and external launches do not.
//! Every cooperating process must acquire this lock before checking or changing
//! game files or launching, and retain the guard for the entire protected
//! interval. A launch coordinator must retain it for the game lifetime, not
//! merely until process creation. If that coordinator dies while the game stays
//! alive, the lock is released; callers must handle that case separately. Do not
//! have a parent hold it while waiting for an elevated child to acquire it:
//! design an explicit ownership handoff.
//!
//! On Windows, the key is the opened canonical directory's volume serial and
//! 128-bit file ID, not its path spelling. The lock file lives under the current
//! user's local application data, not in the potentially protected install. It
//! is intentionally persistent: never delete, rename, or replace it. The root
//! directory and lock file handles deny delete sharing while the guard exists.
//! The filesystem must provide stable, unique file IDs for aliases of the same
//! directory; network, virtual, and cloned volumes may not meet that assumption.
//!
//! This is same-user, same-profile coordination only. A UAC helper running as a
//! different account, another user, an external launcher, the game itself, or
//! any other nonparticipant is not excluded. A user who can replace the lock
//! directory can defeat this protocol; it is not an elevation security boundary
//! and does not eliminate filesystem path races. Participants must share the
//! same trusted local-app-data directory and must fail closed on errors.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The exclusive game-folder lock. Dropping it releases the lock.
#[must_use = "retain the guard for the complete protected operation"]
pub struct GameFolderLock {
    #[cfg(windows)]
    _lock_file: std::fs::File,
    #[cfg(windows)]
    _root_handle: std::fs::File,
    canonical_root: PathBuf,
}

impl GameFolderLock {
    /// The resolved root whose directory identity was used for this guard.
    /// Callers should operate on this path rather than re-resolving an alias;
    /// it is not a defense against untrusted concurrent filesystem changes.
    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }
}

/// Acquire a lock for an existing absolute install root, waiting at most
/// `timeout` for contention. A zero timeout attempts acquisition once. This
/// is blocking: async callers should use a blocking worker. Filesystem and OS
/// calls themselves are not bounded by the contention timeout.
///
/// On unsupported platforms or if the directory identity cannot be obtained,
/// this fails rather than falling back to an inconsistent path-based key.
pub fn acquire(root: &Path, timeout: Duration) -> io::Result<GameFolderLock> {
    #[cfg(windows)]
    {
        let base = dirs::data_local_dir().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "local application data is unavailable",
            )
        })?;
        acquire_in(
            root,
            timeout,
            &base.join("NetcodePlus").join("game-folder-locks-v1"),
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (root, timeout);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "game-folder locks are supported only on Windows",
        ))
    }
}

#[cfg(windows)]
fn acquire_in(root: &Path, timeout: Duration, lock_dir: &Path) -> io::Result<GameFolderLock> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Instant;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    if !root.is_absolute() || !lock_dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "install root and lock directory must be absolute",
        ));
    }
    let canonical_root = root.canonicalize()?;
    let root_handle = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&canonical_root)?;
    if !root_handle.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "install root must be a directory",
        ));
    }
    let identity = directory_identity(&root_handle)?;
    std::fs::create_dir_all(lock_dir)?;
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(lock_dir.join(identity))?;
    let start = Instant::now();
    loop {
        match lock_file.try_lock() {
            Ok(()) => {
                return Ok(GameFolderLock {
                    _lock_file: lock_file,
                    _root_handle: root_handle,
                    canonical_root,
                })
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out acquiring game-folder lock",
                    ));
                }
                std::thread::sleep(Duration::from_millis(50).min(remaining));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn directory_identity(root: &std::fs::File) -> io::Result<String> {
    use std::fmt::Write;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandleEx, FILE_ID_INFO,
    };

    let mut info = FILE_ID_INFO::default();
    // SAFETY: root is a live directory handle; info is a correctly sized,
    // writable FILE_ID_INFO for the duration of this call.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            root.as_raw_handle() as _,
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut name = format!("{:016x}-", info.VolumeSerialNumber);
    for byte in info.FileId.Identifier {
        write!(&mut name, "{byte:02x}").expect("writing to String cannot fail");
    }
    name.push_str(".lock");
    Ok(name)
}
