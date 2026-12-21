//! Putting staged bytes in place inside the boundary, and what becomes of
//! the file they replace.
//!
//! Bytes that go into the live game folder are written and checked first,
//! outside [`super::boundary`], into a temporary file of the launcher's in
//! the folder they go to ([`finish`] flushes it to disk and closes it). The
//! commit then runs inside the boundary and takes its guard and a place
//! made by that guard ([`Dest`]: a relative path checked by name and for
//! links when the guard made it), never a bare path. What happens
//! to a file already at the name is the caller's policy, one function each:
//!
//! - [`place_new`]: the name must be free; a move that never replaces.
//! - [`replace_atomic`]: one rename over the file, so the file is never
//!   absent, not even for an instant. For the settings ini files: a crash
//!   leaves the old file or the new one, never none.
//! - [`replace_if`]: [`replace_atomic`] only over the exact bytes the caller
//!   read (or only where nothing is), looked at again right before every
//!   try of the rename: a file saved meanwhile is never written over, not
//!   even by a retry.
//! - [`remove_if`]: a deletion of a file the caller has a copy of, made
//!   only while it still holds those bytes, looked at again the same way.
//! - [`replace_keeping`]: the old file is moved away first by the caller's
//!   `keep` (the player's file into the kept folder), the new one placed
//!   with a move that never replaces, and the old one put back when that
//!   fails.
//! - [`replace_set`]: several files that only work together (the runtime
//!   DLLs): each old one is moved aside beside itself under a name of the
//!   launcher's, each new one placed with a move that never replaces; a
//!   failure puts every old one back, and the old ones are deleted only once
//!   the last new one is in, so no mixed set is ever left.
//!
//! Every move here is retried briefly while Windows holds the file
//! ([`retrying`]).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::{NamedTempFile, TempPath};

use super::boundary::{Closed, Dest};
use super::no_replace::move_to_free_name;
use crate::fs_util::is_transient_lock;

/// The waits between tries of a move Windows refuses for a moment (File
/// Explorer showing the folder, an antivirus scan, a sync client, the game
/// still closing): about 1.5 s at most.
const BACKOFFS_MS: [u64; 5] = [50, 100, 200, 400, 800];

/// Run `op`, again after each of [`BACKOFFS_MS`] while it fails with a
/// transient lock. Any other failure is returned at once.
pub(crate) fn retrying<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempt = op();
    for delay in BACKOFFS_MS {
        match &attempt {
            Err(e) if is_transient_lock(e) => {
                std::thread::sleep(Duration::from_millis(delay));
                attempt = op();
            }
            _ => break,
        }
    }
    attempt
}

/// A plain rename (it replaces a file at `to`), [`retrying`].
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    retrying(|| fs::rename(from, to))
}

/// Flush a temporary file to disk and close it (Windows refuses to move an
/// open file). The returned path still deletes the file when dropped.
pub(crate) fn finish(mut tmp: NamedTempFile) -> io::Result<TempPath> {
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    Ok(tmp.into_temp_path())
}

/// Move `tmp` to `target` unless something is there already (an error of
/// kind [`io::ErrorKind::AlreadyExists`] then), [`retrying`]. The temporary
/// file is deleted when the move fails. For trees not in use and the
/// launcher's own files; in the live game folder use [`place_new`].
pub(crate) fn persist_new(tmp: TempPath, target: &Path) -> io::Result<()> {
    let mut tmp = Some(tmp);
    retrying(|| match tmp.take() {
        Some(t) => t.persist_noclobber(target).map_err(|e| {
            let error = e.error;
            tmp = Some(e.path);
            error
        }),
        None => Err(io::Error::other("the temporary file is gone")),
    })
}

/// Move `tmp` to `target`, replacing any file there in one step,
/// [`retrying`]. The temporary file is deleted when the move fails. For
/// trees not in use and the launcher's own files; in the live game folder
/// use [`replace_atomic`].
pub(crate) fn persist_over(tmp: TempPath, target: &Path) -> io::Result<()> {
    let mut tmp = Some(tmp);
    retrying(|| match tmp.take() {
        Some(t) => t.persist(target).map_err(|e| {
            let error = e.error;
            tmp = Some(e.path);
            error
        }),
        None => Err(io::Error::other("the temporary file is gone")),
    })
}

