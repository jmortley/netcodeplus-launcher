//! Moving a file without ever replacing a file at its destination.
//!
//! A plain rename replaces whatever file is at the destination, and looking
//! first does not help: a file can appear between the look and the move, and
//! on a drive that ignores case (or accents, or how a name is encoded) two
//! names that differ can be the same file. Only a move the file system itself
//! refuses to make over an existing name holds at the moment of the move.

use std::io;
use std::path::Path;

use tempfile::TempPath;

/// Move `from` to `to` with a move that can't replace anything: `Ok(false)`,
/// and nothing moved, when `to` is taken. It is `tempfile`'s no-clobber
/// persist applied to `from` without ever deleting it: on Windows one
/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` (any drive, FAT32 and
/// exFAT included; it resets the moved file's attributes to normal); on Linux
/// and macOS a rename with `NOREPLACE`, else a hard link and unlink (when
/// the unlink fails, the file is at both names). Where none of these works (a
/// drive without `NOREPLACE` and without hard links) it fails and both files
/// stay where they are: there is no look-then-move. For files only, not
/// folders: a folder has no hard link to fall back on.
pub(crate) fn move_to_free_name(from: &Path, to: &Path) -> io::Result<bool> {
    let mut path = TempPath::try_from_path(from)?;
    // `from` is not ours to delete when the move fails.
    path.disable_cleanup(true);
    match path.persist_noclobber(to) {
        Ok(()) => Ok(true),
        Err(e) => {
            // A failed move on Windows leaves `from` marked temporary; this
            // sets it back to normal (nothing on other systems). The path's
            // cleanup stays off either way.
            let _ = e.path.keep();
            if e.error.kind() == io::ErrorKind::AlreadyExists {
                Ok(false)
            } else {
                Err(e.error)
            }
        }
    }
}

/// [`move_to_free_name`], retried briefly while Windows holds the file
/// ([`super::commit::retrying`], about 1.5 s at most). A taken `to` is an
/// error of kind [`io::ErrorKind::AlreadyExists`] that names it, and is not
/// retried; nothing moved and both files are as they were.
pub(crate) fn move_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    if super::commit::retrying(|| move_to_free_name(from, to))? {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "there is already a file at {}, so both files were left as they are",
                to.display()
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_file_at_the_destination_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.dem");
        let to = dir.path().join("to.dem");
        fs::write(&from, b"moving").unwrap();
        fs::write(&to, b"already there").unwrap();

        assert!(!move_to_free_name(&from, &to).unwrap());
        let err = move_without_replacing(&from, &to).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        assert!(err.to_string().contains("to.dem"), "{err}");
        assert_eq!(fs::read(&from).unwrap(), b"moving");
        assert_eq!(fs::read(&to).unwrap(), b"already there");

        fs::remove_file(&to).unwrap();
        move_without_replacing(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(fs::read(&to).unwrap(), b"moving");
    }

    #[test]
    fn a_missing_source_is_an_error_that_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let to = dir.path().join("to.dem");
        assert!(move_without_replacing(&dir.path().join("gone.dem"), &to).is_err());
        assert!(!to.exists());
    }

    /// On a drive that ignores case, `été.dem` is the file `Été.dem`: the
    /// move must find it taken. Skipped where the drive tells the two names
    /// apart (most Linux file systems), as there they are two files.
    #[test]
    fn a_name_differing_only_in_accented_case_is_taken_where_the_drive_ignores_case() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Été.probe"), b"").unwrap();
        if !dir.path().join("été.probe").exists() {
            return;
        }
        let from = dir.path().join("moving.dem");
        let taken = dir.path().join("Été.dem");
        fs::write(&from, b"recorded later").unwrap();
        fs::write(&taken, b"recorded first").unwrap();

        let err = move_without_replacing(&from, &dir.path().join("été.dem")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!(fs::read(&from).unwrap(), b"recorded later");
        assert_eq!(fs::read(&taken).unwrap(), b"recorded first");
    }
}
