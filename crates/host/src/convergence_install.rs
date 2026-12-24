//! Opt-in Convergence DLL placement. No networking, elevation, or executable
//! assets: the caller supplies an entry from a verified signed manifest and a
//! downloaded ZIP. The caller must pass a reliable system-wide game-process
//! check and must serialize these operations with game launch and other writers.
//! Never use this helper across an elevation boundary with caller-supplied entry
//! data; an elevated worker would have to re-verify the manifest itself.
//!
//! A per-install backup is deliberately retained until a verified restore. An
//! interrupted transaction, unknown modification, or damaged backup is never
//! automatically repaired or deleted. The evidence-backed API persists the
//! signed historical offer for restore; legacy callers must retain the exact
//! signed entry themselves. Local evidence and records authenticate a signed
//! offer, but do not prove an installation occurred or prevent substitution of
//! both files by a writer with access to another valid signed offer. A failed
//! cleanup may leave `.ncp-convergence-evidence-recovery` in the game root;
//! preserve it and the backup for manual inspection.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ncp_manifest::{
    ConvergenceEntry, ConvergenceInstallationEvidence, TrustRoot, MAX_CONVERGENCE_EVIDENCE_BYTES,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

const BACKUP: &str = ".ncp-convergence-backup";
const RECORD: &str = "record.json";
const EVIDENCE: &str = "evidence.json";
const EVIDENCE_RECOVERY: &str = ".ncp-convergence-evidence-recovery";
const ORIGINAL_VIVOX: &str = "original-vivox.dll";
const ORIGINAL_VERSION: &str = "original-version.dll";
const CURRENT_VIVOX: &str = "installed-vivox.dll";
const CURRENT_VERSION: &str = "installed-version.dll";
const MAX_ARCHIVE: u64 = 128 * 1024 * 1024;
const MAX_DLL: u64 = 64 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ConvergenceError {
    #[error("Convergence requires explicit opt-in")]
    ConsentRequired,
    #[error("close Unreal Tournament before changing Convergence")]
    GameRunning,
    #[error("could not determine whether Unreal Tournament is running: {0}")]
    ProcessCheck(String),
    #[error("Convergence conflict: {0}")]
    Conflict(String),
    #[error("invalid Convergence package: {0}")]
    Package(String),
    #[error("Convergence I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("Convergence operation failed: {cause}; rollback failed: {rollback}. Preserve the backup for manual recovery")]
    Rollback { cause: String, rollback: String },
    #[error("Convergence restore file changes completed, but backup cleanup failed: {cause}. Do not retry; preserve remaining recovery material for manual inspection")]
    RestoreCleanup { cause: String },
}

type Result<T> = std::result::Result<T, ConvergenceError>;

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u32,
    archive: String,
    installed_vivox: String,
    installed_version: String,
    original_vivox: String,
    original_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evidence_sha256: Option<String>,
}

fn original_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".original");
    PathBuf::from(name)
}

/// Marker substring of the error returned when an adjacent `.original` backup
/// does not match the DLL this install would back up. Callers (the Tauri
/// command layer) match on this substring to ask the user whether to
/// quarantine the mismatched file and continue, or cancel and inspect it
/// manually, rather than silently choosing either outcome.
pub const ADJACENT_BACKUP_MISMATCH_MARKER: &str = "adjacent original backup does not match";

/// Preserve a mismatched adjacent `.original` backup under a hash-labelled
/// quarantine name, never overwriting an existing quarantine file with
/// different content, then clear the way for a fresh one. Only called once the
/// user has explicitly chosen to proceed past [`ADJACENT_BACKUP_MISMATCH_MARKER`].
fn quarantine_mismatched_original(source: &Path, expected: Option<&str>) -> Result<()> {
    let adjacent = original_path(source);
    if !exists(&adjacent)? {
        return Ok(());
    }
    let hash = file_hash(&adjacent)?;
    if expected.is_some_and(|value| value == hash) {
        return Ok(());
    }
    let mut quarantine = adjacent.as_os_str().to_os_string();
    quarantine.push(format!(".previous-{hash}"));
    let quarantine = PathBuf::from(quarantine);
    if exists(&quarantine)? {
        if file_hash(&quarantine)? == hash {
            fs::remove_file(&adjacent)?;
            return Ok(());
        }
        return Err(ConvergenceError::Conflict(format!(
            "cannot preserve mismatched adjacent original backup without overwriting an existing quarantine file: {}",
            quarantine.display()
        )));
    }
    fs::rename(&adjacent, &quarantine)?;
    Ok(())
}

/// Checks the adjacent `.original` backup for `source` against the DLL hash
/// this install would record as the original (`None` meaning version.dll is
/// not currently present). A backup matching `expected`, or whose hash is
/// itself in the signed approved-original allowlist (`is_approved`), is
/// known-good and is left alone without ever prompting -- it is reused later by
/// [`create_original_copy`]. Only a backup matching neither is reported via
/// [`ADJACENT_BACKUP_MISMATCH_MARKER`] unless `resolve_mismatch` is `true`, in
/// which case it is quarantined so a fresh backup of the current original can
/// be made.
fn resolve_adjacent_backup(
    source: &Path,
    expected: Option<&str>,
    is_approved: impl Fn(&str) -> bool,
    resolve_mismatch: bool,
) -> Result<()> {
    let adjacent = original_path(source);
    if !exists(&adjacent)? {
        return Ok(());
    }
    let hash = file_hash(&adjacent)?;
    if expected == Some(hash.as_str()) || is_approved(&hash) {
        return Ok(());
    }
    if !resolve_mismatch {
        return Err(ConvergenceError::Conflict(format!(
            "{ADJACENT_BACKUP_MISMATCH_MARKER}: {}",
            adjacent.display()
        )));
    }
    quarantine_mismatched_original(source, expected)
}