/// Refuse `target` unless nothing is there or a regular file: a folder, a
/// link or junction (even one to a file) or anything else at a name the
/// launcher replaces is never moved, renamed over or deleted.
///
/// # Errors
///
/// Of kind [`io::ErrorKind::InvalidInput`] for anything but a regular file;
/// the look's own error when it can't be made.
fn file_or_free(target: &Path) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_file() => Ok(()),
        Ok(_) => Err(not_a_file(target)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The error for a name held by something that is not a regular file.
fn not_a_file(target: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "{} is not a normal file, so the launcher left it alone",
            target.display()
        ),
    )
}

/// Policy "new": put the staged `tmp` at `dest`, which must be free.
/// Anything there (a file under any spelling the drive treats as the same,
/// a folder, a link) stays, and the error is of kind
/// [`io::ErrorKind::AlreadyExists`].
///
/// A bare path is not a place:
///
/// ```compile_fail,E0308
/// use std::path::Path;
/// use ncp_host::ut99::boundary::{with_closed_owned_game, Ownership, SlotHeld};
/// use ncp_host::ut99::commit;
/// struct Slot;
/// impl SlotHeld for Slot {}
/// let probe = |_: &Path| false;
/// let tmp = tempfile::NamedTempFile::new().unwrap().into_temp_path();
/// let _ = with_closed_owned_game(Path::new("/a"), &Slot, &probe, Ownership::Installed, |a| {
///     commit::place_new(a, tmp, Path::new("/b/game/System/User.ini"))
/// });
/// ```
///
/// # Errors
///
/// The move's error; the temporary file is deleted.
pub fn place_new<'a>(_inside: &Closed<'a>, tmp: TempPath, dest: &Dest<'a>) -> io::Result<()> {
    persist_new(tmp, dest.path())
}

/// Policy "atomic": put the staged `tmp` at `dest` in one rename over the
/// file there, so the file is never absent. For files the game can't do
/// without for an instant (its settings), whose backups the caller makes.
/// Only a regular file is replaced ([`file_or_free`]).
///
/// # Errors
///
/// A folder, link or anything else than a file at `dest`, or the move's
/// error; the thing at `dest` is as it was and the temporary file is
/// deleted.
pub fn replace_atomic<'a>(_inside: &Closed<'a>, tmp: TempPath, dest: &Dest<'a>) -> io::Result<()> {
    file_or_free(dest.path())?;
    persist_over(tmp, dest.path())
}

/// The error [`replace_if`] stops with when the file at its place no longer
/// holds the bytes it was to replace: it is left as it is.
#[derive(Debug)]
pub struct Changed {
    path: PathBuf,
}

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} changed while the launcher was writing it, so it was left as it is",
            self.path.display()
        )
    }
}

impl std::error::Error for Changed {}

/// Whether `e` is the error of [`replace_if`] for a file that changed.
#[must_use]
pub fn is_changed(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Changed>())
}

/// Policy "only over what was read": put the staged `tmp` at `dest` only
/// while the file there holds exactly `expected`, in one rename over it
/// ([`replace_atomic`]). Right before every try of the rename, the first
/// and each one after a transient lock ([`retrying`]), the file is read and
/// compared again, so bytes saved while a try waited are never replaced.
/// With `expected` `None` the file must still be absent: the new one is
/// placed with a move that never replaces ([`place_new`]).
///
/// # Errors
///
/// [`Changed`] (see [`is_changed`]) when the file there holds other bytes
/// or is gone; of kind [`io::ErrorKind::AlreadyExists`] when `expected` is
/// `None` and something is there; anything but a regular file there, or
/// the move's error. The thing at `dest` is as it was and the temporary
/// file is deleted.
pub fn replace_if<'a>(
    inside: &Closed<'a>,
    tmp: TempPath,
    dest: &Dest<'a>,
    expected: Option<&[u8]>,
) -> io::Result<()> {
    replace_if_with(inside, tmp, dest, expected, &mut |from, to| {
        fs::rename(from, to)
    })
}

/// [`replace_if`] with each try of the rename made by `rename`. Tests fail
/// a try here.
pub(crate) fn replace_if_with<'a>(
    _inside: &Closed<'a>,
    tmp: TempPath,
    dest: &Dest<'a>,
    expected: Option<&[u8]>,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let target = dest.path();
    let Some(expected) = expected else {
        return persist_new(tmp, target);
    };
    let moved = retrying(|| {
        still_holds(target, expected)?;
        rename(&tmp, target)
    });
    // Once moved the temporary file is gone from its name; only a failed
    // one is deleted.
    moved.map(|()| {
        let _ = tmp.keep();
    })
}

