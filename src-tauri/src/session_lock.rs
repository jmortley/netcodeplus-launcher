//! Cross-process serialization for the shared UT4 session.
//!
//! Every session and voice-ticket writer must use the same absolute lock path
//! in a trusted, user-specific durable config directory. Keep the lock file in
//! place: deleting, renaming, or replacing it can split participants across
//! different files. The lock is advisory on some platforms, so it only protects
//! against participants that also acquire it. Do not store credentials in it.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(180);
const RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// An exclusive file lock. It may be moved between threads and is released on drop.
#[must_use = "dropping the guard releases the session lock"]
pub struct SessionLockGuard {
    file: File,
}

impl Drop for SessionLockGuard {
    fn drop(&mut self) {
        // Closing the file also releases the lock if explicit unlock fails.
        let _ = self.file.unlock();
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Acquire the exclusive session lock without blocking an async executor thread.
///
/// `path` must be an absolute path in a trusted per-user config directory; all
/// processes must agree on it. A contended lock times out after 180 seconds.
/// Cancellation stops the blocking worker's retries. The guard must remain held
/// for the entire read/refresh/write or account-change transaction, including
/// any associated voice-ticket publication.
pub async fn acquire(path: PathBuf) -> Result<SessionLockGuard, String> {
    acquire_with_timeout(path, ACQUIRE_TIMEOUT).await
}

/// A shorter bound for read-only checks that can safely retry later.
pub(crate) async fn acquire_with_timeout(
    path: PathBuf,
    timeout: Duration,
) -> Result<SessionLockGuard, String> {
    let handle = tokio::runtime::Handle::try_current()
        .map_err(|e| format!("session lock requires a Tokio runtime: {e}"))?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel_on_drop = CancelOnDrop(Arc::clone(&cancelled));
    handle
        .spawn_blocking(move || acquire_blocking(&path, timeout, &cancelled))
        .await
        .map_err(|e| format!("session lock worker failed: {e}"))?
}

fn acquire_blocking(
    path: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<SessionLockGuard, String> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("session lock path must be an absolute file path".into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "session lock path has no parent directory".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("could not create session lock directory: {e}"))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("could not open session lock file: {e}"))?;

    let start = Instant::now();
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err("session lock acquisition cancelled".into());
        }
        match file.try_lock() {
            Ok(()) => return Ok(SessionLockGuard { file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err("timed out acquiring session lock".into());
                }
                std::thread::sleep(RETRY_INTERVAL.min(remaining));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(format!("could not acquire session lock: {e}"));
            }
        }
    }
}