fn create_original_copy(
    source: &Path,
    expected: &str,
    is_approved: impl Fn(&str) -> bool,
) -> Result<bool> {
    let adjacent = original_path(source);
    if exists(&adjacent)? {
        let hash = file_hash(&adjacent)?;
        if hash != expected && !is_approved(&hash) {
            return Err(ConvergenceError::Conflict(format!(
                "{ADJACENT_BACKUP_MISMATCH_MARKER}: {}",
                adjacent.display()
            )));
        }
        return Ok(false);
    }
    let bytes = read_regular_bounded(source, MAX_DLL as usize)?;
    if digest(&bytes) != expected {
        return Err(ConvergenceError::Conflict(format!(
            "original DLL changed: {}",
            source.display()
        )));
    }
    let staged = stage(source.parent().unwrap(), &bytes)?;
    link_absent(staged.path(), &adjacent)?;
    Ok(true)
}

struct Paths {
    vivox: PathBuf,
    version: PathBuf,
    backup: PathBuf,
    // Held for the entire lifetime of this `Paths` value (i.e. for the whole
    // install/restore transaction) with delete-sharing denied, so an ancestor
    // directory cannot be deleted, renamed, or replaced with a reparse point
    // between the check below and the file operations that follow. This does
    // not cover the backup directory before it exists, nor the leaf DLL files
    // themselves, which are still re-verified by hash immediately before use.
    #[cfg(windows)]
    _ancestors: Vec<File>,
}

#[cfg(windows)]
fn pin_dir(path: &Path, ancestors: &mut Vec<File>) -> Result<()> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Deny delete-sharing only: a concurrent rename/delete of this directory
    // fails while the handle is held, but file creation/rename/deletion by
    // this same process inside the directory (which Windows resolves against
    // separate per-file handles) is unaffected.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
        return Err(ConvergenceError::Conflict(format!(
            "not a real directory: {}",
            path.display()
        )));
    }
    ancestors.push(file);
    Ok(())
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn file_hash(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() || is_reparse(&meta) {
        return Err(ConvergenceError::Conflict(format!(
            "not a regular file: {}",
            path.display()
        )));
    }
    Ok(crate::plugin_install::file_sha256_hex(path)?)
}