/// `Ok` when the regular file at `target` holds exactly `expected`;
/// [`Changed`] when it holds other bytes or is gone, the not-a-file error
/// for anything but a regular file, or the read's error (a transient lock
/// among them, which [`retrying`] tries again).
fn still_holds(target: &Path, expected: &[u8]) -> io::Result<()> {
    let changed = || {
        io::Error::other(Changed {
            path: target.to_path_buf(),
        })
    };
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => return Err(not_a_file(target)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(changed()),
        Err(e) => return Err(e),
    }
    if fs::read(target)? != expected {
        return Err(changed());
    }
    Ok(())
}

/// Delete the file at `dest` only while it holds exactly `expected`: the
/// file is read and compared again right before every try of the deletion,
/// the first and each one after a transient lock ([`retrying`]), so bytes
/// saved meanwhile are never deleted. For a file whose bytes the caller
/// has a copy of.
///
/// # Errors
///
/// [`Changed`] (see [`is_changed`]) when the file holds other bytes or is
/// gone; anything but a regular file there, or the deletion's error. The
/// thing at `dest` is as it was.
pub fn remove_if<'a>(inside: &Closed<'a>, dest: &Dest<'a>, expected: &[u8]) -> io::Result<()> {
    remove_if_with(inside, dest, expected, &mut |path| fs::remove_file(path))
}

/// [`remove_if`] with each try of the deletion made by `remove`. Tests fail
/// a try here.
pub(crate) fn remove_if_with<'a>(
    _inside: &Closed<'a>,
    dest: &Dest<'a>,
    expected: &[u8],
    remove: &mut dyn FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let target = dest.path();
    retrying(|| {
        still_holds(target, expected)?;
        remove(target)
    })
}

/// What [`replace_keeping`] did when it did not replace the file.
#[derive(Debug)]
pub(crate) enum NotReplaced {
    /// `keep` refused; nothing moved.
    Kept(String),
    /// The new file did not go in; the old one is back at its name.
    Back(io::Error),
    /// The new file did not go in and the old one could not go back: it is
    /// where `keep` put it.
    Stranded(PathBuf, io::Error),
}

/// Policy "kept": `keep` moves the file at `old` away and says where it went
/// (the player's file into the kept folder), then `place` puts the staged
/// `tmp` at `new` (the same file, perhaps spelled otherwise) with a move
/// that never replaces ([`persist_new`]; tests fail it). When that fails,
/// the old file is moved back to `old` with a move that never replaces.
/// Only a regular file at `old` is moved ([`file_or_free`]); anything else
/// refuses before `keep` runs.
///
/// # Errors
///
/// [`NotReplaced`]. The temporary file is deleted in every case.
pub(crate) fn replace_keeping<'a>(
    _inside: &Closed<'a>,
    tmp: TempPath,
    old: &Dest<'a>,
    new: &Dest<'a>,
    keep: impl FnOnce() -> Result<PathBuf, String>,
    place: impl FnOnce(TempPath, &Path) -> io::Result<()>,
) -> Result<(), NotReplaced> {
    file_or_free(old.path()).map_err(|e| NotReplaced::Kept(e.to_string()))?;
    let kept_at = keep().map_err(NotReplaced::Kept)?;
    match place(tmp, new.path()) {
        Ok(()) => Ok(()),
        Err(e) => match move_to_free_name(&kept_at, old.path()) {
            Ok(true) => Err(NotReplaced::Back(e)),
            Ok(false) | Err(_) => Err(NotReplaced::Stranded(kept_at, e)),
        },
    }
}

/// The mark between a file's own name and the random part of the name its
/// old copy has while [`replace_set`] runs.
pub const SET_ASIDE_MARK: &str = ".ncp-old-";

/// One file of a set for [`replace_set`]: its staged bytes and its place.
pub struct SetFile<'a> {
    /// The staged, checked bytes.
    pub tmp: TempPath,
    /// Where they go; a file there is the old one.
    pub dest: Dest<'a>,
}

