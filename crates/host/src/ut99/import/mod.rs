//! Bringing a player's settings over from another UT99 folder into the
//! launcher's own install.
//!
//! - [`read`]: the other folder's `User.ini`, `UnrealTournament.ini` and
//!   `InstaGibPlus.ini`, read as the game reads them. That folder is only
//!   ever read.
//! - [`policy`]: what may come over, compiled in.
//! - [`plan`]: the list the player sees: this install's value next to the
//!   old one, grouped, with what stays as it is and why.
//! - [`look`]: the picture look of the old renderer, carried into every
//!   renderer here.
//! - [`package`]: the check a crosshair or hit sound pack passes before it
//!   is copied.
//! - [`apply`]: writing exactly the rows the player saw, after a settings
//!   backup ([`crate::ut99::backup`]) when the player wants one.
//! - [`export`]: this install's settings files (saved passwords left out)
//!   and the packs they name, saved into one `.zip` file.
//! - [`unpack`]: such a file checked and unpacked into a folder of the
//!   launcher's own, which the import then reads like a picked folder.
//!
//! Every write happens in the launcher's own install only
//! ([`crate::ut99::owner::installed`] first), with the game closed and the
//! install slot held by the caller.

use std::io::{self, Write};
use std::path::Path;

use tempfile::{NamedTempFile, TempPath};
use thiserror::Error;

use crate::fs_util::annotate;
use crate::ut99::boundary::Closed;
use crate::ut99::no_replace::move_to_free_name;

pub mod apply;
mod dest;
pub mod export;
pub mod igplus;
pub mod look;
pub mod package;
pub mod plan;
pub mod policy;
pub mod read;
#[cfg(test)]
mod shim;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_apply;
#[cfg(test)]
mod tests_export;
#[cfg(test)]
mod tests_plan;
#[cfg(test)]
mod tests_wire;
pub mod unpack;

/// Why an import did nothing or stopped. Each message is the sentence the
/// tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ImportError {
    /// The install is not one the launcher can prove it made.
    #[error("{0}")]
    NotOurs(String),
    /// The other folder can't be used.
    #[error("{}", .0.sentence())]
    Folder(read::FolderError),
    /// Something changed since the list was shown.
    #[error("Your settings changed since this list was made. Look at the list again.")]
    Changed,
    /// Nothing ticked, or nothing to import.
    #[error("Your settings there already match this install. Nothing to import.")]
    Nothing,
    /// The only rows sent have a question with no answer.
    #[error("Answer the question under InstaGibPlus crosshair, then click Import again.")]
    Unanswered,
    /// The only rows sent were a declined question whose crosshairs stay as
    /// they are; the sentence says why.
    #[error("{0}")]
    Kept(String),
    /// The game is running.
    #[error("Close Unreal Tournament first. It saves its settings when it closes and would undo the import.")]
    GameRunning,
    /// This install's files can't be read.
    #[error("{0}")]
    Target(String),
    /// A read or write failed; the message names the file.
    #[error("{0}")]
    Io(String),
}

impl ImportError {
    fn io(e: &io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Write `bytes` to `target` through a temporary file in `dir`, flushed
/// and moved into place only where nothing is (an error of kind
/// [`io::ErrorKind::AlreadyExists`] when something is), and only while
/// `accepted` says PG's settings list is still the accepted one: asked as
/// the last thing before every try of the move ([`place_accepted`]).
pub(crate) fn write_file(
    inside: &Closed<'_>,
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    accepted: &dyn Fn() -> bool,
) -> io::Result<()> {
    write_file_with(inside, dir, target, bytes, accepted, &mut |_| Ok(()))
}

/// [`write_file`] with `before_move` run right before each try of the
/// move, after the check; its error fails that try. Tests hold the name
/// there.
pub(crate) fn write_file_with(
    inside: &Closed<'_>,
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    accepted: &dyn Fn() -> bool,
    before_move: &mut dyn FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let dest = inside
        .file_at(target)
        .map_err(|e| annotate(e, "place file", target))?;
    let tmp = staged_in(dir, bytes)?;
    place_accepted(tmp, dest.path(), accepted, before_move).map_err(|e| {
        if is_not_accepted(&e) {
            e
        } else {
            annotate(e, "place file", target)
        }
    })
}

/// The error a write stops with when PG's settings list the list was made
/// with is no longer the accepted one: nothing was moved.
#[derive(Debug)]
struct NotAccepted;

impl std::fmt::Display for NotAccepted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PG's settings list for this build changed while the import ran")
    }
}

impl std::error::Error for NotAccepted {}

/// `Ok` while `accepted` says yes; the [`NotAccepted`] error otherwise.
pub(crate) fn still_accepted(accepted: &dyn Fn() -> bool) -> io::Result<()> {
    if accepted() {
        Ok(())
    } else {
        Err(io::Error::other(NotAccepted))
    }
}

/// Whether `e` is the error of a list no longer accepted.
pub(crate) fn is_not_accepted(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<NotAccepted>())
}

/// Move the staged `tmp` to `target` with a move that never replaces
/// anything, tried again while Windows holds a name
/// ([`crate::ut99::commit::retrying`]); right before every try,
/// `accepted` must still say yes and then `before_move` runs. Something at
/// `target` is an error of kind [`io::ErrorKind::AlreadyExists`]. `tmp` is
/// deleted when nothing was moved.
pub(crate) fn place_accepted(
    tmp: TempPath,
    target: &Path,
    accepted: &dyn Fn() -> bool,
    before_move: &mut dyn FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let placed = crate::ut99::commit::retrying(|| {
        still_accepted(accepted)?;
        before_move(target)?;
        move_to_free_name(&tmp, target)
    })?;
    if !placed {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("there is already a file at {}", target.display()),
        ));
    }
    // Moved: the temporary file is gone from its name.
    let _ = tmp.keep();
    Ok(())
}

/// `bytes` in a temporary file in `dir`, flushed to disk and closed, ready
/// to be moved into place; deleted when dropped.
pub(crate) fn staged_in(dir: &Path, bytes: &[u8]) -> io::Result<TempPath> {
    let mut tmp =
        NamedTempFile::new_in(dir).map_err(|e| annotate(e, "create temporary file", dir))?;
    tmp.write_all(bytes)
        .map_err(|e| annotate(e, "write temporary file", tmp.path()))?;
    let path = tmp.path().to_path_buf();
    crate::ut99::commit::finish(tmp).map_err(|e| annotate(e, "sync temporary file", &path))
}