#[cfg(windows)]
fn is_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn real_dir(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || is_reparse(&m) {
        return Err(ConvergenceError::Conflict(format!(
            "not a real directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn paths(root: &Path) -> Result<Paths> {
    // Resolve the selected root once; never follow links in the fixed suffixes.
    let root = fs::canonicalize(root)?;
    #[cfg(windows)]
    let mut ancestors = Vec::new();
    #[cfg(windows)]
    pin_dir(&root, &mut ancestors)?;
    #[cfg(not(windows))]
    real_dir(&root)?;
    let mut engine = root.clone();
    for component in ["Engine", "Binaries", "Win64"] {
        engine.push(component);
        #[cfg(windows)]
        pin_dir(&engine, &mut ancestors)?;
        #[cfg(not(windows))]
        real_dir(&engine)?;
    }
    let mut vivox = root.clone();
    for component in [
        "UnrealTournament",
        "Plugins",
        "NotForLicensees",
        "Vivox",
        "Binaries",
        "Win64",
    ] {
        vivox.push(component);
        #[cfg(windows)]
        pin_dir(&vivox, &mut ancestors)?;
        #[cfg(not(windows))]
        real_dir(&vivox)?;
    }
    if !engine.join("UE4-Win64-Shipping.exe").is_file() {
        return Err(ConvergenceError::Conflict(
            "game executable is missing".into(),
        ));
    }
    Ok(Paths {
        vivox: vivox.join("vivoxsdk_x64.dll"),
        version: engine.join("version.dll"),
        backup: root.join(BACKUP),
        #[cfg(windows)]
        _ancestors: ancestors,
    })
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn read_regular_bounded(path: &Path, max: usize) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() || is_reparse(&meta) || meta.len() > max as u64 {
        return Err(ConvergenceError::Conflict(format!(
            "invalid bounded file: {}",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(ConvergenceError::Conflict(format!(
            "file exceeds limit: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(windows)]
    let directory = {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS permits opening a directory on Windows.
        OpenOptions::new()
            .write(true)
            .custom_flags(0x02000000)
            .open(path)?
    };
    #[cfg(not(windows))]
    let directory = File::open(path)?;
    directory.sync_all()?;
    Ok(())
}

fn game_closed(check: &impl Fn() -> std::result::Result<bool, String>) -> Result<()> {
    if check().map_err(ConvergenceError::ProcessCheck)? {
        Err(ConvergenceError::GameRunning)
    } else {
        Ok(())
    }
}

/// Check all Windows sessions for a UT4 shipping client. An enumeration error
/// is returned rather than interpreted as a stopped game. Callers must still
/// serialize installation with launcher-controlled starts and other writers;
/// a process snapshot cannot prevent an external game launch after the check.
#[cfg(windows)]
pub fn shipping_client_running() -> std::result::Result<bool, String> {
    process_named_running(&[
        "UE4-Win64-Shipping.exe",
        "UnrealTournament-Win64-Shipping.exe",
        "UnrealTournament.exe",
        "UE4.exe",
    ])
}

/// Convergence DLL installation is currently supported on Windows only.
#[cfg(not(windows))]
pub fn shipping_client_running() -> std::result::Result<bool, String> {
    Err("Convergence process checks are only supported on Windows".into())
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn process_named_running(targets: &[&str]) -> std::result::Result<bool, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    struct Snapshot(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for Snapshot {
        fn drop(&mut self) {
            // SAFETY: this owns the valid handle returned by CreateToolhelp32Snapshot.
            unsafe { CloseHandle(self.0) };
        }
    }

    // SAFETY: process snapshots require no caller-owned pointers.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(format!(
            "process snapshot failed: {}",
            io::Error::last_os_error()
        ));
    }
    let snapshot = Snapshot(handle);
    // SAFETY: PROCESSENTRY32W is a plain Windows structure, initialized to zero
    // and given its required size before Windows writes into it.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: the snapshot handle and entry pointer are valid for this call.
    if unsafe { Process32FirstW(snapshot.0, &mut entry) } == 0 {
        return Err(format!(
            "process enumeration failed: {}",
            io::Error::last_os_error()
        ));
    }
    loop {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if targets
            .iter()
            .any(|target| name.eq_ignore_ascii_case(target))
        {
            return Ok(true);
        }
        // SAFETY: the snapshot and initialized entry remain valid.
        if unsafe { Process32NextW(snapshot.0, &mut entry) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(false)
            } else {
                Err(format!("process enumeration failed: {error}"))
            };
        }
    }
}

fn package(zip_path: &Path, entry: &ConvergenceEntry) -> Result<(Vec<u8>, Vec<u8>)> {
    if entry.size_bytes == 0 || entry.size_bytes > MAX_ARCHIVE {
        return Err(ConvergenceError::Package(
            "archive size outside permitted bounds".into(),
        ));
    }
    let file = File::open(zip_path)?;
    let mut bytes = Vec::new();
    file.take(MAX_ARCHIVE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != entry.size_bytes || digest(&bytes) != entry.sha256.to_string() {
        return Err(ConvergenceError::Package(
            "archive size or signed digest mismatch".into(),
        ));
    }
    let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes))
        .map_err(|e| ConvergenceError::Package(e.to_string()))?;
    let mut version = None;
    let mut vivox = None;
    for i in 0..zip.len() {
        let f = zip
            .by_index(i)
            .map_err(|e| ConvergenceError::Package(e.to_string()))?;
        let name = f
            .name()
            .map_err(|e| ConvergenceError::Package(e.to_string()))?;
        let target = if name.eq_ignore_ascii_case("version.dll") {
            &mut version
        } else if name.eq_ignore_ascii_case("vivoxsdk_x64.dll") {
            &mut vivox
        } else {
            return Err(ConvergenceError::Package(format!(
                "unexpected archive entry: {name}"
            )));
        };
        if target.is_some() || f.is_dir() || f.size() == 0 || f.size() > MAX_DLL {
            return Err(ConvergenceError::Package(format!(
                "duplicate or invalid DLL entry: {name}"
            )));
        }
        let mut contents = Vec::new();
        f.take(MAX_DLL + 1).read_to_end(&mut contents)?;
        if contents.len() as u64 > MAX_DLL {
            return Err(ConvergenceError::Package("DLL too large".into()));
        }
        *target = Some(contents);
    }
    let version = version.ok_or_else(|| ConvergenceError::Package("version.dll missing".into()))?;
    let vivox =
        vivox.ok_or_else(|| ConvergenceError::Package("vivoxsdk_x64.dll missing".into()))?;
    if digest(&version) != entry.version_dll_sha256.to_string()
        || digest(&vivox) != entry.vivox_dll_sha256.to_string()
    {
        return Err(ConvergenceError::Package(
            "DLL digest does not match signed manifest".into(),
        ));
    }
    Ok((version, vivox))
}

fn stage(parent: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix(".ncp-convergence-")
        .tempfile_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

// Hard links provide create-if-absent semantics on both Windows and Unix; no
// rename-over can clobber a file that appeared after preflight. Backup and
// destinations are all on the same install volume. Unsupported filesystems
// fail safely instead of falling back to an overwriting copy.
fn link_absent(source: &Path, dest: &Path) -> Result<()> {
    fs::hard_link(source, dest)?;
    Ok(())
}

fn remove_if_hash(path: &Path, expected: &str) -> Result<()> {
    if file_hash(path)? != expected {
        return Err(ConvergenceError::Conflict(format!(
            "modified file preserved: {}",
            path.display()
        )));
    }
    fs::remove_file(path)?;
    Ok(())
}

/// Like [`remove_if_hash`], but also accepts a hash in the signed
/// approved-original allowlist, not only an exact match for `expected`. Used
/// only for the adjacent `.original` backup after a verified restore: that
/// file may have been reused from a different approved build rather than
/// created by this specific install (see `resolve_adjacent_backup`), so an
/// approved-but-different hash is still known-good and safe to clear.
fn remove_if_hash_or_approved(
    path: &Path,
    expected: &str,
    is_approved: impl Fn(&str) -> bool,
) -> Result<()> {
    let hash = file_hash(path)?;
    if hash != expected && !is_approved(&hash) {
        return Err(ConvergenceError::Conflict(format!(
            "modified file preserved: {}",
            path.display()
        )));
    }
    fs::remove_file(path)?;
    Ok(())
}

fn cleanup_backup(p: &Paths, record: &Record, restoring: bool) -> Result<()> {
    cleanup_backup_inner(p, record, restoring, || Ok(()))
}

fn cleanup_backup_inner(
    p: &Paths,
    record: &Record,
    restoring: bool,
    after_evidence_removal: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let with_evidence = matches!(record.format, 2 | 4);
    // Never delete recovery material before detecting unknown contents, including
    // reserved names that cannot belong to this transaction's current phase.
    for item in fs::read_dir(&p.backup)? {
        let item = item?;
        let name = item.file_name();
        let expected = name == RECORD
            || name == ORIGINAL_VIVOX
            || (name == ORIGINAL_VERSION && record.original_version.is_some())
            || (restoring && (name == CURRENT_VIVOX || name == CURRENT_VERSION))
            || (with_evidence && name == EVIDENCE);
        if !expected {
            return Err(ConvergenceError::Conflict(
                "unexpected file in backup; manual inspection required".into(),
            ));
        }
        let meta = fs::symlink_metadata(item.path())?;
        if !meta.file_type().is_file() || is_reparse(&meta) {
            return Err(ConvergenceError::Conflict(
                "non-regular backup content; manual inspection required".into(),
            ));
        }
    }
    // Keep an independently named hard link until the directory is removed.
    // If any cleanup step fails, the evidence is still available for recovery.
    let evidence_path = p.backup.join(EVIDENCE);
    let recovery = p.backup.parent().unwrap().join(EVIDENCE_RECOVERY);
    let retained = with_evidence && exists(&evidence_path)?;
    if retained {
        link_absent(&evidence_path, &recovery)?;
        sync_directory(p.backup.parent().unwrap())?;
    }
    let result = (|| -> Result<()> {
        for name in [
            ORIGINAL_VIVOX,
            ORIGINAL_VERSION,
            CURRENT_VIVOX,
            CURRENT_VERSION,
            RECORD,
        ] {
            let path = p.backup.join(name);
            if exists(&path)? {
                fs::remove_file(path)?;
            }
        }
        if retained {
            fs::remove_file(&evidence_path)?;
        }
        after_evidence_removal()?;
        fs::remove_dir(&p.backup)?;
        Ok(())
    })();
    if result.is_err() && retained && !exists(&evidence_path).unwrap_or(true) {
        // If this cannot be recreated, the root recovery link remains intact.
        let _ = fs::hard_link(&recovery, &evidence_path);
    }
    result?;
    if retained {
        fs::remove_file(recovery)?;
    }
    Ok(())
}

fn rollback_install(p: &Paths, record: &Record, version_placed: bool) -> Result<()> {
    for (dest, backup, installed) in [
        (&p.version, ORIGINAL_VERSION, &record.installed_version),
        (&p.vivox, ORIGINAL_VIVOX, &record.installed_vivox),
    ] {
        let old = p.backup.join(backup);
        if exists(&old)? {
            let expected = if backup == ORIGINAL_VIVOX {
                Some(record.original_vivox.as_str())
            } else {
                record.original_version.as_deref()
            };
            if expected.is_none_or(|hash| file_hash(&old).ok().as_deref() != Some(hash)) {
                return Err(ConvergenceError::Conflict(format!(
                    "backup changed during rollback: {}",
                    old.display()
                )));
            }
            if exists(dest)? {
                remove_if_hash(dest, installed)?;
            }
            link_absent(&old, dest)?;
        } else if backup == ORIGINAL_VERSION
            && record.original_version.is_none()
            && version_placed
            && exists(dest)?
        {
            remove_if_hash(dest, installed)?;
        }
    }
    cleanup_backup(p, record, false)
}

/// Installs only the two DLLs from the ZIP. `entry` must be obtained from a
/// successfully verified signed manifest; the archive and each DLL are checked
/// against it again here. `consent` permits backing up the current Vivox DLL,
/// which must also match the signed original-DLL allowlist. The process check
/// must fail closed on errors and cover every UT4 shipping process. No elevation
/// is performed.
///
/// # Errors
/// Refuses conflicts, missing game files, an existing backup, a running game,
/// invalid archive or I/O errors. Rollback failures retain the backup and are
/// explicitly reported; never delete it without manual inspection.
///
/// `resolve_backup_mismatch` governs what happens when an adjacent `.original`
/// backup already exists but does not match the DLL this install would back
/// up: `false` reports [`ADJACENT_BACKUP_MISMATCH_MARKER`] so the caller can
/// ask the user to decide; `true` (only ever passed after that explicit
/// choice) quarantines the mismatched file under a hash-labelled name and
/// proceeds. A backup that *does* match is always reused as-is.
pub fn install(
    root: &Path,
    zip_path: &Path,
    entry: &ConvergenceEntry,
    consent: bool,
    resolve_backup_mismatch: bool,
    running: impl Fn() -> std::result::Result<bool, String>,
) -> Result<()> {
    install_inner(
        root,
        zip_path,
        entry,
        consent,
        resolve_backup_mismatch,
        running,
        || Ok(()),
    )
}

fn install_inner(
    root: &Path,
    zip_path: &Path,
    entry: &ConvergenceEntry,
    consent: bool,
    resolve_backup_mismatch: bool,
    running: impl Fn() -> std::result::Result<bool, String>,
    after_vivox: impl FnOnce() -> Result<()>,
) -> Result<()> {
    install_transaction(
        root,
        zip_path,
        entry,
        consent,
        resolve_backup_mismatch,
        running,
        None,
        || Ok(()),
        after_vivox,
    )
}

/// Installs using an independently authenticated evidence envelope matched to the
/// current, strictly verified manifest entry. The entry must come from a fresh
/// successful `Manifest::load_and_verify`, never from historical evidence.
/// The trusted root must come from the caller, not from the evidence.
///
/// See [`install`] for `resolve_backup_mismatch`.
pub fn install_with_evidence(
    root: &Path,
    zip_path: &Path,
    current_entry: &ConvergenceEntry,
    evidence: &ConvergenceInstallationEvidence,
    trust_root: &TrustRoot,
    consent: bool,
    resolve_backup_mismatch: bool,
    running: impl Fn() -> std::result::Result<bool, String>,
) -> Result<()> {
    let historical = evidence
        .verify_for_restore(trust_root)
        .map_err(|e| ConvergenceError::Conflict(format!("invalid installation evidence: {e}")))?;
    if historical.entry_for_restore() != current_entry {
        return Err(ConvergenceError::Conflict(
            "installation evidence does not match the current verified entry".into(),
        ));
    }
    let bytes = evidence
        .to_bytes()
        .map_err(|e| ConvergenceError::Conflict(format!("invalid installation evidence: {e}")))?;
    install_transaction(
        root,
        zip_path,
        current_entry,
        consent,
        resolve_backup_mismatch,
        running,
        Some(&bytes),
        || Ok(()),
        || Ok(()),
    )
}

fn install_transaction(
    root: &Path,
    zip_path: &Path,
    entry: &ConvergenceEntry,
    consent: bool,
    resolve_backup_mismatch: bool,
    running: impl Fn() -> std::result::Result<bool, String>,
    evidence: Option<&[u8]>,
    before_evidence: impl FnOnce() -> Result<()>,
    after_vivox: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if !consent {
        return Err(ConvergenceError::ConsentRequired);
    }
    game_closed(&running)?;
    let p = paths(root)?;
    if exists(&p.backup)?
        || (evidence.is_some() && exists(&p.backup.parent().unwrap().join(EVIDENCE_RECOVERY))?)
    {
        return Err(ConvergenceError::Conflict(
            "backup or evidence recovery file already exists; restore or inspect it first".into(),
        ));
    }
    let original_vivox = file_hash(&p.vivox)?;
    if original_vivox == entry.vivox_dll_sha256.to_string() {
        return Err(ConvergenceError::Conflict(
            "Convergence Vivox DLL exists without its managed backup; manual inspection required"
                .into(),
        ));
    }
    if !entry
        .approved_original_vivox_sha256
        .iter()
        .any(|d| d.to_string() == original_vivox)
    {
        return Err(ConvergenceError::Conflict(
            "existing Vivox DLL is not in the signed original-DLL allowlist".into(),
        ));
    }
    let original_version = if exists(&p.version)? {
        let hash = file_hash(&p.version)?;
        if hash != entry.version_dll_sha256.to_string()
            && !entry
                .approved_version_dll_sha256
                .iter()
                .any(|d| d.to_string() == hash)
        {
            return Err(ConvergenceError::Conflict(
                "existing version.dll is not an approved Convergence artifact".into(),
            ));
        }
        Some(hash)
    } else {
        None
    };
    // Resolve (or report, for the caller to ask the user) any adjacent
    // `.original` backup before downloading/packaging anything, so a decision
    // is never requested after unnecessary network/CPU work, and so no partial
    // transaction state exists if the user has not yet chosen how to proceed.
    // A backup already known-good per the signed allowlist is never flagged,
    // even if it differs from the DLL currently live on disk (e.g. a different
    // approved build than what happens to be installed right now).
    let vivox_is_approved = |hash: &str| {
        entry
            .approved_original_vivox_sha256
            .iter()
            .any(|d| d.to_string() == hash)
    };
    let version_is_approved = |hash: &str| {
        entry
            .approved_version_dll_sha256
            .iter()
            .any(|d| d.to_string() == hash)
    };
    resolve_adjacent_backup(
        &p.vivox,
        Some(&original_vivox),
        vivox_is_approved,
        resolve_backup_mismatch,
    )?;
    resolve_adjacent_backup(
        &p.version,
        original_version.as_deref(),
        version_is_approved,
        resolve_backup_mismatch,
    )?;
    let (version, vivox) = package(zip_path, entry)?;
    game_closed(&running)?;
    fs::create_dir(&p.backup)?;
    let record = Record {
        format: if evidence.is_some() { 4 } else { 3 },
        archive: entry.sha256.to_string(),
        installed_vivox: entry.vivox_dll_sha256.to_string(),
        installed_version: entry.version_dll_sha256.to_string(),
        original_vivox,
        original_version,
        evidence_sha256: evidence.map(digest),
    };
    let mut version_placed = false;
    let mut vivox_copy_created = false;
    let mut version_copy_created = false;
    let operation = (|| -> Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p.backup.join(RECORD))?;
        serde_json::to_writer(&mut f, &record)
            .map_err(|e| ConvergenceError::Conflict(format!("cannot write backup record: {e}")))?;
        f.sync_all()?;
        before_evidence()?;
        if let Some(bytes) = evidence {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(p.backup.join(EVIDENCE))?;
            f.write_all(bytes)?;
            f.sync_all()?;
            if read_regular_bounded(&p.backup.join(EVIDENCE), MAX_CONVERGENCE_EVIDENCE_BYTES)?
                != bytes
            {
                return Err(ConvergenceError::Conflict(
                    "persisted evidence changed during install".into(),
                ));
            }
            // Commit both the evidence entry and the backup-directory entry
            // before staging or replacing any file in the game tree.
            sync_directory(&p.backup)?;
            sync_directory(p.backup.parent().unwrap())?;
        }
        let version_stage = stage(p.version.parent().unwrap(), &version)?;
        let vivox_stage = stage(p.vivox.parent().unwrap(), &vivox)?;
        for item in fs::read_dir(&p.backup)? {
            let name = item?.file_name();
            if name != RECORD && !(evidence.is_some() && name == EVIDENCE) {
                return Err(ConvergenceError::Conflict(
                    "unexpected file in backup; manual inspection required".into(),
                ));
            }
        }
        let saved: Record =
            serde_json::from_slice(&read_regular_bounded(&p.backup.join(RECORD), 4096)?)
                .map_err(|_| ConvergenceError::Conflict("invalid backup record".into()))?;
        if saved != record
            || evidence.is_some_and(|bytes| {
                read_regular_bounded(&p.backup.join(EVIDENCE), MAX_CONVERGENCE_EVIDENCE_BYTES)
                    .ok()
                    .as_deref()
                    != Some(bytes)
            })
        {
            return Err(ConvergenceError::Conflict(
                "backup changed during install".into(),
            ));
        }
        vivox_copy_created =
            create_original_copy(&p.vivox, &record.original_vivox, vivox_is_approved)?;
        if let Some(expected) = &record.original_version {
            version_copy_created = create_original_copy(&p.version, expected, version_is_approved)?;
        }
        if file_hash(&p.vivox)? != record.original_vivox {
            return Err(ConvergenceError::Conflict(
                "Vivox changed during install".into(),
            ));
        }
        fs::rename(&p.vivox, p.backup.join(ORIGINAL_VIVOX))?;
        if file_hash(&p.backup.join(ORIGINAL_VIVOX))? != record.original_vivox {
            return Err(ConvergenceError::Conflict(
                "Vivox changed during backup".into(),
            ));
        }
        link_absent(vivox_stage.path(), &p.vivox)?;
        after_vivox()?;
        if let Some(expected) = &record.original_version {
            if file_hash(&p.version)? != *expected {
                return Err(ConvergenceError::Conflict(
                    "version.dll changed during install".into(),
                ));
            }
            fs::rename(&p.version, p.backup.join(ORIGINAL_VERSION))?;
            if file_hash(&p.backup.join(ORIGINAL_VERSION))? != *expected {
                return Err(ConvergenceError::Conflict(
                    "version.dll changed during backup".into(),
                ));
            }
        }
        link_absent(version_stage.path(), &p.version)?;
        version_placed = true;
        if let Some(bytes) = evidence {
            if read_regular_bounded(&p.backup.join(EVIDENCE), MAX_CONVERGENCE_EVIDENCE_BYTES)?
                != bytes
                || validated_record(&p, entry, true)? != record
            {
                return Err(ConvergenceError::Conflict(
                    "backup changed during install".into(),
                ));
            }
        }
        Ok(())
    })();
    if let Err(cause) = operation {
        let rollback = (|| -> Result<()> {
            rollback_install(&p, &record, version_placed)?;
            if vivox_copy_created {
                remove_if_hash(&original_path(&p.vivox), &record.original_vivox)?;
            }
            if version_copy_created {
                remove_if_hash(
                    &original_path(&p.version),
                    record.original_version.as_deref().unwrap(),
                )?;
            }
            Ok(())
        })();
        return match rollback {
            Ok(()) => Err(cause),
            Err(rollback) => Err(ConvergenceError::Rollback {
                cause: cause.to_string(),
                rollback: rollback.to_string(),
            }),
        };
    }
    Ok(())
}

/// Check whether a managed installation matches the verified entry and has a
/// complete, consistent backup. A partial or unmanaged installation is an
/// error, not an enabled status. This is a snapshot, not an installation lock.
///
/// # Errors
/// Reports invalid game paths, inconsistent backups, changed DLLs, and I/O errors.
pub fn installed(root: &Path, entry: &ConvergenceEntry) -> Result<bool> {
    let p = paths(root)?;
    if !exists(&p.backup)? {
        let vivox = file_hash(&p.vivox)?;
        let version_is_voice =
            exists(&p.version)? && file_hash(&p.version)? == entry.version_dll_sha256.to_string();
        if vivox == entry.vivox_dll_sha256.to_string() || version_is_voice {
            return Err(ConvergenceError::Conflict(
                "Convergence DLL exists without its managed backup; manual inspection required"
                    .into(),
            ));
        }
        return Ok(false);
    }
    validated_record(&p, entry, false)?;
    Ok(true)
}

/// Check an evidence-backed installation using its trusted historical offer.
/// `current_entry` is used only to detect unmanaged DLLs when no backup exists;
/// it does not replace the historical offer when a backup is present.
pub fn installed_with_evidence(
    root: &Path,
    current_entry: &ConvergenceEntry,
    trust_root: &TrustRoot,
) -> Result<bool> {
    let p = paths(root)?;
    if exists(&p.backup.parent().unwrap().join(EVIDENCE_RECOVERY))? {
        return Err(ConvergenceError::Conflict(
            "evidence recovery file requires manual inspection".into(),
        ));
    }
    if !exists(&p.backup)? {
        return installed(root, current_entry);
    }
    let (_, historical_entry) = read_evidence(&p, trust_root)?;
    validated_record(&p, &historical_entry, true)?;
    Ok(true)
}

/// Check whether a complete evidence-backed installation can be restored.
/// This does not authorize launch or installation and does not consult the current offer.
pub fn restorable_with_evidence(root: &Path, trust_root: &TrustRoot) -> Result<bool> {
    let p = paths(root)?;
    if exists(&p.backup.parent().unwrap().join(EVIDENCE_RECOVERY))? {
        return Err(ConvergenceError::Conflict(
            "evidence recovery file requires manual inspection".into(),
        ));
    }
    if !exists(&p.backup)? {
        return Ok(false);
    }
    let (_, historical_entry) = read_evidence(&p, trust_root)?;
    validated_record(&p, &historical_entry, true)?;
    Ok(true)
}

/// Check a managed installation against the current verified offer for launch.
/// Historical evidence remains usable for restore but does not authorize an old
/// payload when the currently signed offer has changed.
pub fn installed_current_with_evidence(
    root: &Path,
    current_entry: &ConvergenceEntry,
    trust_root: &TrustRoot,
) -> Result<bool> {
    let p = paths(root)?;
    if exists(&p.backup.parent().unwrap().join(EVIDENCE_RECOVERY))? {
        return Err(ConvergenceError::Conflict(
            "evidence recovery file requires manual inspection".into(),
        ));
    }
    if !exists(&p.backup)? {
        return installed(root, current_entry);
    }
    let (_, historical_entry) = read_evidence(&p, trust_root)?;
    if &historical_entry != current_entry {
        return Err(ConvergenceError::Conflict(
            "installed Convergence does not match the current signed offer".into(),
        ));
    }
    validated_record(&p, current_entry, true)?;
    Ok(true)
}

// Signed digests do not protect paths or file handles from races. This is not
// sufficient on its own to authorize restore across an elevation boundary.
fn validated_record(p: &Paths, entry: &ConvergenceEntry, with_evidence: bool) -> Result<Record> {
    real_dir(&p.backup)?;
    let bytes = read_regular_bounded(&p.backup.join(RECORD), 4096)?;
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|_| ConvergenceError::Conflict("invalid backup record".into()))?;
    let evidence_hash = if with_evidence {
        Some(digest(&read_regular_bounded(
            &p.backup.join(EVIDENCE),
            MAX_CONVERGENCE_EVIDENCE_BYTES,
        )?))
    } else {
        None
    };
    if !(if with_evidence {
        matches!(record.format, 2 | 4)
    } else {
        matches!(record.format, 1 | 3)
    }) || record.evidence_sha256 != evidence_hash
        || record.archive != entry.sha256.to_string()
        || record.installed_version != entry.version_dll_sha256.to_string()
        || record.installed_vivox != entry.vivox_dll_sha256.to_string()
    {
        return Err(ConvergenceError::Conflict(
            "backup does not match this signed Convergence artifact".into(),
        ));
    }
    if exists(&p.backup.join(CURRENT_VIVOX))? || exists(&p.backup.join(CURRENT_VERSION))? {
        return Err(ConvergenceError::Conflict(
            "interrupted restore needs manual recovery".into(),
        ));
    }
    if record.original_vivox == record.installed_vivox
        || !entry
            .approved_original_vivox_sha256
            .iter()
            .any(|d| d.to_string() == record.original_vivox)
    {
        return Err(ConvergenceError::Conflict(
            "Vivox backup is not a distinct, signed approved original DLL".into(),
        ));
    }
    if file_hash(&p.vivox)? != record.installed_vivox
        || file_hash(&p.version)? != record.installed_version
        || file_hash(&p.backup.join(ORIGINAL_VIVOX))? != record.original_vivox
    {
        return Err(ConvergenceError::Conflict(
            "installed DLL or Vivox backup was modified".into(),
        ));
    }
    match &record.original_version {
        Some(hash) => {
            if hash != &entry.version_dll_sha256.to_string()
                && !entry
                    .approved_version_dll_sha256
                    .iter()
                    .any(|d| d.to_string() == *hash)
            {
                return Err(ConvergenceError::Conflict(
                    "backup version.dll is not approved".into(),
                ));
            }
            if file_hash(&p.backup.join(ORIGINAL_VERSION))? != *hash {
                return Err(ConvergenceError::Conflict(
                    "version.dll backup was modified".into(),
                ));
            }
        }
        None if exists(&p.backup.join(ORIGINAL_VERSION))? => {
            return Err(ConvergenceError::Conflict(
                "ambiguous version.dll backup".into(),
            ))
        }
        None => {}
    }
    if record.format >= 3 {
        let adjacent_vivox = file_hash(&original_path(&p.vivox))?;
        if !entry
            .approved_original_vivox_sha256
            .iter()
            .any(|d| d.to_string() == adjacent_vivox)
        {
            return Err(ConvergenceError::Conflict(
                "adjacent Vivox backup was modified".into(),
            ));
        }
        match &record.original_version {
            Some(_) => {
                let adjacent_version = file_hash(&original_path(&p.version))?;
                if adjacent_version != entry.version_dll_sha256.to_string()
                    && !entry
                        .approved_version_dll_sha256
                        .iter()
                        .any(|d| d.to_string() == adjacent_version)
                {
                    return Err(ConvergenceError::Conflict(
                        "adjacent version.dll backup was modified".into(),
                    ));
                }
            }
            None if exists(&original_path(&p.version))? => {
                return Err(ConvergenceError::Conflict(
                    "unexpected adjacent version.dll backup".into(),
                ));
            }
            None => {}
        }
    }
    for item in fs::read_dir(&p.backup)? {
        let name = item?.file_name();
        if name != RECORD
            && !(with_evidence && name == EVIDENCE)
            && name != ORIGINAL_VIVOX
            && !(record.original_version.is_some() && name == ORIGINAL_VERSION)
        {
            return Err(ConvergenceError::Conflict(
                "unexpected file in backup; manual inspection required".into(),
            ));
        }
    }
    Ok(record)
}

/// Restore the pre-install files after validating installed and backed-up DLLs
/// against the signed entry used for installation. Callers must still protect
/// paths and file handles from untrusted changes across an elevation boundary.
///
/// # Errors
/// Reports conflicts, process-check failures, I/O failures and rollback failures.
/// `RestoreCleanup` means file changes completed but cleanup failed; callers
/// must not retry automatically and should preserve remaining recovery material.
pub fn restore(
    root: &Path,
    entry: &ConvergenceEntry,
    running: impl Fn() -> std::result::Result<bool, String>,
) -> Result<()> {
    restore_transaction(root, Some(entry), None, running, || Ok(()))
}

/// Restore using only the signed historical offer stored in the backup.
/// This does not consult the current manifest or authorize installation.
pub fn restore_with_evidence(
    root: &Path,
    trust_root: &TrustRoot,
    running: impl Fn() -> std::result::Result<bool, String>,
) -> Result<()> {
    restore_transaction(root, None, Some(trust_root), running, || Ok(()))
}

fn read_evidence(p: &Paths, trust_root: &TrustRoot) -> Result<(Vec<u8>, ConvergenceEntry)> {
    real_dir(&p.backup)?;
    let path = p.backup.join(EVIDENCE);
    // A legacy (pre-evidence) backup has a record but no `evidence.json`. Report
    // this as a clear, actionable conflict rather than a raw file-not-found I/O
    // error, since it is an expected state transition rather than a corrupt disk.
    if !exists(&path)? {
        return Err(ConvergenceError::Conflict(
            "backup predates verified installation evidence and cannot be restored automatically; manual inspection required"
                .into(),
        ));
    }
    let bytes = read_regular_bounded(&path, MAX_CONVERGENCE_EVIDENCE_BYTES)?;
    let evidence = ConvergenceInstallationEvidence::from_bytes(&bytes)
        .map_err(|e| ConvergenceError::Conflict(format!("invalid evidence: {e}")))?;
    let verified = evidence
        .verify_for_restore(trust_root)
        .map_err(|e| ConvergenceError::Conflict(format!("invalid evidence: {e}")))?;
    Ok((bytes, verified.entry_for_restore().clone()))
}

fn restore_transaction(
    root: &Path,
    legacy_entry: Option<&ConvergenceEntry>,
    trust_root: Option<&TrustRoot>,
    running: impl Fn() -> std::result::Result<bool, String>,
    after_vivox: impl FnOnce() -> Result<()>,
) -> Result<()> {
    game_closed(&running)?;
    let p = paths(root)?;
    if trust_root.is_some() && exists(&p.backup.parent().unwrap().join(EVIDENCE_RECOVERY))? {
        return Err(ConvergenceError::Conflict(
            "evidence recovery file requires manual inspection".into(),
        ));
    }
    let evidence = trust_root
        .map(|trust| read_evidence(&p, trust))
        .transpose()?;
    let entry = evidence
        .as_ref()
        .map(|(_, entry)| entry)
        .or(legacy_entry)
        .expect("one restore authority is required");
    let record = validated_record(&p, entry, evidence.is_some())?;
    game_closed(&running)?;
    if let Some(trust) = trust_root {
        if Some(&read_evidence(&p, trust)?) != evidence.as_ref() {
            return Err(ConvergenceError::Conflict(
                "backup evidence changed during restore".into(),
            ));
        }
    }
    if validated_record(&p, entry, evidence.is_some())? != record {
        return Err(ConvergenceError::Conflict(
            "backup record changed during restore".into(),
        ));
    }
    let operation = (|| -> Result<()> {
        fs::rename(&p.vivox, p.backup.join(CURRENT_VIVOX))?;
        if file_hash(&p.backup.join(CURRENT_VIVOX))? != record.installed_vivox {
            return Err(ConvergenceError::Conflict(
                "Vivox changed during restore".into(),
            ));
        }
        link_absent(&p.backup.join(ORIGINAL_VIVOX), &p.vivox)?;
        if file_hash(&p.vivox)? != record.original_vivox {
            return Err(ConvergenceError::Conflict(
                "Vivox backup changed during restore".into(),
            ));
        }
        after_vivox()?;
        fs::rename(&p.version, p.backup.join(CURRENT_VERSION))?;
        if file_hash(&p.backup.join(CURRENT_VERSION))? != record.installed_version {
            return Err(ConvergenceError::Conflict(
                "version.dll changed during restore".into(),
            ));
        }
        if let Some(expected) = &record.original_version {
            link_absent(&p.backup.join(ORIGINAL_VERSION), &p.version)?;
            if file_hash(&p.version)? != *expected {
                return Err(ConvergenceError::Conflict(
                    "version.dll backup changed during restore".into(),
                ));
            }
        }
        Ok(())
    })();
    if let Err(cause) = operation {
        let rollback = (|| -> Result<()> {
            for (dest, current, original) in [
                (
                    &p.version,
                    CURRENT_VERSION,
                    record.original_version.as_deref(),
                ),
                (
                    &p.vivox,
                    CURRENT_VIVOX,
                    Some(record.original_vivox.as_str()),
                ),
            ] {
                let saved = p.backup.join(current);
                if exists(&saved)? {
                    let installed = if current == CURRENT_VERSION {
                        &record.installed_version
                    } else {
                        &record.installed_vivox
                    };
                    if file_hash(&saved)? != *installed {
                        return Err(ConvergenceError::Conflict(format!(
                            "saved installed DLL changed during rollback: {}",
                            saved.display()
                        )));
                    }
                    if exists(dest)? {
                        let expected = original.ok_or_else(|| {
                            ConvergenceError::Conflict("unexpected file during rollback".into())
                        })?;
                        remove_if_hash(dest, expected)?;
                    }
                    link_absent(&saved, dest)?;
                    fs::remove_file(saved)?;
                }
            }
            Ok(())
        })();
        return match rollback {
            Ok(()) => Err(cause),
            Err(rollback) => Err(ConvergenceError::Rollback {
                cause: cause.to_string(),
                rollback: rollback.to_string(),
            }),
        };
    }
    if record.format >= 3 {
        let cleanup = (|| -> Result<()> {
            remove_if_hash_or_approved(&original_path(&p.vivox), &record.original_vivox, |hash| {
                entry
                    .approved_original_vivox_sha256
                    .iter()
                    .any(|d| d.to_string() == hash)
            })?;
            if let Some(expected) = &record.original_version {
                remove_if_hash_or_approved(&original_path(&p.version), expected, |hash| {
                    entry
                        .approved_version_dll_sha256
                        .iter()
                        .any(|d| d.to_string() == hash)
                })?;
            }
            Ok(())
        })();
        cleanup.map_err(|error| ConvergenceError::RestoreCleanup {
            cause: error.to_string(),
        })?;
    }
    cleanup_backup(&p, &record, true).map_err(|error| ConvergenceError::RestoreCleanup {
        cause: error.to_string(),
    })
}