/// Why [`replace_set`] did not put the set in. `left` names every old file
/// that could not be put back under its name, with where it is, and
/// `new_left` every new file still at its name; both empty when the old set
/// is whole again.
#[derive(Debug)]
pub struct SetNotPlaced {
    /// The move that failed.
    pub error: io::Error,
    /// Old files not back under their own name after the undo: (name, where).
    pub left: Vec<(PathBuf, PathBuf)>,
    /// New files that could not be taken out again: still at these names.
    pub new_left: Vec<PathBuf>,
}

/// Policy "aside until the set is in": put every file of `set` in, or none.
///
/// Before any move, every name is looked at: each must be free or a regular
/// file ([`file_or_free`]); a folder, a link or anything else at one refuses
/// the whole set with nothing moved.
///
/// For each file, in order: an old file at its name is moved aside beside it
/// as `<name>.ncp-old-<random>` (a move that never replaces), then the new
/// file is placed with a move that never replaces. When a move fails, every
/// file already placed is taken out again and its old file moved back, last
/// first, so the old set is whole; only then is the error returned. Once the
/// last new file is in, the old files are deleted. Every move, the undo's
/// included, is retried briefly while Windows holds the file ([`retrying`]).
///
/// # Errors
///
/// [`SetNotPlaced`]; every temporary file is deleted.
pub fn replace_set<'a>(_inside: &Closed<'a>, set: Vec<SetFile<'a>>) -> Result<(), SetNotPlaced> {
    let set = set
        .into_iter()
        .map(|f| (f.tmp, f.dest.into_path()))
        .collect();
    replace_set_with(set, &mut |_, from, to| move_to_free_name(from, to))
}

/// One move of [`replace_set`]: (step, from, to) -> moved, `false` when `to`
/// is taken. Tests fail a step here.
pub(crate) type SetMove<'a> = dyn FnMut(usize, &Path, &Path) -> io::Result<bool> + 'a;

/// [`replace_set`] with every move made by `step`, each one [`retrying`].
pub(crate) fn replace_set_with(
    set: Vec<(TempPath, PathBuf)>,
    step: &mut SetMove<'_>,
) -> Result<(), SetNotPlaced> {
    let step = &mut |k: usize, from: &Path, to: &Path| retrying(|| step(k, from, to));
    replace_set_moves(set, step)
}

fn replace_set_moves(
    set: Vec<(TempPath, PathBuf)>,
    step: &mut SetMove<'_>,
) -> Result<(), SetNotPlaced> {
    if let Some(error) = set
        .iter()
        .find_map(|(_, target)| file_or_free(target).err())
    {
        return Err(SetNotPlaced {
            error,
            left: Vec::new(),
            new_left: Vec::new(),
        });
    }
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::with_capacity(set.len());
    let mut k = 0;
    for (tmp, target) in set {
        let aside = match fs::symlink_metadata(&target) {
            // Something else got there since the look above: the moves
            // made are undone.
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(undo_set(done, not_a_file(&target), step, &mut k));
            }
            Ok(_) => match move_aside(&target, &mut k, step) {
                Ok(aside) => Some(aside),
                Err(error) => return Err(undo_set(done, error, step, &mut k)),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(undo_set(done, error, step, &mut k)),
        };
        k += 1;
        let placed = step(k, &tmp, &target).and_then(|moved| {
            if moved {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} showed up meanwhile", target.display()),
                ))
            }
        });
        // The temporary file is gone from its name once moved; only a
        // failed one is deleted.
        match placed {
            Ok(()) => {
                let _ = tmp.keep();
                done.push((target, aside));
            }
            Err(error) => {
                drop(tmp);
                let mut left = Vec::new();
                // Not placed: only its old file goes back.
                if let Some(aside) = aside {
                    if !put_back(&aside, &target, step, &mut k) {
                        left.push((target, aside));
                    }
                }
                let mut out = undo_set(done, error, step, &mut k);
                out.left.extend(left);
                return Err(out);
            }
        }
    }
    for aside in done.iter().filter_map(|(_, a)| a.as_deref()) {
        if let Err(e) = fs::remove_file(aside) {
            tracing::warn!(path = %aside.display(), error = %e, "couldn't delete an old file that was replaced");
        }
    }
    Ok(())
}

