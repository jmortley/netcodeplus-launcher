//! Downloaded files read through the handle their digest was checked on.
//!
//! A file checked by its path and then opened again by its path may be
//! another file by then: anything that can write the folder can put one
//! there in between. [`open`] computes the digest through one open handle
//! and hands that same handle back, at the start of the file, for the
//! caller to read from or to hold while it uses the file by path.
//!
//! On Windows the handle is opened sharing read access only, so while it is
//! open nobody can write to the file, rename it or delete it, and an open
//! that started before is refused. Elsewhere no portable call keeps another
//! process of the same user from writing into the file in place through a
//! handle of its own; there the check covers a file swapped by a rename or
//! a new file under the name, not a write into the same file while it is
//! read.

use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::Path;

use ncp_manifest::Sha256Digest;
use sha2::{Digest, Sha256};

/// Open the file at `path`, check its SHA-256 against `expected` through
/// that handle, and return the handle at the start of the file; the inner
/// error is the digest the file has instead.
///
/// # Errors
///
/// The file can't be opened (on Windows also while another handle has it
/// open for writing) or read.
pub fn open(path: &Path, expected: &Sha256Digest) -> io::Result<Result<File, Sha256Digest>> {
    checked(open_for_reading(path)?, expected)
}

/// [`open`], for a file that must be the one at `path` itself: a link or
/// junction there is refused and never read through. On Windows the handle
/// is opened on the name itself (`FILE_FLAG_OPEN_REPARSE_POINT`), so a link
/// put there after a look is the thing opened and refused; while the
/// handle is open nobody can write to, rename or delete the file at that
/// name. Elsewhere the name is looked at without following a
/// link right before it is opened; a link put there between that look and
/// the open is followed.
///
/// # Errors
///
/// As [`open`], and a link or junction at `path`.
pub fn open_no_follow(
    path: &Path,
    expected: &Sha256Digest,
) -> io::Result<Result<File, Sha256Digest>> {
    let linked = || {
        io::Error::other(format!(
            "{} is a link to a file somewhere else",
            path.display()
        ))
    };
    if super::links::kind(path)? == super::links::Kind::Link {
        return Err(linked());
    }
    let file = open_here(path)?;
    if file.metadata()?.file_type().is_symlink() {
        return Err(linked());
    }
    checked(file, expected)
}

/// The bytes of the plain file at `path` itself, read through one handle
/// opened as [`open_no_follow`] opens it: a link, junction or folder there
/// is refused. `Ok(None)` when nothing is at `path`.
///
/// # Errors
///
/// The file can't be opened or read, or `path` is not a plain file.
pub(crate) fn read_here(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let not_plain = || io::Error::other(format!("{} is not a plain file", path.display()));
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(meta) if !meta.file_type().is_file() => return Err(not_plain()),
        Ok(_) => {}
    }
    let mut file = open_here(path)?;
    // What the handle holds decides, not the look before it.
    if !file.metadata()?.file_type().is_file() {
        return Err(not_plain());
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut file, &mut bytes)?;
    Ok(Some(bytes))
}

/// Check the SHA-256 of `file` against `expected`, and return it at its
/// start; the inner error is the digest it has instead.
fn checked(mut file: File, expected: &Sha256Digest) -> io::Result<Result<File, Sha256Digest>> {
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    let actual = Sha256Digest::from_bytes(hasher.finalize().into());
    if actual != *expected {
        return Ok(Err(actual));
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(Ok(file))
}

/// Open the name `path` itself for reading, a link there included, letting
/// others only read it while the handle is open.
#[cfg(windows)]
fn open_here(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_SHARE_READ` from the Win32 file sharing flags.
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    /// `FILE_FLAG_OPEN_REPARSE_POINT` from the Win32 file flags.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Open `path` for reading (the look before it refused a link).
#[cfg(not(windows))]
fn open_here(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Open `path` for reading, on Windows letting others only read it while
/// the handle is open.
#[cfg(windows)]
fn open_for_reading(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_SHARE_READ` from the Win32 file sharing flags.
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

/// Open `path` for reading.
#[cfg(not(windows))]
fn open_for_reading(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn digest(bytes: &[u8]) -> Sha256Digest {
        Sha256Digest::from_bytes(Sha256::digest(bytes).into())
    }

    #[test]
    fn the_checked_handle_reads_the_checked_bytes_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.zip");
        std::fs::write(&path, b"signed bytes").unwrap();
        let mut file = open(&path, &digest(b"signed bytes")).unwrap().unwrap();
        let mut read = Vec::new();
        file.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"signed bytes");
    }

    #[test]
    fn another_digest_gives_no_handle_and_names_the_digest_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.zip");
        std::fs::write(&path, b"other bytes").unwrap();
        assert_eq!(
            open(&path, &digest(b"signed bytes")).unwrap().unwrap_err(),
            digest(b"other bytes")
        );
    }

    #[test]
    fn a_file_swapped_by_name_after_the_check_is_not_what_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.zip");
        std::fs::write(&path, b"signed bytes").unwrap();
        let mut file = open(&path, &digest(b"signed bytes")).unwrap().unwrap();
        // Another file put under the name: refused on Windows while the
        // handle is open; elsewhere it replaces the name, not the handle.
        let swap = dir.path().join("swap.zip");
        std::fs::write(&swap, b"something else").unwrap();
        let swapped = std::fs::rename(&swap, &path);
        assert_eq!(swapped.is_err(), cfg!(windows));
        let mut read = Vec::new();
        file.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"signed bytes");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_with_the_signed_bytes_behind_it_is_refused_unread() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.exe");
        std::fs::write(&target, b"signed bytes").unwrap();
        let path = dir.path().join("file.exe");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(open_no_follow(&path, &digest(b"signed bytes")).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"signed bytes").unwrap();
        assert!(open_no_follow(&path, &digest(b"signed bytes"))
            .unwrap()
            .is_ok());
    }
}
