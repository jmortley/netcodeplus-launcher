//! A folder of downloads, each kept under its own SHA-256.
//!
//! ```text
//! <data folder>/<name>/
//!   lock                   held by the one launcher that writes here
//!   partial/<sha256>       a download that is not complete, or not checked yet
//!   objects/<sha256>       a complete file that had this digest when it arrived
//!   releases/<sha256>.*    what a finished set of files belongs to
//!   verified.json          the last set that was finished
//! ```
//!
//! No name in here comes from anywhere but a digest or this program, so nothing
//! a server or a document says can pick a path. A file only gets its name under
//! `objects` by a rename, after its bytes were read back and hashed through the
//! same handle it was written with. Files that share content are one file, so a
//! new release only brings what changed.
//!
//! # Links
//!
//! Nothing is written through a link. The launcher's data folder, this folder
//! and those in it must be plain folders, and each is held open while the vault
//! is, on Windows in a way that keeps others from renaming or replacing it.
//! What lies above the launcher's data folder is the player's profile and may
//! be anywhere. A partial file that is a link, or has a second name somewhere
//! else, is unlinked and started again: writing into it would change that other
//! file.
//!
//! No error here names a path or quotes the system's own words.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ncp_manifest::Sha256Digest;
use sha2::{Digest as _, Sha256};
use tempfile::TempPath;

use crate::fs_util::rename_with_retry;

const LOCK: &str = "lock";
const PARTIAL: &str = "partial";
const OBJECTS: &str = "objects";
const RELEASES: &str = "releases";
const VERIFIED: &str = "verified.json";

/// How much of a file is read at a time when it is hashed.
const HASH_CHUNK: usize = 1024 * 1024;

/// What went wrong with the folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultError {
    /// The drive is full.
    Full,
    /// Another program has something in here open: most likely a second
    /// launcher.
    InUse,
    /// One of the folders is a link to somewhere else.
    Linked,
    /// Anything else: no access, a broken drive.
    Failed,
}

impl From<io::Error> for VaultError {
    fn from(e: io::Error) -> Self {
        /// Windows' `ERROR_SHARING_VIOLATION`.
        const SHARING_VIOLATION: i32 = 32;
        if cfg!(windows) && e.raw_os_error() == Some(SHARING_VIOLATION) {
            return Self::InUse;
        }
        match e.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Self::Full,
            _ => Self::Failed,
        }
    }
}

/// Where the downloads are. Looking takes no lock and changes nothing.
#[derive(Debug, Clone)]
pub struct Vault {
    data: PathBuf,
    root: PathBuf,
}

impl Vault {
    /// The vault called `name` in the launcher's own `data` folder.
    #[must_use]
    pub fn new(data: &Path, name: &str) -> Self {
        Self {
            data: data.to_path_buf(),
            root: data.join(name),
        }
    }

    /// Its folder.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn at(&self, folder: &str, digest: &Sha256Digest) -> PathBuf {
        self.root.join(folder).join(digest.to_string())
    }

    /// Whether a complete file of that length is here. Its bytes are not
    /// looked at, so this is only good for telling the player what to expect.
    #[must_use]
    pub fn has(&self, digest: &Sha256Digest, size: u64) -> bool {
        plain_len(&self.at(OBJECTS, digest)) == Some(size)
    }

    /// How much of an unfinished download is here.
    #[must_use]
    pub fn started(&self, digest: &Sha256Digest) -> u64 {
        plain_len(&self.at(PARTIAL, digest)).unwrap_or(0)
    }

    /// Take the folder for writing, making it if need be.
    ///
    /// # Errors
    ///
    /// [`VaultError`]; [`VaultError::InUse`] while another launcher has it.
    pub fn open(&self) -> Result<OpenVault, VaultError> {
        fs::create_dir_all(&self.data)?;
        let mut held = vec![hold(&self.data)?, make_and_hold(&self.root)?];
        let lock = open_own(&self.root.join(LOCK))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(VaultError::InUse),
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        for folder in [PARTIAL, OBJECTS, RELEASES] {
            held.push(make_and_hold(&self.root.join(folder))?);
        }
        Ok(OpenVault {
            vault: self.clone(),
            _held: held,
            _lock: lock,
        })
    }
}

