//! From a package to files, and from files back to whether they are right.
//!
//! The signed list decides everything: an archive is only asked for what the
//! list names. All of its entries are looked at first, and anything the list
//! doesn't have, or has twice, or has with another size or as another kind of
//! thing, refuses the archive before a file is made. Then every file is written
//! new, below a folder this launcher just made ([`Setup`]), and hashed on the
//! way. Owners, times, permissions and everything else an archive says about a
//! file is left alone.
//!
//! Sizes are 64-bit throughout: a game's content is far over the 4 GiB that a
//! plain ZIP entry can say and the 8 GiB of a plain TAR one, so both come with
//! ZIP64 fields and PAX records.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use ncp_manifest::season::{ArchiveFormat, PackageFile, SeasonFile, SeasonPackage, Target};
use ncp_manifest::Sha256Digest;
use sha2::{Digest as _, Sha256};
use zip::result::ZipError;
use zip::ZipArchive;

use super::site::Setup;
use crate::vault::{is_reparse, open_to_read, VaultError};

/// How much is read, hashed and written at a time.
const CHUNK: usize = 1024 * 1024;
/// The most a TAR may have after its last file: tools fill up their last block.
const MAX_TAR_END: u64 = 1024 * 1024;

/// Why unpacking, or looking at what was unpacked, ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnpackError {
    /// The caller said so.
    Stopped,
    /// The archive is not what was signed.
    Package(&'static str),
    /// The drive. [`VaultError::Failed`] also stands for a read error.
    Disk(VaultError),
    /// The drive can't mark a file as a program, so no program on it can be
    /// started.
    NoPrograms,
}

impl From<VaultError> for UnpackError {
    fn from(error: VaultError) -> Self {
        Self::Disk(error)
    }
}

/// What to make of an error while reading an archive: the system's own errors
/// are the drive's, the rest are about what is in the archive.
fn bad(error: &io::Error, why: &'static str) -> UnpackError {
    if error.raw_os_error().is_some() {
        UnpackError::Disk(VaultError::Failed)
    } else {
        UnpackError::Package(why)
    }
}

fn bad_zip(error: &ZipError) -> UnpackError {
    const WHY: &str = "not a ZIP this launcher reads";
    match error {
        ZipError::Io(error) => bad(error, WHY),
        _ => UnpackError::Package(WHY),
    }
}

/// Called with the number of bytes after every piece. An error ends the work.
pub type Tick<'a> = &'a mut dyn FnMut(u64) -> Result<(), UnpackError>;

/// Put every file of `package` into `setup`, which must be new.
///
/// `archive` has to be the verified package. It is not trusted all the same.
///
/// # Errors
///
/// [`UnpackError`]. What was written so far is in `setup` then, and is no game.
pub fn unpack(
    mut archive: impl Read + Seek,
    target: Target,
    package: &SeasonPackage,
    setup: &mut Setup,
    tick: Tick<'_>,
) -> Result<(), UnpackError> {
    let mut buffer = vec![0; CHUNK];
    let mut write = |from: &mut dyn Read, file: &PackageFile| {
        write_one(from, file, target, setup, &mut buffer, tick)
    };
    match package.archive_format {
        ArchiveFormat::Zip => {
            let mut zip = ZipArchive::new(archive).map_err(|e| bad_zip(&e))?;
            for (at, file) in list_zip(&mut zip, target, package)? {
                let mut entry = zip.by_index(at).map_err(|e| bad_zip(&e))?;
                write(&mut entry, &package.files[file])?;
            }
        }
        ArchiveFormat::Tar => {
            let files = list_tar(&mut archive, target, package)?;
            rewind(&mut archive)?;
            let mut tar = tar::Archive::new(archive);
            let entries = tar.entries_with_seek().map_err(|e| bad(&e, BAD_TAR))?;
            for (entry, file) in entries.zip(files) {
                let mut entry = entry.map_err(|e| bad(&e, BAD_TAR))?;
                if let Some(file) = file {
                    write(&mut entry, &package.files[file])?;
                }
            }
        }
    }
    Ok(())
}