/// Move the file at `target` aside beside it under [`SET_ASIDE_MARK`] and a
/// free random name.
fn move_aside(target: &Path, k: &mut usize, step: &mut SetMove<'_>) -> io::Result<PathBuf> {
    let folder = target.parent().unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    for _ in 0..8 {
        let aside = folder.join(format!("{name}{SET_ASIDE_MARK}{}", random_part()));
        *k += 1;
        if step(*k, target, &aside)? {
            return Ok(aside);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free name beside {}", target.display()),
    ))
}

/// Sixteen hex digits that differ between calls; the moves that use the
/// name never replace, so a taken one only costs another try.
fn random_part() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "{:016x}",
        (u64::from(nanos) << 24) ^ (u64::from(std::process::id()) << 40) ^ n
    )
}

/// Move `aside` back to `target`, logging when it can't.
fn put_back(aside: &Path, target: &Path, step: &mut SetMove<'_>, k: &mut usize) -> bool {
    *k += 1;
    match step(*k, aside, target) {
        Ok(true) => true,
        Ok(false) => {
            tracing::warn!(path = %aside.display(), "an old file can't go back, its name is taken");
            false
        }
        Err(e) => {
            tracing::warn!(path = %aside.display(), error = %e, "an old file can't go back");
            false
        }
    }
}