/// The length of the plain file at `path`.
pub(crate) fn plain_len(path: &Path) -> Option<u64> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.is_file() && !is_reparse(meta))
        .map(|meta| meta.len())
}

/// The folder, taken for writing until this is dropped.
#[derive(Debug)]
pub struct OpenVault {
    vault: Vault,
    _held: Vec<File>,
    _lock: File,
}

impl OpenVault {
    /// The complete file with this digest's name, to be hashed. `None` when it
    /// is missing, has another length or is a link: then it has to be fetched.
    ///
    /// # Errors
    ///
    /// [`VaultError::Failed`] when it is there and cannot be opened.
    pub fn object(&self, digest: &Sha256Digest, size: u64) -> Result<Option<File>, VaultError> {
        let path = self.vault.at(OBJECTS, digest);
        if plain_len(&path) != Some(size) {
            return Ok(None);
        }
        Ok(Some(open_to_read(&path)?))
    }

    /// The unfinished download of this digest, new and empty if there is none.
    ///
    /// # Errors
    ///
    /// [`VaultError`] when it can't be opened or made.
    pub fn partial(&self, digest: &Sha256Digest) -> Result<Partial, VaultError> {
        let path = self.vault.at(PARTIAL, digest);
        let mut file = open_own(&path)?;
        let len = file.seek(SeekFrom::End(0))?;
        Ok(Partial { file, path, len })
    }

    /// Give a download that was checked its place among the complete files. An
    /// older file there, which must have been found bad, is replaced in the
    /// same step.
    ///
    /// # Errors
    ///
    /// [`VaultError`]; the download then stays where it was.
    pub fn keep(&self, partial: Partial, digest: &Sha256Digest) -> Result<(), VaultError> {
        partial.file.sync_all()?;
        // Still open: on Windows nobody else can write to it until it is there.
        rename_with_retry(&partial.path, &self.vault.at(OBJECTS, digest))?;
        sync_folder(&self.vault.root.join(OBJECTS));
        Ok(())
    }

