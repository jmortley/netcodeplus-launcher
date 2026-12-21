//! The folders of the launcher's install that an import writes into:
//! `System` and the pack folders (`Textures`, `Sounds`).
//!
//! Each one, and every folder from the game folder down to it, must be a
//! plain folder ([`crate::ut99::links`]): a link or, on Windows, a junction
//! there would carry the write into another folder, such as another UT99
//! install. They are looked at before anything is written and again right
//! before each step that writes into them. One swapped for a link in that
//! moment is not caught: no portable call writes relative to a folder
//! handle held open.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::read::find_in;
use super::ImportError;
use crate::ut99::boundary::Closed;
use crate::ut99::links;

/// The refusal for a folder that is a link or a file: the sentence names
/// it ([`links::plain_folder`]).
fn refused(e: &io::Error) -> ImportError {
    ImportError::Io(format!("{e}. Your settings files weren't changed."))
}

/// The folder `name` of the game folder `game`, as spelled on disk
/// (`game/<name>` when there is none yet), refused when it or a folder above
/// it up to `game` is a link or a file. Writes nothing.
///
/// # Errors
///
/// [`ImportError::Io`] naming the folder.
pub(crate) fn checked(game: &Path, name: &str) -> Result<PathBuf, ImportError> {
    let dir = find_in(game, name)
        .map_err(|e| ImportError::io(&e))?
        .unwrap_or_else(|| game.join(name));
    links::plain_below(game, &dir).map_err(|e| refused(&e))?;
    Ok(dir)
}

/// [`checked`], made as a plain folder when missing, and looked at again
/// once it is there.
///
/// # Errors
///
/// [`ImportError::Io`] naming the folder.
pub(crate) fn made(inside: &Closed<'_>, game: &Path, name: &str) -> Result<PathBuf, ImportError> {
    let dir = checked(game, name)?;
    let dest = inside.folder_at(&dir).map_err(|e| refused(&e))?;
    match fs::create_dir(dest.path()) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(ImportError::io(&e)),
    }
    links::plain_below(game, &dir).map_err(|e| refused(&e))?;
    Ok(dir)
}

/// The folders `dirs` (each `game` or below it) looked at again right
/// before one more file is changed in them: a link or a file there refuses,
/// with the bare sentence naming it. The caller says what was done before.
///
/// # Errors
///
/// The first folder on the way that is a link or a file.
pub(crate) fn still(game: &Path, dirs: &[&Path]) -> io::Result<()> {
    dirs.iter()
        .try_for_each(|dir| links::plain_below(game, dir))
}

/// File names as a sentence lists them: "A", "A and B", "A, B and C".
pub(crate) fn names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}