/// Take out every placed file of `done`, last first, and put its old file
/// back; returns the error with what could not be put back.
fn undo_set(
    done: Vec<(PathBuf, Option<PathBuf>)>,
    error: io::Error,
    step: &mut SetMove<'_>,
    k: &mut usize,
) -> SetNotPlaced {
    let mut left = Vec::new();
    let mut new_left = Vec::new();
    for (target, aside) in done.into_iter().rev() {
        // The new file goes out under a name of ours first, so the old one
        // has a free name to go back to; it is ours, and deleted after.
        let out = match move_aside(&target, k, step) {
            Ok(out) => out,
            Err(e) => {
                tracing::warn!(path = %target.display(), error = %e, "a new file can't be taken out again");
                if let Some(aside) = aside {
                    left.push((target.clone(), aside));
                }
                new_left.push(target);
                continue;
            }
        };
        let _ = fs::remove_file(&out);
        if let Some(aside) = aside {
            if !put_back(&aside, &target, step, k) {
                left.push((target, aside));
            }
        }
    }
    SetNotPlaced {
        error,
        left,
        new_left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ut99::boundary::testing::guarded;

    fn staged(dir: &Path, bytes: &[u8]) -> TempPath {
        let mut tmp = NamedTempFile::new_in(dir).unwrap();
        tmp.write_all(bytes).unwrap();
        finish(tmp).unwrap()
    }

    #[test]
    fn retrying_gives_up_at_once_on_a_lasting_error() {
        let mut tries = 0;
        let got: io::Result<()> = retrying(|| {
            tries += 1;
            Err(io::ErrorKind::NotFound.into())
        });
        assert!(got.is_err());
        assert_eq!(tries, 1);
        let mut tries = 0;
        let got = retrying(|| {
            tries += 1;
            if tries < 3 {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(tries)
            }
        });
        assert_eq!(got.unwrap(), 3);
    }

    /// A root with `game/System`, and that folder.
    fn system(dir: &tempfile::TempDir) -> PathBuf {
        let system = dir.path().join("game").join("System");
        fs::create_dir_all(&system).unwrap();
        system
    }

    #[test]
    fn place_new_never_replaces_and_atomic_always_does() {
        let dir = tempfile::tempdir().unwrap();
        let system = system(&dir);
        let target = system.join("User.ini");
        fs::write(&target, b"mine").unwrap();
        guarded(dir.path(), |g| {
            let dest = g.file("System/User.ini").unwrap();
            let err = place_new(g, staged(&system, b"new"), &dest).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&target).unwrap(), b"mine");
            replace_atomic(g, staged(&system, b"new"), &dest).unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"new");
        });
        // No temporary file is left either way.
        assert_eq!(fs::read_dir(&system).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_place_through_a_linked_folder_is_never_made() {
        let dir = tempfile::tempdir().unwrap();
        let system = system(&dir);
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("game").join("Maps")).unwrap();
        guarded(dir.path(), |g| {
            assert!(g.file("Maps/CTF-Face.unr").is_err());
            assert!(g.file_at(&outside.path().join("CTF-Face.unr")).is_err());
        });
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&system).unwrap().count(), 0);
    }

    #[test]
    fn a_kept_file_goes_back_when_the_new_one_fails_to_go_in() {
        let dir = tempfile::tempdir().unwrap();
        let maps = dir.path().join("game").join("Maps");
        fs::create_dir_all(&maps).unwrap();
        let target = maps.join("CTF-Face.unr");
        let kept = dir.path().join("kept.unr");
        fs::write(&target, b"player's").unwrap();
        let got = guarded(dir.path(), |g| {
            let dest = g.file("Maps/CTF-Face.unr").unwrap();
            replace_keeping(
                g,
                staged(&maps, b"PG's"),
                &dest,
                &dest,
                || {
                    fs::rename(&target, &kept)
                        .map(|()| kept.clone())
                        .map_err(|e| e.to_string())
                },
                |_, _| Err(io::ErrorKind::PermissionDenied.into()),
            )
        });
        assert!(matches!(got, Err(NotReplaced::Back(_))), "{got:?}");
        assert_eq!(fs::read(&target).unwrap(), b"player's");
        assert!(!kept.exists());
    }

    fn runtime(dir: &Path) -> Vec<(TempPath, PathBuf)> {
        ["a.dll", "b.dll", "c.dll"]
            .iter()
            .map(|n| (staged(dir, format!("new {n}").as_bytes()), dir.join(n)))
            .collect()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_set_goes_in_whole_and_the_old_files_go_once_it_is_in() {
        let dir = tempfile::tempdir().unwrap();
        let system = system(&dir);
        fs::write(system.join("a.dll"), b"old a").unwrap();
        fs::write(system.join("c.dll"), b"old c").unwrap();
        guarded(dir.path(), |g| {
            let set = runtime(&system)
                .into_iter()
                .map(|(tmp, target)| SetFile {
                    tmp,
                    dest: g.file_at(&target).unwrap(),
                })
                .collect();
            replace_set(g, set)
        })
        .unwrap();
        assert_eq!(names(&system), ["a.dll", "b.dll", "c.dll"]);
        assert_eq!(fs::read(system.join("b.dll")).unwrap(), b"new b.dll");
        assert_eq!(fs::read(system.join("c.dll")).unwrap(), b"new c.dll");
    }

    #[test]
    fn a_failure_in_the_middle_leaves_the_old_set_whole() {
        for fail_at in 1..=6 {
            let dir = tempfile::tempdir().unwrap();
            for n in ["a.dll", "b.dll", "c.dll"] {
                fs::write(dir.path().join(n), format!("old {n}")).unwrap();
            }
            let set = runtime(dir.path());
            // A lasting failure, not a lock that clears.
            let mut step = |k: usize, from: &Path, to: &Path| {
                if k == fail_at {
                    Err(io::Error::other("held"))
                } else {
                    move_to_free_name(from, to)
                }
            };
            let err = replace_set_with(set, &mut step).unwrap_err();
            assert!(err.left.is_empty(), "step {fail_at}: {:?}", err.left);
            assert_eq!(
                names(dir.path()),
                ["a.dll", "b.dll", "c.dll"],
                "step {fail_at}"
            );
            for n in ["a.dll", "b.dll", "c.dll"] {
                assert_eq!(
                    fs::read(dir.path().join(n)).unwrap(),
                    format!("old {n}").as_bytes(),
                    "step {fail_at}"
                );
            }
        }
    }

    /// The three runtime DLLs into `dir`, `b.dll` there before only when
    /// `b_before`; placing `c.dll` fails for good, and taking the new
    /// `b.dll` out again in the undo fails with a lock `b_locks` times
    /// (`usize::MAX`: always). Returns the error.
    fn rollback_with_b_locked(dir: &Path, b_before: bool, b_locks: usize) -> SetNotPlaced {
        for n in ["a.dll", "c.dll"] {
            fs::write(dir.join(n), format!("old {n}")).unwrap();
        }
        if b_before {
            fs::write(dir.join("b.dll"), b"old b.dll").unwrap();
        }
        let set = runtime(dir);
        let (b, c) = (dir.join("b.dll"), dir.join("c.dll"));
        let mut b_out = 0;
        let mut locked = 0;
        let mut step = |_: usize, from: &Path, to: &Path| {
            let aside = |p: &Path| p.to_string_lossy().contains(SET_ASIDE_MARK);
            if to == c && !aside(from) {
                return Err(io::Error::other("disk full"));
            }
            if from == b && aside(to) {
                b_out += 1;
                // With an old b.dll the first such move is its own, forward.
                let undo = !b_before || b_out > 1;
                if undo && locked < b_locks {
                    locked += 1;
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
            }
            move_to_free_name(from, to)
        };
        replace_set_with(set, &mut step).unwrap_err()
    }

    #[test]
    fn a_lock_that_clears_during_the_undo_still_leaves_the_old_set_whole() {
        for b_before in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let err = rollback_with_b_locked(dir.path(), b_before, 1);
            assert!(err.left.is_empty(), "{b_before}: {:?}", err.left);
            assert!(err.new_left.is_empty(), "{b_before}: {:?}", err.new_left);
            let expected: &[&str] = if b_before {
                &["a.dll", "b.dll", "c.dll"]
            } else {
                &["a.dll", "c.dll"]
            };
            assert_eq!(names(dir.path()), expected, "{b_before}");
            for n in expected {
                assert_eq!(
                    fs::read(dir.path().join(n)).unwrap(),
                    format!("old {n}").as_bytes(),
                    "{b_before} {n}"
                );
            }
        }
    }

    #[test]
    fn a_new_file_the_undo_cannot_take_out_is_reported_with_or_without_an_old_one() {
        for b_before in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let b = dir.path().join("b.dll");
            let err = rollback_with_b_locked(dir.path(), b_before, usize::MAX);
            assert_eq!(err.new_left, std::slice::from_ref(&b), "{b_before}");
            assert_eq!(fs::read(&b).unwrap(), b"new b.dll", "{b_before}");
            if b_before {
                // The old one stays aside, named.
                assert_eq!(err.left.len(), 1, "{:?}", err.left);
                assert_eq!(err.left[0].0, b);
                assert_eq!(fs::read(&err.left[0].1).unwrap(), b"old b.dll");
            } else {
                assert!(err.left.is_empty(), "{:?}", err.left);
            }
            // The others are back as they were.
            for n in ["a.dll", "c.dll"] {
                assert_eq!(
                    fs::read(dir.path().join(n)).unwrap(),
                    format!("old {n}").as_bytes()
                );
            }
        }
    }

    /// `User.ini` in `system` holding `old`, and the new text staged beside
    /// it.
    fn conditional(system: &Path, old: &[u8]) -> (PathBuf, TempPath) {
        let target = system.join("User.ini");
        fs::write(&target, old).unwrap();
        (target, staged(system, b"new"))
    }

    #[test]
    fn a_file_saved_while_a_locked_rename_waits_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let system = system(&dir);
        let (target, tmp) = conditional(&system, b"old");
        let mut tries = 0;
        let err = guarded(dir.path(), |g| {
            let dest = g.file("System/User.ini").unwrap();
            replace_if_with(g, tmp, &dest, Some(b"old".as_slice()), &mut |from, to| {
                tries += 1;
                if tries == 1 {
                    // An editor holds the file, and saves it meanwhile.
                    fs::write(to, b"saved meanwhile")?;
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                fs::rename(from, to)
            })
        })
        .unwrap_err();
        assert!(is_changed(&err), "{err}");
        assert!(err.to_string().contains("User.ini"), "{err}");
        assert_eq!(tries, 1);
        assert_eq!(fs::read(&target).unwrap(), b"saved meanwhile");
        assert_eq!(names(&system), ["User.ini"]);
    }

    #[test]
    fn a_locked_rename_over_unchanged_bytes_goes_in_on_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let system = system(&dir);
        let (target, tmp) = conditional(&system, b"old");
        let mut tries = 0;
        guarded(dir.path(), |g| {
            let dest = g.file("System/User.ini").unwrap();
            replace_if_with(g, tmp, &dest, Some(b"old".as_slice()), &mut |from, to| {
                tries += 1;
                if tries == 1 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                fs::rename(from, to)
            })
        })
        .unwrap();
        assert_eq!(tries, 2);
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(names(&system), ["User.ini"]);
        // Other bytes before the first try: nothing is tried.
        let (_, tmp) = conditional(&system, b"theirs");
        let err = guarded(dir.path(), |g| {
            let dest = g.file("System/User.ini").unwrap();
            replace_if(g, tmp, &dest, Some(b"old".as_slice()))
        })
        .unwrap_err();
        assert!(is_changed(&err), "{err}");
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        // A file expected absent that is there is never replaced.
        let tmp = staged(&system, b"new");
        let err = guarded(dir.path(), |g| {
            let dest = g.file("System/User.ini").unwrap();
            replace_if(g, tmp, &dest, None)
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        assert_eq!(names(&system), ["User.ini"]);
    }

    /// The three runtime DLLs of a set into `system`, the second name held
    /// by `occupy`; the set is refused with nothing moved: the first and
    /// third old files keep their bytes, whatever holds the second name is
    /// as it was, and no aside or temporary file is left.
    fn second_name_taken(occupy: impl FnOnce(&Path), check: impl FnOnce(&Path)) {
        let dir = tempfile::tempdir().unwrap();
        let system = system(&dir);
        fs::write(system.join("a.dll"), b"old a").unwrap();
        fs::write(system.join("c.dll"), b"old c").unwrap();
        occupy(&system.join("b.dll"));
        let err = guarded(dir.path(), |g| {
            let set = runtime(&system)
                .into_iter()
                .map(|(tmp, target)| SetFile {
                    tmp,
                    dest: g.file_at(&target).unwrap(),
                })
                .collect();
            replace_set(g, set)
        })
        .unwrap_err();
        assert_eq!(
            err.error.kind(),
            io::ErrorKind::InvalidInput,
            "{}",
            err.error
        );
        assert!(err.left.is_empty());
        assert_eq!(names(&system), ["a.dll", "b.dll", "c.dll"]);
        assert_eq!(fs::read(system.join("a.dll")).unwrap(), b"old a");
        assert_eq!(fs::read(system.join("c.dll")).unwrap(), b"old c");
        check(&system.join("b.dll"));
    }

    #[test]
    fn a_folder_at_a_name_of_the_set_refuses_the_whole_set() {
        second_name_taken(
            |b| {
                fs::create_dir(b).unwrap();
                fs::write(b.join("inside.txt"), b"theirs").unwrap();
            },
            |b| {
                assert!(fs::symlink_metadata(b).unwrap().is_dir());
                assert_eq!(fs::read(b.join("inside.txt")).unwrap(), b"theirs");
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_a_name_of_the_set_refuses_the_whole_set() {
        let outside = tempfile::tempdir().unwrap();
        let theirs = outside.path().join("theirs.dll");
        fs::write(&theirs, b"theirs").unwrap();
        second_name_taken(
            |b| std::os::unix::fs::symlink(&theirs, b).unwrap(),
            |b| {
                assert_eq!(fs::read_link(b).unwrap(), theirs);
                assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
            },
        );
    }

    /// The atomic and the kept policies replace a regular file only.
    #[test]
    fn a_folder_or_link_is_never_replaced_or_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let system = system(&dir);
        fs::create_dir(system.join("User.ini")).unwrap();
        #[cfg(unix)]
        {
            let outside = dir.path().join("theirs.ini");
            fs::write(&outside, b"theirs").unwrap();
            std::os::unix::fs::symlink(&outside, system.join("Link.ini")).unwrap();
        }
        guarded(dir.path(), |g| {
            let mut names = vec!["User.ini"];
            if cfg!(unix) {
                names.push("Link.ini");
            }
            for name in names {
                let dest = g.file(&format!("System/{name}")).unwrap();
                let err = replace_atomic(g, staged(&system, b"new"), &dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{name}: {err}");
                let kept = replace_keeping(
                    g,
                    staged(&system, b"new"),
                    &dest,
                    &dest,
                    || panic!("kept {name} aside"),
                    |_, _| panic!("placed over {name}"),
                );
                assert!(
                    matches!(kept, Err(NotReplaced::Kept(_))),
                    "{name}: {kept:?}"
                );
            }
        });
        assert!(fs::symlink_metadata(system.join("User.ini"))
            .unwrap()
            .is_dir());
        #[cfg(unix)]
        assert_eq!(fs::read(dir.path().join("theirs.ini")).unwrap(), b"theirs");
        let mut left = names(&system);
        left.retain(|n| n != "User.ini" && n != "Link.ini");
        assert!(left.is_empty(), "{left:?}");
    }
}