    /// Remove every unfinished download. Complete files stay.
    ///
    /// # Errors
    ///
    /// [`VaultError`] at the first one that can't be removed.
    pub fn discard_partials(&self) -> Result<(), VaultError> {
        for entry in fs::read_dir(self.vault.root.join(PARTIAL))? {
            // A link is removed itself, not what it leads to. A folder is not
            // ours and stays.
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Remove a complete file that nothing needs any more.
    ///
    /// # Errors
    ///
    /// [`VaultError`] when it is there and can't be removed.
    pub fn forget(&self, digest: &Sha256Digest) -> Result<(), VaultError> {
        match fs::remove_file(self.vault.at(OBJECTS, digest)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Write `bytes` beside the finished sets of files as
    /// `releases/<digest>.<ending>`.
    ///
    /// # Errors
    ///
    /// [`VaultError`]; nothing is there then, or what was there before.
    pub fn put_release(
        &self,
        digest: &Sha256Digest,
        ending: &str,
        bytes: &[u8],
    ) -> Result<(), VaultError> {
        let folder = self.vault.root.join(RELEASES);
        Pending::write(&folder.join(format!("{digest}.{ending}")), bytes)?.commit()
    }

    /// Write `verified.json`, ready to replace the one before. Until it is
    /// committed that one still counts.
    ///
    /// # Errors
    ///
    /// [`VaultError`] when it can't be written.
    pub fn prepare_verified(&self, bytes: &[u8]) -> Result<Pending, VaultError> {
        Pending::write(&self.vault.root.join(VERIFIED), bytes)
    }
}

/// A download that is not finished. Open for writing, by nobody else.
#[derive(Debug)]
pub struct Partial {
    file: File,
    path: PathBuf,
    len: u64,
}

impl Partial {
    /// How many bytes are there: where the next ones go.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing is there yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Add `bytes` at the end.
    ///
    /// # Errors
    ///
    /// [`VaultError`]. What was there before is still all there is: a piece
    /// that was written halfway is taken off again.
    pub fn append(&mut self, bytes: &[u8]) -> Result<(), VaultError> {
        if let Err(e) = self.file.write_all(bytes) {
            self.cut(self.len)?;
            return Err(e.into());
        }
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Throw away what is there.
    ///
    /// # Errors
    ///
    /// [`VaultError`] when the file can't be shortened.
    pub fn restart(&mut self) -> Result<(), VaultError> {
        self.cut(0)
    }

    fn cut(&mut self, len: u64) -> Result<(), VaultError> {
        self.file.set_len(len)?;
        self.file.seek(SeekFrom::Start(len))?;
        self.len = len;
        Ok(())
    }

    /// The digest of what is on the disk now ([`digest`]).
    ///
    /// # Errors
    ///
    /// [`VaultError`] on a read failure.
    pub fn digest(
        &mut self,
        stop: &AtomicBool,
        read: &AtomicU64,
    ) -> Result<Option<Sha256Digest>, VaultError> {
        self.file.sync_all()?;
        digest(&mut self.file, stop, read)
    }
}

/// SHA-256 of `file` from its start. `None` when `stop` was set meanwhile.
/// `read` counts the bytes as they go by.
///
/// # Errors
///
/// [`VaultError`] on a read failure.
pub fn digest(
    file: &mut File,
    stop: &AtomicBool,
    read: &AtomicU64,
) -> Result<Option<Sha256Digest>, VaultError> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; HASH_CHUNK];
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(Some(Sha256Digest::from_bytes(hasher.finalize().into())));
        }
        hasher.update(&buffer[..n]);
        read.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// A small file, written beside the one it is to replace. Until
/// [`Self::commit`] nothing has changed, and dropping it leaves nothing.
#[derive(Debug)]
pub struct Pending {
    from: TempPath,
    to: PathBuf,
}

impl Pending {
    /// Write `bytes` to the disk, ready to become `path`.
    ///
    /// # Errors
    ///
    /// [`VaultError`] when they can't be written.
    pub fn write(path: &Path, bytes: &[u8]) -> Result<Self, VaultError> {
        let folder = path.parent().ok_or(VaultError::Failed)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        Ok(Self {
            from: file.into_temp_path(),
            to: path.to_path_buf(),
        })
    }

    /// Put it in its place, in one step.
    ///
    /// # Errors
    ///
    /// [`VaultError`]; the file it was to replace is still there then.
    pub fn commit(self) -> Result<(), VaultError> {
        rename_with_retry(&self.from, &self.to)?;
        self.sync();
        Ok(())
    }

    /// [`Self::commit`] with one try and no wait, for a caller that holds a
    /// lock. It may be called again after an error.
    ///
    /// # Errors
    ///
    /// As [`Self::commit`].
    pub fn commit_now(&self) -> Result<(), VaultError> {
        fs::rename(&self.from, &self.to)?;
        self.sync();
        Ok(())
    }

    fn sync(&self) {
        if let Some(folder) = self.to.parent() {
            sync_folder(folder);
        }
    }
}

/// Make a rename in `folder` last through a power cut, where the system has a
/// way to ask for that. NTFS keeps its own journal.
pub(crate) fn sync_folder(folder: &Path) {
    #[cfg(unix)]
    let _ = File::open(folder).and_then(|folder| folder.sync_all());
    #[cfg(not(unix))]
    let _ = folder;
}

/// Make `folder` if it isn't there, for this user only, and [`hold`] it.
pub(crate) fn make_and_hold(folder: &Path) -> Result<File, VaultError> {
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(folder) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e.into()),
        _ => hold(folder),
    }
}

/// Open `folder` itself, which must not be a link, and keep it. On Windows it
/// can't be renamed or removed while the handle lives, so it can't be swapped
/// for a link either.
pub(crate) fn hold(folder: &Path) -> Result<File, VaultError> {
    #[cfg(windows)]
    let opened = {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        OpenOptions::new()
            .read(true)
            // Files in it may come and go; the folder itself may not.
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(folder)?
    };
    #[cfg(not(windows))]
    let opened = {
        if !fs::symlink_metadata(folder)?.is_dir() {
            return Err(VaultError::Linked);
        }
        File::open(folder)?
    };
    let meta = opened.metadata()?;
    if !meta.is_dir() || is_reparse(&meta) {
        return Err(VaultError::Linked);
    }
    Ok(opened)
}

/// Whether what `meta` describes is a link, a junction or any other reparse
/// point. `FileType::is_symlink` alone leaves some of those out.
pub(crate) fn is_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// How every file in the vault is opened: the name itself, never what a link
/// there leads to, and on Windows with nobody else writing meanwhile.
pub(crate) fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };
        options
            // Deleting is shared so that this program can rename the file while
            // it still holds it.
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

