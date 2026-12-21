//! Folders the launcher writes into inside an install, refused when one is a
//! link.
//!
//! The install root and its trees are proved plain folders by
//! [`super::owner`]. The folders inside them that the launcher writes into
//! (`Maps`, `System` and the other game folders, the kept folder, the
//! download cache) are looked at here, each without following it: a
//! symbolic link or, on Windows, a junction is refused, so nothing is
//! written, moved or deleted through one into a folder outside the
//! install. Rust reports both as links (on Windows every name-surrogate
//! reparse point); a cloud placeholder, such as a OneDrive folder, is not
//! one and is used as a folder.
//!
//! Each folder is looked at right before it is used. One swapped for a link
//! in that moment is not caught: no portable call writes relative to a
//! folder handle held open.

use std::fs;
use std::io;
use std::path::{Component, Path};

/// What is at a path, looked at without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A plain folder.
    Folder,
    /// Nothing.
    Missing,
    /// A symbolic link or, on Windows, a junction.
    Link,
    /// Anything else: a file.
    File,
}

/// What is at `path` ([`Kind`]): the one look every "is this a plain
/// folder" check of the launcher makes, each in its own words.
///
/// # Errors
///
/// When it can't be looked at (not when nothing is there).
pub(crate) fn kind(path: &Path) -> io::Result<Kind> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(Kind::Folder),
        Ok(meta) if meta.file_type().is_symlink() => Ok(Kind::Link),
        Ok(_) => Ok(Kind::File),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Kind::Missing),
        Err(e) => Err(e),
    }
}

/// Refuse `dir` when it is a link or not a folder; `Ok(false)` when nothing
/// is there.
///
/// # Errors
///
/// A link or a file at `dir`, or one that can't be looked at.
pub fn plain_folder(dir: &Path) -> io::Result<bool> {
    match kind(dir)? {
        Kind::Folder => Ok(true),
        Kind::Missing => Ok(false),
        Kind::Link => Err(io::Error::other(format!(
            "{} is a link or junction, which the launcher does not write through",
            dir.display()
        ))),
        Kind::File => Err(io::Error::other(format!(
            "{} is a file where a folder belongs",
            dir.display()
        ))),
    }
}

/// Refuse when `base` or any folder from it down to `dir` is a link or not a
/// folder ([`plain_folder`]). Folders not there yet are fine: they are made
/// as plain folders. `dir` must be `base` or below it, by plain names only.
///
/// # Errors
///
/// The first folder on the way that is a link or a file, or can't be looked
/// at; `dir` not below `base`.
pub fn plain_below(base: &Path, dir: &Path) -> io::Result<()> {
    let relative = dir.strip_prefix(base).map_err(|_| {
        io::Error::other(format!(
            "{} is not inside {}",
            dir.display(),
            base.display()
        ))
    })?;
    if !plain_folder(base)? {
        return Ok(());
    }
    let mut at = base.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(io::Error::other(format!(
                "{} is not inside {}",
                dir.display(),
                base.display()
            )));
        };
        at.push(name);
        if !plain_folder(&at)? {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_folders_and_missing_ones_pass() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir_all(game.join("Maps")).unwrap();
        assert!(plain_folder(&game.join("Maps")).unwrap());
        assert!(!plain_folder(&game.join("Music")).unwrap());
        plain_below(&game, &game.join("Maps")).unwrap();
        plain_below(&game, &game.join("Music/Sub")).unwrap();
        plain_below(&game, &game).unwrap();
    }

    #[test]
    fn a_file_where_a_folder_belongs_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("Maps"), b"x").unwrap();
        assert!(plain_folder(&game.join("Maps")).is_err());
        assert!(plain_below(&game, &game.join("Maps/Sub")).is_err());
    }

    #[test]
    fn a_path_outside_the_base_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir_all(&game).unwrap();
        assert!(plain_below(&game, dir.path()).is_err());
        assert!(plain_below(&game, &game.join("..").join("x")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_on_the_way_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("Sub")).unwrap();
        fs::create_dir_all(&game).unwrap();
        std::os::unix::fs::symlink(&elsewhere, game.join("Maps")).unwrap();
        let err = plain_below(&game, &game.join("Maps/Sub")).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(plain_folder(&game.join("Maps")).is_err());
    }
}