/// Put `from` into `setup` as `file`, which comes on top of the package.
///
/// # Errors
///
/// [`UnpackError`], also when it is another file.
pub fn add(
    mut from: impl Read,
    target: Target,
    file: &SeasonFile,
    setup: &mut Setup,
    tick: Tick<'_>,
) -> Result<(), UnpackError> {
    let file = PackageFile {
        path: file.path.clone(),
        content_sha256: file.sha256,
        unpacked_bytes: file.size_bytes,
    };
    let mut buffer = vec![0; CHUNK];
    write_one(&mut from, &file, target, setup, &mut buffer, tick)
}

fn rewind(archive: &mut impl Seek) -> Result<(), UnpackError> {
    archive
        .seek(SeekFrom::Start(0))
        .map(|_| ())
        .map_err(|_| VaultError::Failed.into())
}

/// Which file of the list an entry is, while the entries are gone through.
struct Matcher<'a> {
    root: &'static str,
    /// By path: the number in the list and the size.
    files: BTreeMap<&'a str, (usize, u64)>,
    /// Every folder a listed file is in, from the root on.
    folders: BTreeSet<&'a str>,
    seen: BTreeSet<Vec<u8>>,
    left: usize,
}

impl<'a> Matcher<'a> {
    fn new(target: Target, package: &'a SeasonPackage) -> Self {
        let mut files = BTreeMap::new();
        let mut folders = BTreeSet::new();
        for (number, file) in package.files.iter().enumerate() {
            let path = file.path.as_str();
            files.insert(path, (number, file.unpacked_bytes));
            folders.extend(path.match_indices('/').map(|(end, _)| &path[..end]));
        }
        Self {
            root: target.package_root(),
            left: files.len(),
            files,
            folders,
            seen: BTreeSet::new(),
        }
    }

    /// `name` without the package's folder: exactly the text of the list, byte
    /// for byte. So nothing has to be made of an absolute path, a `..`, a
    /// backslash or another spelling: they are simply not on the list.
    fn inside<'n>(&mut self, name: &'n [u8]) -> Result<Option<&'n str>, UnpackError> {
        const WHY: &str = "an entry is not in the signed list";
        if !self.seen.insert(name.to_vec()) {
            return Err(UnpackError::Package("an entry is there twice"));
        }
        let name = std::str::from_utf8(name).map_err(|_| UnpackError::Package(WHY))?;
        match name.strip_prefix(self.root) {
            Some("") => Ok(None),
            Some(rest) => rest
                .strip_prefix('/')
                .map(Some)
                .ok_or(UnpackError::Package(WHY)),
            None => Err(UnpackError::Package(WHY)),
        }
    }

    /// A plain file of that size: its number in the list.
    fn file(&mut self, name: &[u8], size: u64) -> Result<usize, UnpackError> {
        let listed = self
            .inside(name)?
            .and_then(|path| self.files.get(path).copied());
        match listed {
            Some((_, listed)) if listed != size => {
                Err(UnpackError::Package("an entry has another size"))
            }
            Some((number, _)) => {
                self.left -= 1;
                Ok(number)
            }
            None => Err(UnpackError::Package("an entry is not in the signed list")),
        }
    }

    /// A folder. Some tools list them. It is made with the first file in it, so
    /// it only has to be one that has files.
    fn folder(&mut self, name: &[u8]) -> Result<(), UnpackError> {
        let name = name.strip_suffix(b"/").unwrap_or(name);
        match self.inside(name)? {
            None => Ok(()),
            Some(path) if self.folders.contains(path) => Ok(()),
            Some(_) => Err(UnpackError::Package("a folder is not in the signed list")),
        }
    }

    fn end(&self) -> Result<(), UnpackError> {
        if self.left > 0 {
            return Err(UnpackError::Package("a file of the signed list is missing"));
        }
        Ok(())
    }
}