pub(crate) fn open_to_read(path: &Path) -> Result<File, VaultError> {
    let file = options().open(path)?;
    if !is_own(&file, path)? {
        return Err(VaultError::Linked);
    }
    Ok(file)
}

/// Open the file at `path` for writing, new if there is none. Whatever else has
/// that name is unlinked first, not written into.
pub(crate) fn open_own(path: &Path) -> Result<File, VaultError> {
    for _ in 0..2 {
        match options().write(true).create_new(true).open(path) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            made => return Ok(made?),
        }
        // Looked at before it is opened too: where a link can't be opened as
        // itself, opening it would already have reached somewhere else.
        if plain_len(path).is_some() {
            let file = options().write(true).open(path)?;
            if is_own(&file, path)? {
                return Ok(file);
            }
        }
        fs::remove_file(path)?;
    }
    Err(VaultError::Linked)
}

/// Whether the open `file` is the plain file at `path`, and has no other name.
#[cfg(windows)]
#[allow(unsafe_code)]
fn is_own(file: &File, _path: &Path) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse(&meta) {
        return Ok(false);
    }
    // SAFETY: all-zero bytes are a valid value of this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for as long as `file` lives, and `info` is a
    // valid place for the call to write its answer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks == 1)
}

/// Whether the open `file` is the plain file at `path`, and has no other name.
#[cfg(unix)]
fn is_own(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let (open, named) = (file.metadata()?, fs::symlink_metadata(path)?);
    Ok(open.is_file()
        && named.is_file()
        && open.nlink() == 1
        && (open.dev(), open.ino()) == (named.dev(), named.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn digest_of(bytes: &[u8]) -> Sha256Digest {
        Sha256Digest::from_bytes(Sha256::digest(bytes).into())
    }

    fn vault() -> (TempDir, Vault) {
        let dir = tempfile::tempdir().expect("a folder");
        let vault = Vault::new(&dir.path().join("launcher"), "season");
        (dir, vault)
    }

    fn hash(partial: &mut Partial) -> Option<Sha256Digest> {
        partial
            .digest(&AtomicBool::new(false), &AtomicU64::new(0))
            .expect("readable")
    }

    /// A link to the folder `to`, made as a player without rights can: on
    /// Windows a junction.
    fn link_folder(to: &Path, at: &Path) {
        #[cfg(windows)]
        {
            // `mklink` takes a forward slash for the start of a switch.
            let own = |path: &Path| path.components().collect::<PathBuf>();
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([own(at), own(to)])
                .output()
                .expect("cmd runs");
            assert!(made.status.success(), "{made:?}");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).expect("a link");
    }

    #[test]
    fn a_download_survives_a_restart_and_moves_once_checked() {
        let (_dir, vault) = vault();
        let digest = digest_of(b"first second");
        assert!(!vault.has(&digest, 12) && vault.started(&digest) == 0);
        {
            let open = vault.open().expect("a new vault");
            let mut partial = open.partial(&digest).expect("a file");
            assert!(partial.is_empty());
            partial.append(b"first ").expect("written");
        }
        assert_eq!(vault.started(&digest), 6);

        let open = vault.open().expect("the same vault");
        let mut partial = open.partial(&digest).expect("the same file");
        assert_eq!(partial.len(), 6);
        partial.append(b"second").expect("written");
        assert_eq!(hash(&mut partial), Some(digest));
        open.keep(partial, &digest).expect("kept");
        assert!(vault.has(&digest, 12) && vault.started(&digest) == 0);
        assert!(!vault.has(&digest, 11));

        let mut object = open.object(&digest, 12).expect("readable").expect("there");
        let read = AtomicU64::new(0);
        let found = super::digest(&mut object, &AtomicBool::new(false), &read);
        assert_eq!(found, Ok(Some(digest)));
        assert_eq!(read.load(Ordering::Relaxed), 12);
        assert!(open.object(&digest, 13).expect("readable").is_none());
    }

    /// The place of the next byte does not fit in 32 bits. The file is sparse,
    /// so it takes no room.
    #[test]
    fn a_partial_past_four_gigabytes_goes_on_at_its_end() {
        const LEN: u64 = (5 << 30) + 3;
        let (_dir, vault) = vault();
        let digest = digest_of(b"large");
        let path = vault.at(PARTIAL, &digest);
        let open = vault.open().expect("a vault");
        drop(open.partial(&digest).expect("a file"));
        #[cfg(windows)]
        {
            let made = std::process::Command::new("fsutil")
                .args(["sparse", "setflag"])
                .arg(path.components().collect::<PathBuf>())
                .output()
                .expect("fsutil runs");
            assert!(made.status.success(), "{made:?}");
        }
        let file = OpenOptions::new().write(true).open(&path).expect("there");
        file.set_len(LEN).expect("longer");
        drop(file);

        let mut partial = open.partial(&digest).expect("the same file");
        assert_eq!(partial.len(), LEN);
        partial.append(b"tail").expect("written");
        assert_eq!((partial.len(), vault.started(&digest)), (LEN + 4, LEN + 4));
        drop(partial);
        let mut file = File::open(&path).expect("there");
        file.seek(SeekFrom::Start(LEN - 1)).expect("reachable");
        let mut end = Vec::new();
        file.read_to_end(&mut end).expect("readable");
        assert_eq!(end, b"\0tail");
    }

    #[test]
    fn a_restart_leaves_nothing_behind() {
        let (_dir, vault) = vault();
        let digest = digest_of(b"new");
        let open = vault.open().expect("a vault");
        let mut partial = open.partial(&digest).expect("a file");
        partial.append(b"something longer").expect("written");
        partial.restart().expect("emptied");
        assert!(partial.is_empty());
        partial.append(b"new").expect("written");
        assert_eq!(hash(&mut partial), Some(digest));
    }

    #[test]
    fn keeping_a_file_replaces_a_bad_one() {
        let (_dir, vault) = vault();
        let digest = digest_of(b"good");
        let open = vault.open().expect("a vault");
        let object = vault.at(OBJECTS, &digest);
        fs::write(&object, b"evil").expect("written");
        let mut partial = open.partial(&digest).expect("a file");
        partial.append(b"good").expect("written");
        open.keep(partial, &digest).expect("kept");
        assert_eq!(fs::read(&object).expect("there"), b"good");
    }

    #[test]
    fn hashing_stops_when_asked() {
        let (_dir, vault) = vault();
        let open = vault.open().expect("a vault");
        let mut partial = open.partial(&digest_of(b"x")).expect("a file");
        partial.append(b"x").expect("written");
        let (stop, read) = (AtomicBool::new(true), AtomicU64::new(0));
        assert_eq!(partial.digest(&stop, &read), Ok(None));
        assert_eq!(read.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn one_writer_at_a_time() {
        let (_dir, vault) = vault();
        let first = vault.open().expect("a vault");
        assert_eq!(vault.open().err(), Some(VaultError::InUse));
        drop(first);
        assert!(vault.open().is_ok());
    }

    #[test]
    fn discarding_takes_the_unfinished_ones_only() {
        let (_dir, vault) = vault();
        let (done, half) = (digest_of(b"done"), digest_of(b"half"));
        let open = vault.open().expect("a vault");
        let mut partial = open.partial(&done).expect("a file");
        partial.append(b"done").expect("written");
        open.keep(partial, &done).expect("kept");
        let mut partial = open.partial(&half).expect("a file");
        partial.append(b"ha").expect("written");
        drop(partial);
        open.discard_partials().expect("discarded");
        assert_eq!(vault.started(&half), 0);
        assert!(vault.has(&done, 4));
    }

    #[test]
    fn a_folder_that_is_a_link_is_refused_and_not_written_through() {
        for linked in ["launcher", "launcher/season", "launcher/season/partial"] {
            let (dir, vault) = vault();
            let elsewhere = dir.path().join("elsewhere");
            fs::create_dir(&elsewhere).expect("a folder");
            let at = dir.path().join(linked);
            fs::create_dir_all(at.parent().expect("a parent")).expect("folders");
            link_folder(&elsewhere, &at);
            assert_eq!(vault.open().err(), Some(VaultError::Linked), "{linked}");
            let mut inside = fs::read_dir(&elsewhere).expect("there");
            assert!(inside.next().is_none(), "{linked}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_cannot_be_swapped_while_the_vault_is_open() {
        let (dir, vault) = vault();
        let open = vault.open().expect("a vault");
        for folder in ["launcher", "launcher/season", "launcher/season/objects"] {
            let from = dir.path().join(folder);
            assert!(fs::rename(&from, dir.path().join("moved")).is_err());
        }
        drop(open);
        let from = dir.path().join("launcher/season/objects");
        assert!(fs::rename(from, dir.path().join("moved")).is_ok());
    }

    #[test]
    fn a_partial_with_a_second_name_is_not_written_into() {
        let (dir, vault) = vault();
        let digest = digest_of(b"x");
        let other = dir.path().join("other");
        fs::write(&other, b"the player's own").expect("written");
        let open = vault.open().expect("a vault");
        fs::hard_link(&other, vault.at(PARTIAL, &digest)).expect("a link");
        let mut partial = open.partial(&digest).expect("a new file");
        assert!(partial.is_empty());
        partial.append(b"x").expect("written");
        assert_eq!(fs::read(&other).expect("there"), b"the player's own");
    }

    #[cfg(unix)]
    #[test]
    fn a_partial_or_object_that_is_a_link_is_not_followed() {
        let (dir, vault) = vault();
        let digest = digest_of(b"x");
        let other = dir.path().join("other");
        fs::write(&other, b"x").expect("written");
        let open = vault.open().expect("a vault");
        for folder in [PARTIAL, OBJECTS] {
            std::os::unix::fs::symlink(&other, vault.at(folder, &digest)).expect("a link");
        }
        assert!(!vault.has(&digest, 1) && vault.started(&digest) == 0);
        assert!(open.object(&digest, 1).expect("readable").is_none());
        let mut partial = open.partial(&digest).expect("a new file");
        partial.append(b"yy").expect("written");
        assert_eq!(fs::read(&other).expect("there"), b"x");
    }

    #[test]
    fn a_folder_in_the_way_is_an_error_and_not_removed() {
        let (_dir, vault) = vault();
        let digest = digest_of(b"x");
        let open = vault.open().expect("a vault");
        let at = vault.at(OBJECTS, &digest);
        fs::create_dir(&at).expect("a folder");
        fs::write(at.join("kept"), b"").expect("written");
        assert!(open.object(&digest, 1).expect("readable").is_none());
        let mut partial = open.partial(&digest).expect("a file");
        partial.append(b"x").expect("written");
        assert_eq!(open.keep(partial, &digest), Err(VaultError::Failed));
        assert!(at.join("kept").exists());
        assert_eq!(vault.started(&digest), 1);
    }

    #[test]
    fn a_small_file_changes_in_one_step_or_not_at_all() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("record");
        Pending::write(&path, b"old")
            .and_then(Pending::commit)
            .expect("written");
        let pending = Pending::write(&path, b"new").expect("prepared");
        assert_eq!(fs::read(&path).expect("there"), b"old");
        drop(pending);
        assert_eq!(fs::read_dir(dir.path()).expect("there").count(), 1);
        Pending::write(&path, b"new")
            .and_then(Pending::commit)
            .expect("written");
        assert_eq!(fs::read(&path).expect("there"), b"new");
        assert_eq!(fs::read_dir(dir.path()).expect("there").count(), 1);
    }

    #[test]
    fn a_full_drive_is_told_apart() {
        for kind in [ErrorKind::StorageFull, ErrorKind::QuotaExceeded] {
            assert_eq!(VaultError::from(io::Error::from(kind)), VaultError::Full);
        }
        let denied = io::Error::from(ErrorKind::PermissionDenied);
        assert_eq!(VaultError::from(denied), VaultError::Failed);
    }
}