/// Look at every entry of a ZIP: which number is which file of the list.
fn list_zip<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    target: Target,
    package: &SeasonPackage,
) -> Result<Vec<(usize, usize)>, UnpackError> {
    /// The kind of file, in the upper half of what a ZIP says about one.
    const KIND: u32 = 0o170_000;
    const PLAIN: u32 = 0o100_000;
    const FOLDER: u32 = 0o040_000;
    /// The same in the lower half, for a folder and for a reparse point.
    const DOS_FOLDER: u32 = 0x10;
    const DOS_REPARSE: u32 = 0x400;

    // The list at the end is what counts. This checks that it has no name
    // twice, that every entry says the same about itself, that none overlap,
    // and that there is no entry the list leaves out.
    zip.validate_header_consistency().map_err(|e| bad_zip(&e))?;
    if zip.offset() != 0 {
        return Err(UnpackError::Package("something is in front of the ZIP"));
    }
    let mut matcher = Matcher::new(target, package);
    let mut files = Vec::with_capacity(package.files.len());
    for at in 0..zip.len() {
        let entry = zip.by_index_data(at).map_err(|e| bad_zip(&e))?;
        let attributes = entry.external_attributes();
        let kind = (attributes >> 16) & KIND;
        if entry.name_raw().ends_with(b"/") {
            if !matches!(kind, 0 | FOLDER) || attributes & DOS_REPARSE != 0 || entry.size() != 0 {
                return Err(UnpackError::Package("a folder is something else"));
            }
            matcher.folder(entry.name_raw())?;
            continue;
        }
        if !matches!(kind, 0 | PLAIN) || attributes & (DOS_FOLDER | DOS_REPARSE) != 0 {
            return Err(UnpackError::Package("an entry is not a plain file"));
        }
        if entry.encrypted() {
            return Err(UnpackError::Package("an entry is encrypted"));
        }
        files.push((at, matcher.file(entry.name_raw(), entry.size())?));
    }
    matcher.end()?;
    Ok(files)
}

const BAD_TAR: &str = "not a TAR this launcher reads";

/// Look at every entry of a TAR: which file of the list each one is, and `None`
/// for a folder.
fn list_tar(
    archive: &mut (impl Read + Seek),
    target: Target,
    package: &SeasonPackage,
) -> Result<Vec<Option<usize>>, UnpackError> {
    let bad_tar = |e: io::Error| bad(&e, BAD_TAR);
    let mut matcher = Matcher::new(target, package);
    let mut files = Vec::with_capacity(package.files.len());
    let mut end = 0;
    {
        let mut tar = tar::Archive::new(&mut *archive);
        for entry in tar.entries_with_seek().map_err(bad_tar)? {
            let mut entry = entry.map_err(bad_tar)?;
            if let Some(records) = entry.pax_extensions().map_err(bad_tar)? {
                for record in records {
                    let record = record.map_err(bad_tar)?;
                    // The reader uses `path` and `size`. The times and owners
                    // are ignored like the header's. Anything else could mean
                    // that the entry is more than it looks like.
                    if !matches!(
                        record.key_bytes(),
                        b"path"
                            | b"size"
                            | b"mtime"
                            | b"atime"
                            | b"ctime"
                            | b"uid"
                            | b"gid"
                            | b"uname"
                            | b"gname"
                    ) {
                        return Err(UnpackError::Package("an entry has an unknown record"));
                    }
                }
            }
            let kind = entry.header().entry_type();
            let size = entry.size();
            files.push(if kind.is_dir() {
                if size != 0 {
                    return Err(UnpackError::Package("a folder is something else"));
                }
                matcher.folder(&entry.path_bytes())?;
                None
            } else if kind.is_file() {
                Some(matcher.file(&entry.path_bytes(), size)?)
            } else {
                // Links, devices, sparse files and records for all that follow.
                return Err(UnpackError::Package("an entry is not a plain file"));
            });
            end = size
                .checked_next_multiple_of(512)
                .and_then(|size| entry.raw_file_position().checked_add(size))
                .ok_or(UnpackError::Package(BAD_TAR))?;
        }
    }
    matcher.end()?;

    // Readers stop at the first empty block. Nothing may hide behind it.
    archive
        .seek(SeekFrom::Start(end))
        .map_err(|_| VaultError::Failed)?;
    let mut rest = Vec::new();
    archive
        .take(MAX_TAR_END + 1)
        .read_to_end(&mut rest)
        .map_err(|_| VaultError::Failed)?;
    if rest.len() as u64 > MAX_TAR_END || rest.iter().any(|byte| *byte != 0) {
        return Err(UnpackError::Package("something is behind the last file"));
    }
    Ok(files)
}

/// Copy one file out of an archive, and see that it is the one that was signed.
fn write_one(
    from: &mut dyn Read,
    file: &PackageFile,
    target: Target,
    setup: &mut Setup,
    buffer: &mut [u8],
    tick: Tick<'_>,
) -> Result<(), UnpackError> {
    const WRONG: UnpackError = UnpackError::Package("a file is not the one that was signed");
    let mut to = setup.create(&file.path)?;
    let mut hasher = Sha256::new();
    let mut left = file.unpacked_bytes;
    loop {
        let read = match from.read(buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            // A ZIP's own checksum, or an archive that ends in the middle.
            Err(e) => return Err(bad(&e, "a file can't be read from the package")),
        };
        // Before it is written: no archive gets to write more than was signed.
        left = left.checked_sub(read as u64).ok_or(WRONG)?;
        tick(read as u64)?;
        hasher.update(&buffer[..read]);
        to.write_all(&buffer[..read]).map_err(VaultError::from)?;
    }
    let found = Sha256Digest::from_bytes(hasher.finalize().into());
    if left != 0 || found != file.content_sha256 {
        return Err(WRONG);
    }
    to.sync_all().map_err(VaultError::from)?;
    let program = target.programs().contains(&file.path.as_str());
    set_mode(&to, program)
}

/// Readable by everybody and writable by the player, as in the package; and for
/// the few files that need it, a program. Said by this program, never by the
/// archive. The folder they are all in is the player's alone.
fn set_mode(file: &fs::File, program: bool) -> Result<(), UnpackError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if program { 0o755 } else { 0o644 };
        // Some file systems of other operating systems have no such thing. What
        // counts is how it is afterwards.
        let _ = file.set_permissions(fs::Permissions::from_mode(mode));
        let now = file.metadata().map_err(VaultError::from)?.permissions();
        if program && now.mode() & 0o100 == 0 {
            return Err(UnpackError::NoPrograms);
        }
    }
    #[cfg(not(unix))]
    let _ = (file, program);
    Ok(())
}

/// What is in a folder, found without following a link.
#[derive(Debug, Default)]
pub(crate) struct Tree {
    /// Plain files with their length, by their path from the folder on, with
    /// `/` between folders.
    pub files: BTreeMap<String, u64>,
    /// Everything else that isn't a plain folder: links, and names that are no
    /// text.
    pub odd: Vec<PathBuf>,
}

/// Go through everything below `folder`.
pub(crate) fn walk(folder: &Path) -> Result<Tree, VaultError> {
    let mut tree = Tree::default();
    let mut waiting = vec![(folder.to_path_buf(), String::new())];
    while let Some((folder, before)) = waiting.pop() {
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            let Ok(name) = entry.file_name().into_string() else {
                tree.odd.push(path);
                continue;
            };
            let name = format!("{before}{name}");
            if is_reparse(&meta) || !(meta.is_dir() || meta.is_file()) {
                tree.odd.push(path);
            } else if meta.is_dir() {
                waiting.push((path, format!("{name}/")));
            } else {
                tree.files.insert(name, meta.len());
            }
        }
    }
    Ok(tree)
}

/// How an installation compares with the signed list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Examined {
    /// How many files are missing or not the ones that were signed.
    pub wrong: usize,
    /// How many other things are there.
    pub extra: usize,
}

/// Read every file of `package` back from `game` and compare it with the list.
/// `tick` is called with the size of everything, also of what isn't there.
///
/// On Linux it also makes the programs programs again, if somebody undid that.
///
/// # Errors
///
/// [`UnpackError`], but not for a wrong file.
pub fn examine(
    game: &Path,
    target: Target,
    package: &SeasonPackage,
    tick: Tick<'_>,
) -> Result<Examined, UnpackError> {
    let mut tree = walk(game)?;
    let mut wrong = 0;
    let mut buffer = vec![0; CHUNK];
    for listed in &package.files {
        let there = tree.files.remove(&listed.path);
        if there != Some(listed.unpacked_bytes) {
            tick(listed.unpacked_bytes)?;
            wrong += 1;
            continue;
        }
        let path = game.join(&listed.path);
        let mut file = match open_to_read(&path) {
            Ok(file) => file,
            // It has a second name somewhere, so it isn't the installation's.
            Err(VaultError::Linked) => {
                tick(listed.unpacked_bytes)?;
                wrong += 1;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let mut hasher = Sha256::new();
        loop {
            let read = file.read(&mut buffer).map_err(VaultError::from)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            tick(read as u64)?;
        }
        if Sha256Digest::from_bytes(hasher.finalize().into()) != listed.content_sha256 {
            wrong += 1;
        } else if target.programs().contains(&listed.path.as_str()) {
            set_mode(&file, true)?;
        }
    }
    Ok(Examined {
        wrong,
        extra: tree.files.len() + tree.odd.len(),
    })
}
