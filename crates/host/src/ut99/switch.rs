//! Replacing the installed game tree with a newly built one.
//!
//! The launcher keeps up to three trees side by side under an install root it
//! owns, and a folder of the player's files it could not carry:
//!
//! - `<root>/game` ([`game_dir`]): the tree the game runs from.
//! - `<root>/game.new` ([`staging_dir`]): a freshly built, complete tree
//!   waiting to replace it.
//! - `<root>/game.old` ([`old_dir`]): the tree that was in use before the last
//!   [`switch`], kept so the player can go back ([`revert`]) while the new
//!   build is unproven, and deleted ([`discard_old`]) once it has run.
//! - `<root>/kept` ([`kept_dir`]): the player's files that could not be
//!   carried to their own path because the build moved into place has a file
//!   there (or a file where they need a folder, or the reverse). Nothing in
//!   this module ever deletes it; the player decides what to do with them.
//!
//! A tree is never deleted where it stands: it is renamed to
//! `<root>/game.retired` ([`retired_dir`]) first, so a tree that is only partly
//! deleted (the launcher killed, a file locked) never sits under a name the
//! launcher moves into place or goes back to. The next operation finishes
//! deleting it.
//!
//! The player's recordings (demos and screenshots: `Demos/`,
//! `System/Screenshots/` and every `.dem` file anywhere in the tree) are
//! never deleted (see [`is_recording`]); only a normal file counts, never a
//! link. They go with the tree that is put in use on every switch,
//! reinstall and going back, and before any tree is deleted they are moved
//! out of it into the game in use (into [`kept_dir`] when the game has a
//! file of that name). When that fails, the tree is not deleted.
//!
//! A link left in a tree that is to be deleted (a symbolic link or, on
//! Windows, a junction or any other reparse point) is never deleted or
//! followed: right before the tree is deleted it is moved, as the link
//! itself, into a folder of [`kept_dir`] of its own ([`delete_marked`]).
//! When one can't be moved, the tree is not deleted.
//!
//! No move of a file of the player's ever replaces a file: the move itself
//! refuses a name that is taken ([`move_entry`]), whatever the plan said.
//! Names are compared the way a drive that ignores case may ([`fold`]) when
//! the moves are planned, and a file that turns up at a destination after
//! that stops the operation: what it moved is put back (a tree that was to
//! be deleted is not), and both files stay.
//!
//! A tree is deleted only when the launcher can show it made it: a tree in
//! `game.old` by its [`BuildRecord`], a tree in `game.new` by its record or
//! by [`staging_mark`]. Anything else under those names stops the operation
//! before anything changes, and is left as it is.
//!
//! A switch moves the tree in use aside, moves the new one into place, then
//! carries the player's files (everything the old tree's [`BuildRecord`] does
//! not own) across by renaming them, so a multi-gigabyte `Cache` folder costs
//! nothing to keep. A file that can't go to its own path is moved into
//! `kept` instead, so after a switch the tree moved aside holds only its
//! build's files and the anti-cheat's (see [`is_anti_cheat`]), and deleting
//! it loses nothing of the player's. It is all or nothing: when a step fails,
//! every move made so far is undone and the trees are back where they were.
//! Only when undoing fails too is the game left without a tree at
//! `<root>/game`, and the error then says where everything is.
//!
//! Before the first tree moves, the whole plan (which way, every file to
//! carry, and whether a tree already in the way is moved to `game.retired`)
//! is written to a journal in the install root ([`journal_path`]), and it is
//! removed only once the trees are whole again, done or undone. The tree in
//! the way is deleted only after that, so until the operation is done it can
//! always be put back. When the launcher is killed or the machine loses power
//! in between, the journal is still there at the next start and [`recover`]
//! finishes or undoes the job from it. Until it has, [`switch`], [`revert`],
//! [`discard_old`] and [`discard_staged`] refuse to run, so a tree that still
//! holds some of the player's files is never deleted.
//!
//! A recorded file the game or the player rewrites
//! ([`crate::ut99::record::REWRITTEN_FILES`]) is the build's while its bytes
//! are as recorded and the player's once they differ: then it is carried like
//! the player's other settings, and the incoming build's own copy, still as
//! built, gives way to it (deleted right before the moves; it is the
//! launcher's file, and Verify does not compare it).
//!
//! A reinstall switches in a clean tree (its record says
//! [`BuildRecord::clean_install`]): of the player's files only the
//! recordings are carried into it, so the tree moved aside keeps every other
//! file of the player's. Going back from the clean tree carries its
//! recordings out of it and moves every other file of the player's in it
//! into a folder of [`kept_dir`] of its own (`<tag>-clean-reinstall-<n>`), so
//! the tree gone back to is as it was and the clean tree left at `game.new`
//! holds only its build. The journal and recovery are the same.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::fs_util::annotate;
use crate::ut99::boundary::{Closed, Refused};
use crate::ut99::commit;
use crate::ut99::links;
use crate::ut99::no_replace;
use crate::ut99::record::{is_launcher_marker, is_rewritten, BuildRecord, RECORD_FILE};
use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;

/// Folder names of the three trees under the install root.
const GAME: &str = "game";
const STAGING: &str = "game.new";
const OLD: &str = "game.old";
/// Folder name of the player's files kept aside, under the install root.
const KEPT: &str = "kept";
/// Folder name a tree is renamed to before it is deleted, under the install
/// root.
const RETIRED: &str = "game.retired";

/// Folder name, under the install root, the incoming build's own copies that
/// give way to the player's are moved to during an operation
/// ([`Plan::displaced`]); deleted once the operation is done.
const DISPLACED: &str = "game.displaced";

/// The note the launcher writes into the install root before it creates
/// [`DISPLACED`]: a random nonce, the same as in that folder's [`sentinel`].
/// Removed once the folder is deleted.
const DISPLACED_MARK: &str = "game.displaced.made-by-the-launcher";

/// The note the launcher writes into the install root each time a switch
/// sets the tree in use aside as `game.old`: when (seconds since 1970, UTC)
/// and a random nonce. A player agrees to replace the previous build by
/// naming it with this note ([`PreviousBuild`]), so an agreement for one tree
/// never matches another set aside later, even of the same build.
const OLD_NOTE: &str = "game.old.set-aside-by-the-launcher";

/// File name of the journal in the install root.
const JOURNAL_FILE: &str = "switch-journal.json";

/// The note the launcher writes into the install root when it starts building
/// a tree at `game.new` ([`begin_staging`]): a random nonce, the same as in
/// the tree's [`sentinel`]. Removed once that tree is in use or deleted.
const STAGING_MARK: &str = "game.new.made-by-the-launcher";

/// The note the launcher writes into the install root before it moves a tree
/// to `game.retired`: a random nonce, the same as in the tree's [`sentinel`].
/// Removed once that tree is deleted or moved back.
const RETIRING_MARK: &str = "game.retired.made-by-the-launcher";

/// File name of the sentinel at the top of a tree the launcher marks: the
/// nonce of the note that vouches for the tree. Never one of the player's
/// files: it is not carried, and staging allows it in an empty folder.
pub(crate) const SENTINEL: &str = ".made-by-the-launcher";

/// The tree the game runs from: `<root>/game`.
#[must_use]
pub fn game_dir(root: &Path) -> PathBuf {
    root.join(GAME)
}

/// Where a freshly built tree waits for [`switch`]: `<root>/game.new`.
#[must_use]
pub fn staging_dir(root: &Path) -> PathBuf {
    root.join(STAGING)
}

/// Where the previous tree is kept after [`switch`]: `<root>/game.old`.
#[must_use]
pub fn old_dir(root: &Path) -> PathBuf {
    root.join(OLD)
}

/// Where the player's files that could not be carried to their own path are
/// kept: `<root>/kept`. Each operation that has such files puts them in a
/// folder of its own inside, `<tag>-<n>/<original path>`, where `<tag>` is
/// the patch tag of the tree the files come from (`build` when it has no
/// record; any character other than an ASCII letter, digit, `.`, `-` or `_`
/// replaced by `_`) and `<n>` the lowest number from 1 up whose folder is not
/// there yet, so a file kept earlier is never overwritten. Nothing in this
/// module deletes anything in it.
#[must_use]
pub fn kept_dir(root: &Path) -> PathBuf {
    root.join(KEPT)
}

/// Where a tree waits to be deleted: `<root>/game.retired`. A tree is renamed
/// here before it is deleted, so one that is only partly deleted never sits
/// where the launcher moves a tree into place or goes back to. One found here
/// is deleted by the next [`switch`], [`revert`], [`discard_old`] or
/// [`discard_staged`], once its demos and screenshots are out of it, and only
/// when [`retiring_mark`] says the launcher put it there.
#[must_use]
pub fn retired_dir(root: &Path) -> PathBuf {
    root.join(RETIRED)
}

/// The proof that `game.new` is a tree the launcher started building:
/// `<root>/game.new.made-by-the-launcher`, written before the build creates
/// the folder, so a build that stops part-way still has it. A tree with a
/// valid [`BuildRecord`] needs none.
#[must_use]
pub fn staging_mark(root: &Path) -> PathBuf {
    root.join(STAGING_MARK)
}

/// The proof that `game.retired` is a tree the launcher moved there to delete
/// it: `<root>/game.retired.made-by-the-launcher`, written before the move
/// and removed only once the tree is deleted, so it outlives a deletion that
/// stops part-way.
#[must_use]
pub fn retiring_mark(root: &Path) -> PathBuf {
    root.join(RETIRING_MARK)
}

/// The proof that `game.displaced` is the folder the launcher made for the
/// copies it displaced: `<root>/game.displaced.made-by-the-launcher`.
#[must_use]
pub fn displaced_mark(root: &Path) -> PathBuf {
    root.join(DISPLACED_MARK)
}

/// The sentinel file at the top of the tree at `tree` ([`SENTINEL`]).
#[must_use]
pub fn sentinel(tree: &Path) -> PathBuf {
    tree.join(SENTINEL)
}

/// Start a build at [`staging_dir`]: write the note ([`staging_mark`]), then
/// create the folder with its [`sentinel`] holding the same nonce, each on
/// disk before the next step. A build that stops part-way is then still
/// known as the launcher's, and a folder someone else puts at `game.new`
/// after a crash is not.
///
/// # Errors
///
/// Any I/O error, annotated with its path; `game.new` must not exist yet.
pub fn begin_staging(root: &Path) -> io::Result<()> {
    let staging = staging_dir(root);
    let nonce = nonce();
    write_nonce(&staging_mark(root), &nonce)?;
    fs::create_dir(&staging).map_err(|e| annotate(e, "create the new build's folder", &staging))?;
    write_nonce(&sentinel(&staging), &nonce)
}

/// A fresh random nonce: 128 bits from std's `RandomState`, whose hash keys
/// come from the system's random source, mixed with the time.
pub(crate) fn nonce() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let half = |salt: u8| {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(now);
        hasher.write_u8(salt);
        hasher.finish()
    };
    format!("{:016x}{:016x}", half(0), half(1))
}

/// Write `nonce` into the file at `path`, flushed with its folder. Something
/// other than a file there (a folder, a link) is refused, never written
/// through.
fn write_nonce(path: &Path, nonce: &str) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.file_type().is_file()) {
        return Err(annotate(
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "something other than the launcher's mark is there",
            ),
            "write mark",
            path,
        ));
    }
    let mut file = fs::File::create(path).map_err(|e| annotate(e, "write mark", path))?;
    file.write_all(nonce.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| annotate(e, "write mark", path))?;
    path.parent().map_or(Ok(()), sync_dir)
}

/// The nonce in the file at `path` (a file, not a link), if any.
fn read_nonce(path: &Path) -> Option<String> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.file_type().is_file())?;
    let text = fs::read_to_string(path).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Mark the launcher's own tree at `tree` for `note`: the note gets the nonce
/// of the tree's [`sentinel`], which is written first, with a new nonce, only
/// when the tree has none. A sentinel is never replaced: it may be the proof
/// an unfinished build at `game.new` has ([`staging_mark`]), which has to
/// hold again when the tree stays or comes back (a move that fails, an
/// operation undone). A new one is made only where no file is at that
/// moment, so one that appears meanwhile is used, not overwritten. Returns
/// the nonce of the sentinel it made, `None` when it made none.
fn mark_tree(tree: &Path, note: &Path) -> io::Result<Option<String>> {
    let path = sentinel(tree);
    let (nonce, made) = match read_nonce(&path) {
        Some(nonce) => (nonce, None),
        None => {
            #[cfg(test)]
            marking(Marking::Sentinel);
            let nonce = nonce();
            if write_new_nonce(&path, &nonce)? {
                (nonce.clone(), Some(nonce))
            } else if let Some(theirs) = read_nonce(&path) {
                (theirs, None)
            } else {
                // An empty file: a sentinel whose write stopped part-way.
                write_nonce(&path, &nonce)?;
                (nonce.clone(), Some(nonce))
            }
        }
    };
    #[cfg(test)]
    marking(Marking::Note);
    write_nonce(note, &nonce)?;
    Ok(made)
}

/// Write `nonce` into a new file at `path`, flushed with its folder: `false`,
/// and nothing written, when something is there already.
fn write_new_nonce(path: &Path, nonce: &str) -> io::Result<bool> {
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(annotate(e, "write mark", path)),
    };
    file.write_all(nonce.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| annotate(e, "write mark", path))?;
    path.parent().map_or(Ok(()), sync_dir)?;
    Ok(true)
}

/// Remove the sentinel at `path` only while it holds `nonce`, the one this
/// run made: a sentinel of another tree that took its place stays.
fn remove_made_sentinel(path: &Path, nonce: &str) {
    if read_nonce(path).is_some_and(|there| there == nonce) {
        remove_mark(path);
    }
}

/// Where [`mark_tree`] is (tests).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marking {
    /// About to make the tree's sentinel.
    Sentinel,
    /// About to write the note.
    Note,
}

/// A test's hook into the steps of [`mark_tree`].
#[cfg(test)]
type MarkingHook = Box<dyn FnMut(Marking)>;

#[cfg(test)]
thread_local! {
    /// Tests: called at each step of [`mark_tree`].
    static MARKING: std::cell::RefCell<Option<MarkingHook>> = std::cell::RefCell::new(None);
}

/// Run the test hook of [`MARKING`], if one is set.
#[cfg(test)]
fn marking(step: Marking) {
    MARKING.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(step);
        }
    });
}

/// Undo [`mark_tree`] for a tree that is not going to be deleted after all
/// and is at `tree` (directly under `root`) again: remove the note at
/// [`retiring_mark`], and the tree's sentinel unless it is what
/// [`staging_mark`] vouches for the unfinished build at `game.new` with.
fn unmark(root: &Path, tree: &Path) {
    remove_mark(&retiring_mark(root));
    let staging_proof = tree == staging_dir(root).as_path() && vouched(tree, &staging_mark(root));
    if !staging_proof {
        remove_mark(&sentinel(tree));
    }
}

/// Whether the note at `note` vouches for the tree at `tree`: its sentinel
/// holds the note's nonce, or the folder is empty (a deletion that stopped
/// after the sentinel, which removing an empty folder loses nothing of).
fn vouched(tree: &Path, note: &Path) -> bool {
    let Some(want) = read_nonce(note) else {
        return false;
    };
    read_nonce(&sentinel(tree)).is_some_and(|got| got == want)
        || fs::read_dir(tree).is_ok_and(|mut entries| entries.next().is_none())
}

/// Remove the mark file at `path`; a missing one is fine. A failure leaves a
/// note without its folder, which the next operation removes, so it is
/// logged.
fn remove_mark(path: &Path) {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            tracing::warn!("{}", annotate(e, "remove mark", path));
        }
        _ => {}
    }
}

/// Refuse to delete the tree at `tree` (`game.new` under `root`) unless the
/// launcher built it: a valid [`BuildRecord`], or a [`sentinel`] matching
/// [`staging_mark`] for a build that has none yet.
fn staged_by_launcher(root: &Path, tree: &Path) -> Result<(), SwitchError> {
    if BuildRecord::load(tree).is_ok() || vouched(tree, &staging_mark(root)) {
        Ok(())
    } else {
        Err(SwitchError::Refused {
            path: tree.to_path_buf(),
            reason: "the launcher didn't build it, so it was left as it is; move or rename it, then try again"
                .to_string(),
        })
    }
}

/// Whether the tree at [`staging_dir`] under `root` is a build the launcher
/// started and has not finished: [`staging_mark`] vouches for it (see
/// [`begin_staging`]). A finished one has its record instead.
pub(crate) fn unfinished_build(root: &Path) -> bool {
    vouched(&staging_dir(root), &staging_mark(root))
}

/// Refuse to delete the tree at `tree` (`game.old`) unless it is a previous
/// build of the launcher's: a valid [`BuildRecord`], without which its files
/// can't be told from anyone else's. Returns that record.
fn previous_build(tree: &Path) -> Result<BuildRecord, SwitchError> {
    BuildRecord::load(tree).map_err(|e| SwitchError::Refused {
        path: tree.to_path_buf(),
        reason: format!(
            "it is not a game build the launcher made ({e}), so it was left as it is; move or \
             rename it, then try again"
        ),
    })
}

/// The previous build at [`old_dir`], as a player agrees to replace it: the
/// build its record names, and when [`OLD_NOTE`] says it was set aside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousBuild {
    /// OldUnreal's release tag of its patch.
    pub tag: String,
    /// Architecture of its patch archive.
    pub arch: Arch,
    /// SHA-256 of its patch archive.
    pub sha256: Sha256Digest,
    /// When a switch set it aside, in seconds since 1970 (UTC); `None` when
    /// that was not noted (an earlier launcher set it aside).
    pub set_aside_at: Option<u64>,
    /// The whole note, new for every tree set aside; `None` as above.
    pub note: Option<String>,
    /// The identity of the folder itself ([`tree_identity`]): a folder put
    /// in its place, even one of the same build with the note left as it
    /// was, has another. `None` when the file system can't tell.
    #[serde(default)]
    pub tree: Option<String>,
}

impl PreviousBuild {
    /// The tree at [`old_dir`] under `root` with `record`, as [`OLD_NOTE`]
    /// describes it.
    fn of(root: &Path, record: BuildRecord) -> Self {
        let note = read_nonce(&root.join(OLD_NOTE));
        let set_aside_at = note
            .as_deref()
            .and_then(|n| n.split_once(' '))
            .and_then(|(at, _)| at.parse().ok());
        Self {
            tag: record.tag,
            arch: record.arch,
            sha256: record.sha256,
            set_aside_at,
            note,
            tree: readable_identity(&old_dir(root)),
        }
    }

    /// Whether this previous build, as found now, is the one `shown` to the
    /// player. A folder whose identity can't be read is never the one shown:
    /// the player is asked again rather than a tree replaced unproven.
    #[must_use]
    pub fn is_the_one(&self, shown: &PreviousBuild) -> bool {
        self.tree.is_some() && self == shown
    }

    /// Whether the folder at `tree` is still this previous build: the same
    /// folder ([`tree_identity`], readable) with a record of the same build.
    /// The note is not asked: an operation rewrites it while it runs.
    fn is_at(&self, tree: &Path) -> bool {
        self.tree.is_some()
            && readable_identity(tree) == self.tree
            && BuildRecord::load(tree).is_ok_and(|record| {
                record.tag == self.tag && record.arch == self.arch && record.sha256 == self.sha256
            })
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: every folder's identity reads as unreadable.
    static UNREADABLE_IDENTITY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`tree_identity`], which tests can make unreadable.
pub(crate) fn readable_identity(path: &Path) -> Option<String> {
    #[cfg(test)]
    if UNREADABLE_IDENTITY.with(std::cell::Cell::get) {
        return None;
    }
    tree_identity(path)
}

/// What tells the folder at `path` from any other: on Unix its device and
/// inode, with when it was created. Renaming keeps it; a folder made in its
/// place, or a copy, gets another. `None` when it can't be read. A link is
/// looked at itself, not followed.
#[cfg(not(windows))]
fn tree_identity(path: &Path) -> Option<String> {
    meta_identity(&fs::symlink_metadata(path).ok()?)
}

/// What `path` leads to, a link followed ([`Followed`]).
#[cfg(not(windows))]
fn followed_identity(path: &Path) -> Followed {
    Followed::of(fs::metadata(path).map(|meta| meta_identity(&meta)))
}

/// The identity [`tree_identity`] reads, from `meta`.
#[cfg(not(windows))]
fn meta_identity(meta: &fs::Metadata) -> Option<String> {
    let created = meta
        .created()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|at| at.as_nanos().to_string());
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::MetadataExt;
        Some(format!(
            "{}:{}:{}",
            meta.dev(),
            meta.ino(),
            created.unwrap_or_default()
        ))
    };
    created
}

/// What tells the folder at `path` from any other on Windows: its volume's
/// serial number and its file ID, with its creation time, read from a
/// handle to the folder itself (a reparse point is opened as itself, not
/// followed). The creation time alone is no identity: NTFS carries it over
/// to a name deleted and made again soon after, and tools can set it.
/// `None` when it can't be read.
#[cfg(windows)]
fn tree_identity(path: &Path) -> Option<String> {
    handle_identity(&open_no_follow(path, 0).ok()?)
}

/// What `path` leads to, a reparse point followed ([`Followed`]).
#[cfg(windows)]
fn followed_identity(path: &Path) -> Followed {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
    };
    let followed = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path);
    Followed::of(followed.map(|file| handle_identity(&file)))
}

/// What a link leads to, read by following it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Followed {
    /// Something, with this identity ([`tree_identity`]).
    Identity(String),
    /// Nothing: the name it leads to does not exist.
    Missing,
    /// It could not be read.
    Unreadable,
}

impl Followed {
    /// What an open or a look that followed the link found: the identity
    /// read, nothing there (only "not found"), or anything else unreadable.
    fn of(read: io::Result<Option<String>>) -> Self {
        match read {
            Ok(Some(identity)) => Self::Identity(identity),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::Missing,
            Ok(None) | Err(_) => Self::Unreadable,
        }
    }
}

/// Open `path` itself (a reparse point as itself, not followed; a folder
/// too) to read its attributes, with the further access rights `access`.
#[cfg(windows)]
fn open_no_follow(path: &Path, access: u32) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// The identity [`tree_identity`] reads, through the open handle `file`.
#[cfg(windows)]
#[allow(unsafe_code)]
fn handle_identity(file: &fs::File) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    // SAFETY: all-zero bytes are a valid value of this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for as long as `file` lives, and `info`
    // is a valid place for the call to write its answer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let created = (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
        | u64::from(info.ftCreationTime.dwLowDateTime);
    Some(format!("{}:{id}:{created}", info.dwVolumeSerialNumber))
}

/// The previous build at [`old_dir`] now, `None` when there is none. Only
/// reads.
///
/// # Errors
///
/// As [`check_previous_build`].
pub fn previous_build_now(root: &Path) -> Result<Option<PreviousBuild>, SwitchError> {
    let old = old_dir(root);
    if !exists(&old).map_err(SwitchError::NotStarted)? {
        return Ok(None);
    }
    plain_dir(&old)?;
    previous_build(&old).map(|record| Some(PreviousBuild::of(root, record)))
}

/// Which previous build a [`switch_replacing`] may replace.
#[derive(Debug, Clone, Copy)]
pub enum MayReplace<'a> {
    /// Whatever previous build is there: the action said it replaces it.
    Any,
    /// Only this one, exactly as the player was shown it; `None`: none. With
    /// no previous build there, nothing is replaced and the switch goes on.
    Only(Option<&'a PreviousBuild>),
}

/// Refuse a switch that would replace the previous build `replaced` (its
/// record, `None` when there is none) under `root` unless `may` allows it.
fn agreed(
    root: &Path,
    replaced: Option<BuildRecord>,
    may: MayReplace<'_>,
) -> Result<(), SwitchError> {
    let (MayReplace::Only(agreed), Some(record)) = (may, replaced) else {
        return Ok(());
    };
    let found = PreviousBuild::of(root, record);
    // A folder that can't be told from another is never replaced, and
    // asking again would not help: the player has to clear it first.
    if found.tree.is_none() {
        return Err(SwitchError::Unidentified {
            path: old_dir(root),
        });
    }
    if agreed.is_some_and(|agreed| found.is_the_one(agreed)) {
        Ok(())
    } else {
        Err(SwitchError::NotAgreed {
            found: Some(Box::new(found)),
        })
    }
}

/// What a switch says when the previous build it may replace stopped being
/// the one agreed to while it ran, once everything is undone: what
/// [`agreed`] says about the tree at [`old_dir`] now, or the refusal a
/// switch starting now would give it. With no tree there, nothing is found.
fn no_longer_agreed(root: &Path) -> SwitchError {
    let old = old_dir(root);
    let found = match exists(&old) {
        Ok(false) => None,
        Ok(true) => match plain_dir(&old).and_then(|()| previous_build(&old)) {
            Ok(record) => Some(PreviousBuild::of(root, record)),
            Err(e) => return e,
        },
        Err(e) => return SwitchError::NotStarted(e),
    };
    if found.as_ref().is_some_and(|found| found.tree.is_none()) {
        return SwitchError::Unidentified { path: old };
    }
    SwitchError::NotAgreed {
        found: found.map(Box::new),
    }
}

/// The note about the previous build ([`OLD_NOTE`]) before an operation and
/// after it, `None` for no note. Kept in the journal, so the note changes
/// only once the journal is on disk, and undoing the operation (in the
/// process or by [`recover`]) puts the one before back, finishing it the
/// one after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteChange {
    before: Option<String>,
    after: Option<String>,
}

impl NoteChange {
    /// The change `operation` makes in `root`: a switch sets the tree in
    /// use aside as `game.old` (a new note: now and a random nonce, so that
    /// tree is told apart from every tree set aside before); going back
    /// leaves no `game.old` (no note).
    fn of(root: &Path, operation: Operation) -> Self {
        let after = match operation {
            Operation::Switch => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                Some(format!("{now} {}", nonce()))
            }
            Operation::Revert => None,
        };
        Self {
            before: read_nonce(&root.join(OLD_NOTE)),
            after,
        }
    }
}

/// Make the note about the previous build `text`, or none.
fn set_note(root: &Path, text: Option<&str>) -> io::Result<()> {
    let path = root.join(OLD_NOTE);
    match text {
        Some(text) => write_nonce(&path, text),
        None => match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(annotate(e, "remove mark", &path)),
            _ => Ok(()),
        },
    }
}

/// Delete the tree at `tree`, which a note vouches for, under the install
/// root `root`. First every link in it ([`moves_as_link`]) is moved, as the link
/// itself and with `rename`, into one new folder of [`kept_dir`] named after
/// the tree's patch tag, under its path in the tree ([`keep_links`]): a link
/// is never deleted and never followed. One that can't be moved stops the
/// deletion before anything is deleted. Then everything but the sentinel,
/// then the sentinel, then the empty folder (not recursively). A stop at any
/// point leaves each link in one of its two places and a matching sentinel
/// or an empty folder, so the next run finishes it.
fn delete_marked<F>(root: &Path, tree: &Path, rename: &mut F) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    keep_links(root, tree, rename)?;
    for entry in fs::read_dir(tree).map_err(|e| annotate(e, "list", tree))? {
        let entry = entry.map_err(|e| annotate(e, "list", tree))?;
        if entry.file_name() == SENTINEL {
            continue;
        }
        let path = entry.path();
        let removed = if entry.file_type().is_ok_and(|t| t.is_dir()) {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        removed.map_err(|e| annotate(e, "delete old game folder", &path))?;
    }
    match fs::remove_file(sentinel(tree)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(annotate(e, "delete old game folder", tree))
        }
        _ => {}
    }
    fs::remove_dir(tree).map_err(|e| annotate(e, "delete old game folder", tree))
}

/// Move every link in the tree at `tree` ([`links_in`]) with `rename`, as
/// the link itself, into one new folder of [`kept_dir`] under `root`, named
/// as described there after the tree's patch tag, each under its path in
/// the tree. Before anything of a link moves, the system has to show the
/// link itself apart from what it points to ([`link_itself`]); where it
/// can't, nothing moves. While a link moves, every try of [`move_once`]
/// moves it through the link itself ([`move_link_once`]). Each move is one
/// rename, so a stop at any point leaves every link in one of its two
/// places; the next run moves the rest into a folder of its own. After the
/// move the link has to be gone from where it was and be at its new place
/// ([`kept_as_link`]). Any failure stops here, naming the link, with
/// nothing deleted; a folder made for it goes again while it is empty.
fn keep_links<F>(root: &Path, tree: &Path, rename: &mut F) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let found = links_in(tree)?;
    if found.is_empty() {
        return Ok(());
    }
    let tag = BuildRecord::load(tree).map_or_else(|_| String::new(), |record| record.tag);
    let mut folders = KeptFolders::new(kept_dir(root), &tag);
    let mut done = Done::default();
    for link in found {
        let from = tree.join(&link.path);
        let moved = link_itself(&from).and_then(|identity| {
            let to = Path::new(KEPT).join(folders.place(&link.path, &link.key)?);
            let _moving = MovingGuard::start(Moving::Link);
            move_one(
                tree,
                &link.path,
                root,
                &to,
                "keep a link aside",
                &mut done,
                rename,
            )?;
            kept_as_link(&from, &root.join(&to), &identity)
        });
        if let Err(e) = moved {
            for dir in done.created.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Refuse to start deleting the tree at `tree` when one of its links can't
/// be shown apart from what it points to ([`link_itself`]): asked before
/// anything of the deletion starts (its recordings salvaged, its move to
/// [`retired_dir`], a folder made in [`kept_dir`]), so a refused tree stays
/// where and what it was. [`keep_links`] asks again for each link right
/// before it moves, as the tree can change in between.
fn links_movable(tree: &Path) -> io::Result<()> {
    links_in(tree)?
        .iter()
        .try_for_each(|link| link_itself(&tree.join(&link.path)).map(|_| ()))
}

/// The identity of the link at `path` itself ([`tree_identity`]), once it
/// is shown to be the link and not what it points to: it is a link by its
/// folder's listing ([`listed_link`]), its own identity can be read, and
/// following it finds either something else (another identity) or nothing
/// at all (a link that leads nowhere has nothing a move could take by
/// mistake). A system that gives the same answer both ways does not let
/// the launcher address the link itself, so a move of it could move what it
/// points to: refused, as is a link whose identity can't be read, or whose
/// target is there but can't be read.
fn link_itself(path: &Path) -> io::Result<String> {
    let is_a_link = listed_link(path);
    match link_identities(path) {
        (Some(own), followed) if is_a_link && proves_link(&own, &followed) => Ok(own),
        _ => Err(link_refused(path)),
    }
}

/// Whether a link whose own identity is `own` and that leads to `followed`
/// is shown to be addressed as itself ([`link_itself`]).
fn proves_link(own: &str, followed: &Followed) -> bool {
    match followed {
        Followed::Identity(target) => target != own,
        Followed::Missing => true,
        Followed::Unreadable => false,
    }
}

/// The refusal to move the link at `path`.
fn link_refused(path: &Path) -> io::Error {
    io::Error::other(format!(
        "{} is a link the launcher can't move aside safely on this system. Remove that link \
         yourself, then try again.",
        path.display()
    ))
}

/// The identity of what is at `path` read without following it, and what
/// following it finds ([`tree_identity`], [`followed_identity`]).
fn link_identities(path: &Path) -> (Option<String>, Followed) {
    #[cfg(test)]
    if let Some(read) = LINK_IDENTITIES.with(|hook| hook.borrow().as_ref().map(|read| read(path))) {
        return read;
    }
    (tree_identity(path), followed_identity(path))
}

/// A test's stand-in for both identity reads of [`link_identities`].
#[cfg(test)]
type IdentityHook = Box<dyn Fn(&Path) -> (Option<String>, Followed)>;

#[cfg(test)]
thread_local! {
    /// Tests: what [`link_identities`] reads instead.
    static LINK_IDENTITIES: std::cell::RefCell<Option<IdentityHook>> =
        std::cell::RefCell::new(None);
}

/// One try of a move of the link at `from` to `to`, made through the link
/// itself and never replacing anything. On Windows the link is opened as
/// itself (`FILE_FLAG_OPEN_REPARSE_POINT`), shown through that handle to be
/// the link and not what it points to ([`link_itself`], read again there),
/// and renamed through the same handle. Elsewhere [`link_itself`] is asked
/// again and the name is renamed; a rename never follows the last part of
/// a path there.
#[cfg(not(windows))]
fn move_link_once(from: &Path, to: &Path) -> io::Result<()> {
    link_itself(from)?;
    if no_replace::move_to_free_name(from, to)? {
        Ok(())
    } else {
        Err(taken(to))
    }
}

/// [`move_link_once`] on Windows.
#[cfg(windows)]
fn move_link_once(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::DELETE;
    // A failure to open it is returned as it is: Windows holding it for a
    // moment is retried.
    let link = open_no_follow(from, DELETE)?;
    let is_a_link = name_surrogate(attribute_tag(&link));
    match handle_identity(&link) {
        Some(own) if is_a_link && proves_link(&own, &followed_identity(from)) => {
            rename_handle(&link, to)
        }
        _ => Err(link_refused(from)),
    }
}

/// Rename what the open handle `file` is to the full path `to`, never
/// replacing anything there (`SetFileInformationByHandle` with
/// `FILE_RENAME_INFO`). The handle needs `DELETE` access.
#[cfg(windows)]
#[allow(unsafe_code)]
fn rename_handle(file: &fs::File, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileRenameInfo, SetFileInformationByHandle, FILE_RENAME_INFO,
    };
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let name_bytes = name.len() * std::mem::size_of::<u16>();
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    // The name follows the header in the same buffer, with a NUL after it.
    let size = (offset + name_bytes + std::mem::size_of::<u16>())
        .max(std::mem::size_of::<FILE_RENAME_INFO>());
    let too_long = || io::Error::new(io::ErrorKind::InvalidInput, "the path is too long");
    let length = u32::try_from(name_bytes).map_err(|_| too_long())?;
    let size_u32 = u32::try_from(size).map_err(|_| too_long())?;
    // Zeroed, and aligned for the header: `u64` is at least as aligned.
    let mut buffer = vec![0u64; size.div_ceil(std::mem::size_of::<u64>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buffer` holds `size` bytes, at least a whole header, aligned
    // for it; the name is copied into the bytes after `offset`, which fit.
    unsafe {
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = length;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            info.cast::<u8>().add(offset).cast::<u16>(),
            name.len(),
        );
    }
    // SAFETY: the handle is open for as long as `file` lives, and `info`
    // points at `size` valid bytes laid out as `FILE_RENAME_INFO`.
    if unsafe {
        SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfo, info.cast(), size_u32)
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The last check of a move of the link at `from` to `at` that said it was
/// done: the listing of `from`'s folder no longer has it, and the listing of
/// `at`'s folder has a link there ([`listed_link`]) with the link's own
/// `identity`. Folder listings decide, not opening the names: a system that
/// follows a link's name when it opens it reports a link left behind that
/// now leads nowhere as gone. Anything else is an error that says where
/// things are now; nothing is moved back and nothing is deleted.
fn kept_as_link(from: &Path, at: &Path, identity: &str) -> io::Result<()> {
    // Only a listing that is read and lacks the name shows it gone.
    let source_left = !matches!(listed_entry(from), Listed::Absent);
    let kept = !matches!(listed_entry(at), Listed::Absent);
    let the_link =
        kept && listed_link(at) && tree_identity(at).is_some_and(|there| there == identity);
    if !source_left && the_link {
        return Ok(());
    }
    let (from, at) = (from.display(), at.display());
    let message = match (source_left, kept) {
        (true, true) => format!(
            "{from} is a link the launcher couldn't move aside: the link is still there, and \
             what is now at {at} is not the link (most likely what it points to). Nothing was \
             deleted. Move that back to where the link points, remove the link yourself, then \
             try again."
        ),
        (_, false) => format!(
            "{from} is a link the launcher couldn't move aside: it did not arrive at {at}. \
             Nothing was deleted. Check both places, then try again."
        ),
        (false, true) => format!(
            "{from} is a link the launcher couldn't move aside: what is now at {at} is not \
             that link. Nothing was deleted. Check {at}, then try again."
        ),
    };
    Err(io::Error::other(message))
}

/// Every link in the tree at `tree` ([`walk`], which reads it from each
/// folder's listing), by its path in the tree. A link is listed, never
/// followed or walked into.
fn links_in(tree: &Path) -> io::Result<Vec<Entry>> {
    Ok(walk(tree)?
        .files
        .into_iter()
        .filter(|entry| entry.link)
        .collect())
}

/// Whether `meta`, looked at without following a link, is a link: a
/// symbolic link or, on Windows, a junction or any other reparse point.
/// What a recording may not be ([`normal_file`]); what moves only as a link
/// is narrower ([`listed_as_link`]).
fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || reparse_point(meta)
}

/// Whether `meta` has the reparse point attribute, whatever its kind.
#[cfg(windows)]
fn reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Off Windows there are no reparse points; a link is a symbolic link.
#[cfg(not(windows))]
fn reparse_point(_: &fs::Metadata) -> bool {
    false
}

/// Whether what is at `path` itself shows it is a link when looked at by
/// its own name ([`listed_as_link`] on that look). Only ever adds to what a
/// folder's listing said: a system that opens a link's name as what it
/// points to shows a plain file or folder here. Nothing at `path` is not a
/// link; anything that can't be looked at is taken for one.
fn path_shows_link(path: &Path) -> bool {
    #[cfg(test)]
    if let Some(read) = readings(path) {
        return link_by_probes(read.path.0, read.path.1, || read.handle);
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => link_by_probes(meta.file_type().is_symlink(), reparse_point(&meta), || {
            handle_probe(path)
        }),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

/// What the listing of the folder `path` is in says of it.
enum Listed {
    /// The entry, with the listing's own metadata of it (not followed).
    Entry(fs::Metadata),
    /// The listing was read and has no entry of that name.
    Absent,
    /// The folder could not be listed, or the entry not looked at.
    Unlistable,
}

/// What the listing of `path`'s folder says of `path`: its entry, found by
/// its name as spelled, else by the name compared as a drive that ignores
/// case would ([`fold`]).
fn listed_entry(path: &Path) -> Listed {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Listed::Unlistable;
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return Listed::Unlistable;
    };
    let wanted = fold(&name.to_string_lossy());
    let mut alike = None;
    for entry in entries {
        let Ok(entry) = entry else {
            return Listed::Unlistable;
        };
        if entry.file_name() == name {
            alike = Some(entry);
            break;
        }
        if alike.is_none() && fold(&entry.file_name().to_string_lossy()) == wanted {
            alike = Some(entry);
        }
    }
    match alike.map(|entry| entry.metadata()) {
        Some(Ok(meta)) => Listed::Entry(meta),
        Some(Err(_)) => Listed::Unlistable,
        None => Listed::Absent,
    }
}

/// Whether what is at `path` moves only as a link, after the proof
/// ([`link_itself`]), and is set aside rather than deleted, by the listing
/// of its folder ([`listed_as_link`]), or by its own name when that shows a
/// link ([`path_shows_link`]). A name the listing lacks or that can't be
/// listed is taken for a link, so it is refused rather than moved.
///
/// A link to a file on a system that lists it as a plain file (Wine lists a
/// Unix symbolic link to a file that way) can't be told from the file by
/// any look at all: it is carried and deleted as a file.
fn listed_link(path: &Path) -> bool {
    match listed_entry(path) {
        Listed::Entry(meta) => listed_as_link(path, &meta) || path_shows_link(path),
        Listed::Absent | Listed::Unlistable => true,
    }
}

/// Whether the entry at `path`, whose metadata as its folder's listing gives
/// it (not followed) is `meta`, moves only as a link ([`link_by_probes`]).
fn listed_as_link(path: &Path, meta: &fs::Metadata) -> bool {
    #[cfg(test)]
    if let Some(read) = readings(path) {
        return link_by_probes(read.listing.0, read.listing.1, || read.handle);
    }
    link_by_probes(meta.file_type().is_symlink(), reparse_point(meta), || {
        handle_probe(path)
    })
}

/// A test's stand-in for the three looks at an entry: what its folder's
/// listing says and what a look by its own name says (each: listed as a
/// symbolic link, with the reparse attribute), and what a handle to it
/// itself reads ([`attribute_tag`]).
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct Readings {
    listing: (bool, bool),
    path: (bool, bool),
    handle: Option<(u32, u32)>,
}

/// What a test makes the looks at `path` read; `None`: the disk.
#[cfg(test)]
type ProbeHook = Box<dyn Fn(&Path) -> Option<Readings>>;

#[cfg(test)]
thread_local! {
    /// Tests: what [`listed_as_link`] and [`path_shows_link`] read instead.
    static LINK_PROBES: std::cell::RefCell<Option<ProbeHook>> = std::cell::RefCell::new(None);
}

/// What [`LINK_PROBES`] makes the looks at `path` read, if a test set it.
#[cfg(test)]
fn readings(path: &Path) -> Option<Readings> {
    LINK_PROBES.with(|hook| hook.borrow().as_ref().and_then(|probe| probe(path)))
}

/// Whether an entry moves only as a link, by what was found about it:
/// whether its own metadata says it is a symbolic link (`listed_symlink`) or
/// has the reparse attribute (`listed_reparse`), and `handle`, the
/// attributes and reparse tag read through a handle to it itself, asked only
/// when needed. Listed as a symbolic link (on Windows also a junction), it is
/// a link whatever the handle says: a system that follows the name when it
/// opens it reads what it points to there. With the reparse attribute but
/// not listed as one, it is the file itself only when the handle shows the
/// reparse attribute too and a tag that names no other file or folder (a
/// cloud placeholder, deduplicated or compressed by Windows); a handle that
/// shows no reparse point, or can't be read, leaves it a link. Without
/// either, it is no link.
fn link_by_probes(
    listed_symlink: bool,
    listed_reparse: bool,
    handle: impl FnOnce() -> Option<(u32, u32)>,
) -> bool {
    if listed_symlink {
        return true;
    }
    if !listed_reparse {
        return false;
    }
    !handle().is_some_and(|(attributes, tag)| {
        attributes & REPARSE_POINT_ATTRIBUTE != 0 && tag & NAME_SURROGATE_BIT == 0
    })
}

/// The attributes and reparse tag read through a handle to what is at
/// `path` itself ([`attribute_tag`]), `None` when it can't be opened or read.
#[cfg(windows)]
fn handle_probe(path: &Path) -> Option<(u32, u32)> {
    attribute_tag(&open_no_follow(path, 0).ok()?)
}

/// Off Windows there are no reparse points, so this is never asked.
#[cfg(not(windows))]
fn handle_probe(_: &Path) -> Option<(u32, u32)> {
    None
}

/// The attributes and reparse tag of what the open handle `file` is
/// (`GetFileInformationByHandleEx` with `FileAttributeTagInfo`), `None` when
/// they can't be read.
#[cfg(windows)]
#[allow(unsafe_code)]
fn attribute_tag(file: &fs::File) -> Option<(u32, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_TAG_INFO,
    };
    let mut info = FILE_ATTRIBUTE_TAG_INFO {
        FileAttributes: 0,
        ReparseTag: 0,
    };
    let size = u32::try_from(std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>()).ok()?;
    // SAFETY: the handle is open for as long as `file` lives, and `info` is
    // a valid place of `size` bytes for the call to write its answer.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size,
        )
    };
    (read != 0).then_some((info.FileAttributes, info.ReparseTag))
}

/// `FILE_ATTRIBUTE_REPARSE_POINT` of the Win32 file attributes.
const REPARSE_POINT_ATTRIBUTE: u32 = 0x0000_0400;

/// The bit of a reparse tag that says the reparse point names another file
/// or folder (`IsReparseTagNameSurrogate`): set for symbolic links and
/// junctions (mount points), not for cloud placeholders, deduplicated or
/// compressed files.
const NAME_SURROGATE_BIT: u32 = 0x2000_0000;

/// Whether attributes and reparse tag `read` ([`attribute_tag`]) are those
/// of a reparse point that names another file or folder. Unreadable is taken
/// for one, so it is refused rather than moved as a file.
#[cfg(any(windows, test))]
fn name_surrogate(read: Option<(u32, u32)>) -> bool {
    read.is_none_or(|(attributes, tag)| {
        attributes & REPARSE_POINT_ATTRIBUTE != 0 && tag & NAME_SURROGATE_BIT != 0
    })
}

/// Whether what is at `path` itself is a normal file: not a folder, not a
/// link ([`is_link`]). `false` when nothing is there.
///
/// # Errors
///
/// When it can't be looked at.
fn normal_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_file() && !is_link(&meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(annotate(e, "inspect", path)),
    }
}

/// Where a [`switch`] or [`revert`] keeps its plan while it runs:
/// `<root>/switch-journal.json`. While the file is there, an operation was
/// interrupted and [`recover`] has to finish or undo it before the trees may
/// change again.
#[must_use]
pub fn journal_path(root: &Path) -> PathBuf {
    root.join(JOURNAL_FILE)
}

/// Which way a [`switch`] or [`revert`] moves the trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// [`switch`]: `game.new` moves into place and `game` is kept as
    /// `game.old`.
    Switch,
    /// [`revert`]: `game.old` moves back into place and `game` is kept as
    /// `game.new`.
    Revert,
}

impl Operation {
    /// The folder names of the tree it moves into place and of where it keeps
    /// the tree in use.
    fn roles(self) -> (&'static str, &'static str) {
        match self {
            Self::Switch => (STAGING, OLD),
            Self::Revert => (OLD, STAGING),
        }
    }
}

/// What a [`switch`] or [`revert`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchSummary {
    /// The player's files moved from the old tree into the new one.
    pub carried: usize,
    /// How many of the player's files could not be carried to their own path
    /// because the new build has a file there (or a file where they need a
    /// folder, or the reverse); each is listed in [`Self::kept`].
    pub left_behind: usize,
    /// Where each of the player's files that could not be carried was kept,
    /// in [`kept_dir`].
    pub kept: Vec<KeptFile>,
    /// Going back from a clean reinstall: the folder in [`kept_dir`] the
    /// player's files from it (everything but its build's, its demos and
    /// its screenshots) were moved to, or [`kept_dir`] itself when they
    /// needed more than one folder. `None` otherwise, or when there were
    /// none.
    pub set_aside: Option<PathBuf>,
    /// Anti-cheat files left in the old tree; the server sends them again for
    /// the new build.
    pub anti_cheat_dropped: usize,
    /// The patch tag of the tree that was in use, or `None` on a first
    /// install.
    pub old_tag: Option<String>,
    /// The patch tag of the tree now in use.
    pub new_tag: String,
}

/// One of the player's files that a [`switch`] or [`revert`] moved into
/// [`kept_dir`] instead of carrying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptFile {
    /// Its path in the game, relative to the game folder.
    pub original: PathBuf,
    /// Where it is now.
    pub kept_at: PathBuf,
}

/// Why an operation of this module failed. [`Self::NotRestored`] and
/// [`Self::NotRecovered`] can leave the trees part-way (each of the player's
/// files still in one place); every other variant leaves the game in use and
/// the player's files where they were before the call.
/// The checks of the boundary, asked again right before the first move after
/// a long step ([`Closed::recheck`]).
type Still<'a> = &'a dyn Fn() -> Result<(), SwitchError>;

#[derive(Debug, Error)]
pub enum SwitchError {
    /// Unreal Tournament was started from the install (or the install stopped
    /// being the launcher's) after the operation began, before anything
    /// moved. Nothing was changed.
    #[error("Unreal Tournament was started, so nothing was moved")]
    GameRunning,

    /// The tree to move into place has no valid build record, so it is not a
    /// complete build. Nothing was changed.
    #[error("no complete game build at {}: {source}", .path.display())]
    Incoming {
        /// The tree that was to be moved into place.
        path: PathBuf,
        /// Why its record could not be read.
        source: io::Error,
    },
    /// The tree in use has no valid build record, so the launcher cannot tell
    /// its files from the player's. Nothing was changed.
    #[error(
        "the game at {} was not built by the launcher, so your files can't be told from the \
         game's (nothing was changed): {source}",
        .path.display()
    )]
    Current {
        /// The tree in use.
        path: PathBuf,
        /// Why its record could not be read.
        source: io::Error,
    },
    /// A step before the game in use was moved failed, and anything moved
    /// before it was put back. The game in use was not changed (but for
    /// demos and screenshots moved into it from a tree that was to be
    /// deleted) and nothing was deleted.
    #[error("couldn't switch the game's files (the game in use was not changed): {0}")]
    NotStarted(io::Error),
    /// A step failed after the trees started moving, and every move was
    /// undone.
    #[error("couldn't switch the game's files (everything was put back as it was): {0}")]
    RolledBack(io::Error),
    /// A step failed and undoing the moves failed too. The journal is kept,
    /// so [`recover`] can put things in order later.
    #[error(
        "couldn't switch the game's files ({error}), and putting them back failed too \
         ({rollback}): the game that was in use is at {}, the other build is at {}, and {} of \
         your files are not back in the game that was in use yet",
        .previous.display(),
        .incoming.display(),
        .stranded.len()
    )]
    NotRestored {
        /// The error that failed the switch.
        error: io::Error,
        /// The error that stopped putting things back.
        rollback: io::Error,
        /// Where the tree that was in use before the call is now.
        previous: PathBuf,
        /// Where the tree that was to be moved into place is now.
        incoming: PathBuf,
        /// The player's files that are not back in the tree at `previous`
        /// yet, by their current path: inside the tree at `incoming`, or in
        /// [`kept_dir`].
        stranded: Vec<PathBuf>,
    },
    /// An earlier [`switch`] or [`revert`] was interrupted and its journal is
    /// still there; [`recover`] has to finish or undo it first. Nothing was
    /// changed.
    #[error(
        "an earlier change of the game's files was interrupted and has to be put in order \
         first (nothing was changed; its plan is in {})",
        .journal.display()
    )]
    Interrupted {
        /// The journal it left.
        journal: PathBuf,
    },
    /// The list of PG's files the switch was approved against is no longer
    /// the one PG offers. Nothing was changed.
    #[error("PG's list of files changed, so nothing was moved")]
    ListChanged,
    /// Deleting a tree failed. What is left of it is at [`retired_dir`],
    /// where the launcher never takes a game from, and the next operation
    /// deletes it. The game in use was not changed.
    #[error("couldn't delete an old game build (the game in use was not changed): {0}")]
    Discard(io::Error),
    /// The demos and screenshots of a tree that was to be deleted could not
    /// all be moved out of it, so it was not deleted. The ones moved are in
    /// the game in use (or in [`kept_dir`]), the others still in the tree.
    #[error(
        "couldn't move your demos and screenshots out of {}, so it was not deleted: {source}",
        .tree.display()
    )]
    Salvage {
        /// The tree that was to be deleted.
        tree: PathBuf,
        /// The step that failed.
        source: io::Error,
    },
    /// A folder the launcher was to delete or move files into is not one it
    /// made, or the install folder is not a full path. Nothing was changed.
    #[error("the launcher won't touch {}: {reason} (nothing was changed)", .path.display())]
    Refused {
        /// The folder.
        path: PathBuf,
        /// Why it is refused.
        reason: String,
    },
    /// The journal of an interrupted operation can't be read or is not a
    /// valid plan. Nothing was changed and the journal was kept.
    #[error(
        "can't read the plan of an interrupted change of the game's files at {} (nothing was \
         changed): {source}",
        .path.display()
    )]
    BadJournal {
        /// The journal.
        path: PathBuf,
        /// What is wrong with it.
        source: io::Error,
    },
    /// The trees, or one of the player's files, are not where any step of the
    /// interrupted operation leaves them, so neither finishing nor undoing it
    /// is safe. Nothing was changed and the journal was kept.
    #[error(
        "can't safely finish or undo an interrupted change of the game's files: {reason} \
         (nothing was changed; its plan is in {})",
        .journal.display()
    )]
    Unresolved {
        /// The journal.
        journal: PathBuf,
        /// What was found.
        reason: String,
    },
    /// Finishing or undoing an interrupted operation failed part-way. Each of
    /// the player's files is still in exactly one place, and the journal was
    /// kept, so [`recover`] can be run again.
    #[error(
        "couldn't finish putting the game's files in order after an interrupted change (it \
         can be tried again; its plan is in {}): {source}",
        .journal.display()
    )]
    NotRecovered {
        /// The journal.
        journal: PathBuf,
        /// The step that failed.
        source: io::Error,
    },
    /// A file of the player's could not be moved into [`kept_dir`] by
    /// [`keep_aside`]. The files moved before it are in their kept folder;
    /// this one and the ones after it are where they were.
    #[error("couldn't move your file into the kept folder: {0}")]
    Keep(io::Error),
    /// The switch would replace a previous build at `game.old` other than
    /// the one the player agreed to replace (or they agreed to none). Nothing
    /// was changed.
    #[error("the previous build is not the one you agreed to replace (nothing was changed)")]
    NotAgreed {
        /// The previous build there now; `None` when none is there any more.
        found: Option<Box<PreviousBuild>>,
    },
    /// The folder of the previous build at `game.old` can't be identified
    /// ([`PreviousBuild::tree`]), so a switch that may replace only the one
    /// the player agreed to won't replace it. Asking again can't help.
    /// Nothing was changed; [`discard_old`] still deletes it.
    #[error("the launcher can't identify the folder {}, so it won't replace it (nothing was changed)", .path.display())]
    Unidentified {
        /// The folder.
        path: PathBuf,
    },
}

/// Move the freshly built tree at [`staging_dir`] into place at
/// [`game_dir`], keeping the tree it replaces at [`old_dir`].
///
/// On a first install (no `game` yet) the staged tree is just renamed into
/// place. Otherwise `game` becomes `game.old`, `game.new` becomes `game`, and
/// the player's files are carried from `game.old` into `game`. A `game.old`
/// left by an earlier switch must be a build the launcher made (a valid
/// [`BuildRecord`]); it first gives its demos and screenshots to the game in
/// use, which carries them on, is moved to [`retired_dir`] after the journal
/// is written, and is deleted only once the switch is done. A switch that
/// fails or is interrupted puts it back.
///
/// The player's files are every file in the old tree that its build record
/// does not own, except the record itself and the anti-cheat's files (see
/// [`is_anti_cheat`]), which the server sends again for the new build. A
/// player's file never replaces a file of the new build: when the new tree
/// already has the path (compared without regard to case, see [`fold`]), or
/// has a file where the path needs a folder or a folder where it needs a
/// file, the player's file is moved into [`kept_dir`] instead (see there for
/// the layout) and listed in [`SwitchSummary::kept`]. Folders are created as
/// needed, spelled like the new tree's folders where it has them; empty
/// folders are not carried.
///
/// A staged tree whose record says [`BuildRecord::clean_install`] (a
/// reinstall) gets only the player's demos and screenshots: the old tree is
/// moved aside with every other file of the player's still in it.
///
/// # Errors
///
/// [`SwitchError::Interrupted`] when an earlier switch or revert was
/// interrupted and [`recover`] has not put it in order yet,
/// [`SwitchError::Incoming`] when `game.new` has no valid record and
/// [`SwitchError::Current`] when `game` has none, all before anything is
/// touched; [`SwitchError::Refused`] when the `game.old` to replace is a link
/// or a file or has no valid build record (naming it, nothing changed), and
/// [`SwitchError::Salvage`] or [`SwitchError::Discard`] when a tree left to
/// delete can't be emptied of demos and screenshots or deleted, all before
/// the journal is written; [`SwitchError::NotStarted`] when a step fails
/// before `game` is moved; [`SwitchError::RolledBack`] when a later step
/// fails (a file already at a destination included) and every move was
/// undone; [`SwitchError::NotRestored`] when undoing failed too, in which
/// case the journal is kept for [`recover`].
pub fn switch(inside: &Closed<'_>) -> Result<SwitchSummary, SwitchError> {
    switch_replacing(inside, MayReplace::Any)
}

/// [`switch`], replacing the previous build at [`old_dir`] only as `may`
/// allows, checked before anything changes, the previous build's demos and
/// screenshots included.
///
/// # Errors
///
/// As [`switch`]; [`SwitchError::NotAgreed`] when `may` does not allow
/// replacing the previous build there.
pub fn switch_replacing(
    inside: &Closed<'_>,
    may: MayReplace<'_>,
) -> Result<SwitchSummary, SwitchError> {
    switch_listed(inside, may, &|| true)
}

/// [`switch_replacing`] for a switch that also needs PG's list of files it
/// was approved against to still be the one offered: `listed` is asked
/// right before the journal is saved and inside each try of every move
/// before the first irreversible one, as the last thing before the move:
/// demos and screenshots carried out of an earlier tree, the previous build
/// retired, or the game in use moved aside.
///
/// # Errors
///
/// As [`switch_replacing`]; [`SwitchError::ListChanged`] when `listed`
/// says no: nothing of the trees moved, and what the refused try wrote is
/// undone.
pub fn switch_listed(
    inside: &Closed<'_>,
    may: MayReplace<'_>,
    listed: &dyn Fn() -> bool,
) -> Result<SwitchSummary, SwitchError> {
    let still = || recheck(inside);
    replace_listed(
        inside.root(),
        Operation::Switch,
        may,
        move_once,
        Journal::save,
        &still,
        listed,
    )
}

/// Go back to the tree at [`old_dir`] when the new build will not start.
///
/// The exact inverse of [`switch`], with the roles of `game.old` and
/// `game.new` swapped: a leftover `game.new` (a build staged since) gives its
/// demos and screenshots to the game in use and is deleted once going back is
/// done, `game` becomes `game.new`, `game.old` becomes `game`, and the
/// player's files are carried from `game.new` into `game` by the same rule,
/// using the record of the tree being left. Settings changed and files
/// downloaded while on the new build therefore come back, while the new
/// build's own files and the anti-cheat files it was sent stay in `game.new`;
/// a file of the player's that the old build has a file for is kept in
/// [`kept_dir`], as by a switch. The summary describes it like a switch's.
/// Going back from a tree whose record says [`BuildRecord::clean_install`]
/// carries only its demos and screenshots, the inverse of the switch that
/// brought it in: the tree gone back to is as it was before the reinstall
/// plus those. Every other file of the player's in the clean tree is moved
/// into a folder of [`kept_dir`] of its own, named in
/// [`SwitchSummary::set_aside`], so the clean tree at `game.new` holds only
/// its build. The new build is kept at `game.new`, so a later [`switch`] can
/// try it again without rebuilding it. With no `game` at all, `game.old` is
/// renamed into place.
///
/// # Errors
///
/// As [`switch`]; [`SwitchError::Incoming`] names `game.old` (also when there
/// is none to go back to).
pub fn revert(inside: &Closed<'_>) -> Result<SwitchSummary, SwitchError> {
    let still = || recheck(inside);
    replace_with(
        inside.root(),
        Operation::Revert,
        MayReplace::Any,
        move_once,
        Journal::save,
        &still,
    )
}

/// The boundary's checks asked again ([`Closed::recheck`]) right before the
/// first move after a long step: a game started or a root changed since the
/// entry stops the operation there, nothing moved.
fn recheck(inside: &Closed<'_>) -> Result<(), SwitchError> {
    inside.recheck().map_err(|e| match e {
        Refused::GameRunning => SwitchError::GameRunning,
        Refused::NotOurs(e) => SwitchError::Refused {
            path: e.path,
            reason: e.reason,
        },
    })
}

/// The checks of a call that is not in the boundary: none (tests).
#[cfg(test)]
fn unchecked() -> Result<(), SwitchError> {
    Ok(())
}

/// Whether an update or a reinstall ([`switch`]) may replace the tree at
/// [`old_dir`]: `Ok` when there is none, or when it is a previous build of
/// the launcher's (a folder with a valid [`BuildRecord`]), the proof
/// [`switch`] requires before it touches that tree. It only reads, so it can
/// be asked before anything is downloaded or built; [`switch`] checks again.
///
/// # Errors
///
/// [`SwitchError::Refused`], naming `game.old`, when it is a link or a file
/// or has no valid record, with the words [`switch`] uses for it;
/// [`SwitchError::NotStarted`] or [`SwitchError::Discard`] when it can't be
/// looked at. Nothing is changed either way.
pub fn check_previous_build(root: &Path) -> Result<(), SwitchError> {
    let old = old_dir(root);
    if !exists(&old).map_err(SwitchError::NotStarted)? {
        return Ok(());
    }
    plain_dir(&old)?;
    previous_build(&old).map(drop)
}

/// Delete the tree at [`old_dir`] once the new build has run. A missing
/// `game.old` is not an error.
///
/// It acts only on the launcher's own trees: the install root must be a full
/// path, the game in use a folder with a valid [`BuildRecord`], and `game.old`
/// a folder (not a link) with a valid record too. Its demos and screenshots
/// are moved into the game in use first; it is then renamed to
/// [`retired_dir`] and deleted there, so a deletion that stops part-way never
/// leaves a tree that could be gone back to.
///
/// # Errors
///
/// [`SwitchError::Interrupted`] while a journal is pending (the tree may
/// still hold some of the player's files) and [`SwitchError::Refused`] for a
/// tree the launcher did not make, before anything is touched;
/// [`SwitchError::Salvage`] when a demo or screenshot can't be moved, in
/// which case the tree is not deleted; [`SwitchError::Discard`] for any other
/// I/O error, annotated with its path.
pub fn discard_old(inside: &Closed<'_>) -> Result<(), SwitchError> {
    discard_old_checked(inside.root(), move_entry, &|| recheck(inside))
}

/// [`discard_old`], with `rename` doing every move so tests can make any of
/// them fail.
#[cfg(test)]
fn discard_old_with<F>(root: &Path, rename: F) -> Result<(), SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    discard_old_checked(root, rename, &unchecked)
}

/// [`discard_old`] with `still` asked right before the moves after a long step.
fn discard_old_checked<F>(root: &Path, mut rename: F, still: Still<'_>) -> Result<(), SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    refuse_pending(root)?;
    let game = launcher_game(root)?;
    let old = old_dir(root);
    if !exists(&old).map_err(SwitchError::Discard)? {
        return clear_retired(root, Some(game.as_path()), &mut rename, still);
    }
    plain_dir(&old)?;
    previous_build(&old)?;
    retire(root, &old, Some(game.as_path()), &mut rename, still)?;
    // No previous build any more: its note says nothing.
    remove_mark(&root.join(OLD_NOTE));
    Ok(())
}

/// Delete the tree at [`staging_dir`] (an unfinished build, or one kept there
/// by [`revert`]) before a new one is built in its place. A missing
/// `game.new` is not an error.
///
/// Only a tree the launcher built is touched: one with a valid record, or
/// one [`staging_mark`] says it started. Its demos and screenshots are moved
/// first: into the game in use when that is one the launcher installed, else
/// into [`kept_dir`]. The tree is then renamed to [`retired_dir`] and deleted
/// there, so one only partly deleted is never taken for a staged build. A
/// tree left at [`retired_dir`] by an earlier deletion goes first, and only
/// when [`retiring_mark`] says the launcher put it there.
///
/// # Errors
///
/// [`SwitchError::Interrupted`] while a journal is pending, and
/// [`SwitchError::Refused`] when the install root is not a full path,
/// `game.new` is a link or a file, or `game.new` or `game.retired` is not one
/// the launcher made (naming that folder), before anything is touched;
/// [`SwitchError::Salvage`] when a demo or screenshot can't be moved, in
/// which case the tree is not deleted; [`SwitchError::Discard`] for any other
/// I/O error.
pub fn discard_staged(inside: &Closed<'_>) -> Result<(), SwitchError> {
    discard_staged_checked(inside.root(), move_entry, &|| recheck(inside))
}

/// [`discard_staged`], with `rename` doing every move so tests can make any
/// of them fail.
#[cfg(test)]
fn discard_staged_with<F>(root: &Path, rename: F) -> Result<(), SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    discard_staged_checked(root, rename, &unchecked)
}

/// [`discard_staged`] with `still` asked right before the moves after a
/// long step.
fn discard_staged_checked<F>(
    root: &Path,
    mut rename: F,
    still: Still<'_>,
) -> Result<(), SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    refuse_pending(root)?;
    check_root(root)?;
    let game = launcher_game(root).ok();
    let live = game.as_deref();
    let staging = staging_dir(root);
    if !exists(&staging).map_err(SwitchError::Discard)? {
        remove_mark(&staging_mark(root));
        return clear_retired(root, live, &mut rename, still);
    }
    plain_dir(&staging)?;
    staged_by_launcher(root, &staging)?;
    retire(root, &staging, live, &mut rename, still)?;
    remove_mark(&staging_mark(root));
    Ok(())
}

/// Move the files of the game in use at `relatives` (paths from its folder,
/// `/`-separated, spelled as on disk) into one new folder of [`kept_dir`],
/// named as described there after the game's patch tag, each under its
/// path, so the place they had is free. For a repair that puts a file of
/// PG's in their place: the player's file is moved, never deleted, and no
/// move replaces a file. Files of the game's own build ([`BuildRecord::owns`])
/// are refused: they are not the player's.
///
/// # Errors
///
/// [`SwitchError::Interrupted`] while a journal is pending, and
/// [`SwitchError::Refused`] when the game in use is not one the launcher
/// installed or a path names the build's own file or leaves the game folder,
/// before anything moves; [`SwitchError::Keep`] when a move fails (the ones
/// before it stay made).
pub fn keep_aside(inside: &Closed<'_>, relatives: &[String]) -> Result<Vec<KeptFile>, SwitchError> {
    let root = inside.root();
    refuse_pending(root)?;
    let game = launcher_game(root)?;
    let record = BuildRecord::load(&game).map_err(|e| SwitchError::Current {
        path: game.clone(),
        source: e,
    })?;
    let planned: Vec<(PathBuf, &String)> = relatives
        .iter()
        .map(|relative| match inside_tree(relative) {
            Some(path) if !record.owns(relative) && !relative.eq_ignore_ascii_case(RECORD_FILE) => {
                Ok((path, relative))
            }
            _ => Err(SwitchError::Refused {
                path: game.join(relative),
                reason: "it is not a file of yours in the game folder".to_string(),
            }),
        })
        .collect::<Result<_, _>>()?;
    let kept_root = kept_dir(root);
    let mut folders = KeptFolders::new(kept_root.clone(), &record.tag);
    let mut kept = Vec::with_capacity(planned.len());
    for (relative, key) in planned {
        let from = game.join(&relative);
        let to_rel = folders.place(&relative, key).map_err(SwitchError::Keep)?;
        // The player's file, by plain names with no link on the way.
        let from = inside
            .file(key)
            .map_err(|e| SwitchError::Keep(annotate(e, "keep your file aside", &from)))?
            .into_path();
        let is_file = fs::symlink_metadata(&from)
            .map_err(|e| SwitchError::Keep(annotate(e, "keep your file aside", &from)))?
            .is_file();
        if !is_file {
            return Err(SwitchError::Keep(annotate(
                io::Error::new(io::ErrorKind::InvalidInput, "it is not a file"),
                "keep your file aside",
                &from,
            )));
        }
        let mut dir = kept_root.clone();
        if !links::plain_folder(&dir)
            .map_err(|e| SwitchError::Keep(annotate(e, "create folder", &dir)))?
        {
            fs::create_dir(&dir)
                .map_err(|e| SwitchError::Keep(annotate(e, "create folder", &dir)))?;
        }
        for component in to_rel.parent().into_iter().flat_map(Path::components) {
            dir.push(component);
            if !links::plain_folder(&dir)
                .map_err(|e| SwitchError::Keep(annotate(e, "create folder", &dir)))?
            {
                fs::create_dir(&dir)
                    .map_err(|e| SwitchError::Keep(annotate(e, "create folder", &dir)))?;
            }
        }
        // Where it goes, made by the guard from the root: plain names, no
        // link on the way, looked at after the folders were made.
        let to = slash_path(&to_rel)
            .and_then(|to_rel| inside.in_root(&format!("{KEPT}/{to_rel}")))
            .map_err(|e| SwitchError::Keep(annotate(e, "keep your file aside", &from)))?;
        no_replace::move_without_replacing(&from, to.path())
            .map_err(|e| SwitchError::Keep(annotate(e, "keep your file aside", &from)))?;
        kept.push(KeptFile {
            original: relative,
            kept_at: to.into_path(),
        });
    }
    Ok(kept)
}

/// What [`recover`] did, and where a finished operation put the player's
/// files that were in its journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    /// Which way it went.
    pub recovery: Recovery,
    /// Finished: how many of the player's files the journal carried into the
    /// tree in use now (going back from a clean reinstall: its demos and
    /// screenshots). `0` otherwise.
    pub carried: usize,
    /// Finished: the folder in [`kept_dir`] the journal's kept files went
    /// to, or [`kept_dir`] itself when they needed more than one folder.
    /// `None` when none went there, or nothing was finished.
    pub kept_in: Option<PathBuf>,
}

impl Recovered {
    /// Nothing was pending.
    pub const NOTHING: Self = Self {
        recovery: Recovery::Nothing,
        carried: 0,
        kept_in: None,
    };
}

/// Which way [`recover`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// There was no journal, so nothing had been interrupted; nothing was
    /// touched.
    Nothing,
    /// The interrupted operation was finished: the tree it was moving into
    /// place is in use and holds all of the player's files.
    Finished(Operation),
    /// The interrupted operation was undone: the tree that was in use before
    /// it is in use again and holds all of the player's files.
    RolledBack(Operation),
}

/// Finish or undo a [`switch`] or [`revert`] that was interrupted (the
/// launcher killed, the machine losing power) and left its journal behind,
/// then remove the journal. Safe to call at every start and before every
/// switch, revert and [`discard_old`]: without a journal it returns
/// [`Recovery::Nothing`] and touches nothing, so a second call after a
/// successful one does nothing.
///
/// Which way it goes depends only on which trees are there. Call the tree
/// the operation moves into place `incoming` (`game.new` for a switch,
/// `game.old` for a revert) and the folder it keeps the tree in use in
/// `outgoing` (the other one):
///
/// - `game` and `incoming`, no `outgoing`: stopped after the journal was
///   written but before the game in use was moved aside, or after a roll
///   back had put everything back. Undone; nothing needs to move.
/// - `outgoing` and `incoming`, no `game`: stopped between moving the game in
///   use aside and moving the other tree in (or, in a roll back, between
///   moving it back out and moving the game back). Undone: `outgoing` goes
///   back to `game`.
/// - `game` and `outgoing`, no `incoming`: the other tree is in place and
///   any number of the player's files are carried. Finished: the rest are
///   carried.
/// - All three: a build was staged at `game.new` since. It is left alone and
///   the other two read as above (for a switch the third case, for a revert
///   the first).
///
/// So it rolls forward exactly when the incoming tree already sits at
/// `game`, and back otherwise: before that point a single rename puts things
/// back, after it only carrying the player's files (or moving them into
/// [`kept_dir`]) remains, and the journal lists every one of them. Any other
/// layout is not one an interrupted operation leaves, and nothing is changed.
///
/// An operation that found a tree in `outgoing` moved it to [`retired_dir`]
/// before moving the game in use there (its journal says so). Undoing puts
/// that tree back in `outgoing`; finishing deletes it after the journal is
/// removed, its demos and screenshots first. When the journal says so and
/// nothing is at [`retired_dir`], the operation stopped before moving it, or
/// a roll back had put it back: all three trees must then be there, and it
/// is undone.
///
/// Before anything moves, the tree that is to be in use must have a valid
/// record, and each file in the journal must be in exactly one of its two
/// places: still in the tree that was in use, or already carried (or kept).
/// Finishing moves the ones not moved yet, undoing puts the moved ones back,
/// so a recovery that is itself interrupted resumes the same way.
///
/// # Errors
///
/// [`SwitchError::BadJournal`] when the journal can't be read or is not a
/// valid plan, and [`SwitchError::Unresolved`] when the trees or a file are
/// not where any step leaves them (a file in neither place, or in both),
/// both before anything is touched; [`SwitchError::NotRecovered`] when a step
/// fails part-way. The journal is kept in every case, so a later call can try
/// again.
pub fn recover(inside: &Closed<'_>) -> Result<Recovered, SwitchError> {
    recover_checked(inside.root(), move_entry, &|| recheck(inside))
}

/// The trees a pending journal at `root` names: [`game_dir`] and the two
/// folders its operation moves trees between. `Ok(None)` when there is no
/// journal.
///
/// # Errors
///
/// When the journal can't be read or is not a valid plan (see [`recover`]).
pub(crate) fn journal_trees(root: &Path) -> io::Result<Option<[PathBuf; 3]>> {
    let Some(journal) = Journal::load(&journal_path(root))? else {
        return Ok(None);
    };
    journal.checked_moves()?;
    let trees = Trees::new(root, journal.operation);
    Ok(Some([trees.game, trees.incoming, trees.outgoing]))
}

/// Whether the file at `relative` (a `/`-separated path from the tree's root)
/// belongs to the anti-cheat, which the server sends again for every build.
///
/// Only files directly in `System/` count. Their names, without extension and
/// compared without regard to ASCII case, are either `NPLoader` followed by
/// anything (`NPLoader_v27.u`, `NPLoaderLL_v27.dll`, `NPLoaderLLU_v27.u`,
/// `NPLoader.ini`), or `ACE` / `IACE` followed by nothing or by `v` and a
/// digit (`ACE.ini`, `ACEv14g_C.u`, `ACEv14g_C.dll`, `ACEv14g_Cdll.u`,
/// `IACEv14.u`). A plain `ACE` prefix would also drop a mod that merely starts
/// with those letters (`Acetone.u`); ACE's packages always carry their version
/// right after the name, so requiring it keeps such mods without missing a
/// future ACE release.
fn is_anti_cheat(relative: &str) -> bool {
    let Some(name) = relative
        .get(..7)
        .filter(|dir| dir.eq_ignore_ascii_case("System/"))
        .map(|_| &relative[7..])
    else {
        return false;
    };
    if name.contains('/') {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    if stem.starts_with("nploader") {
        return true;
    }
    match stem
        .strip_prefix("iace")
        .or_else(|| stem.strip_prefix("ace"))
    {
        Some("") => true,
        Some(rest) => {
            let mut chars = rest.chars();
            chars.next() == Some('v') && chars.next().is_some_and(|c| c.is_ascii_digit())
        }
        None => false,
    }
}

/// The folders the player's demos and screenshots are in, as `/`-separated
/// prefixes of a path from the tree's root: `Demos/` at the top, where the
/// settings preset records demos, and `System/Screenshots/`, where the game
/// saves `ShotNNNNN.png`.
const DEMOS_AND_SCREENSHOTS: [&str; 2] = ["Demos/", "System/Screenshots/"];

/// The file name ending of a demo, compared without regard to ASCII case:
/// the game's `demorec` command writes one wherever it is told to, `System/`
/// when no folder is named.
const DEMO_ENDING: &str = ".dem";

/// Whether the file at `relative` (a `/`-separated path from the tree's root)
/// is one of the player's recordings by its path: anywhere inside one of
/// [`DEMOS_AND_SCREENSHOTS`], or named with [`DEMO_ENDING`] anywhere in the
/// tree, compared without regard to ASCII case. The launcher never deletes
/// these (see the module notes); only a normal file is carried as one
/// ([`normal_file`]), which the caller looks at.
fn is_recording(relative: &str) -> bool {
    let in_folder = DEMOS_AND_SCREENSHOTS.iter().any(|folder| {
        relative.len() > folder.len()
            && relative
                .get(..folder.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(folder))
    });
    let name = relative.rsplit('/').next().unwrap_or(relative);
    let demo = name
        .len()
        .checked_sub(DEMO_ENDING.len())
        .and_then(|start| name.get(start..))
        .is_some_and(|ending| ending.eq_ignore_ascii_case(DEMO_ENDING));
    in_folder || demo
}

/// The folders an operation moves trees between, under one install root.
struct Trees {
    /// [`game_dir`].
    game: PathBuf,
    /// Where the tree the operation moves into place is.
    incoming: PathBuf,
    /// Where it keeps the tree in use.
    outgoing: PathBuf,
    /// [`retired_dir`], where a tree found in `outgoing` waits to be deleted.
    retired: PathBuf,
}

impl Trees {
    fn new(root: &Path, operation: Operation) -> Self {
        let (incoming, outgoing) = operation.roles();
        Self {
            game: game_dir(root),
            incoming: root.join(incoming),
            outgoing: root.join(outgoing),
            retired: retired_dir(root),
        }
    }
}

/// Move the tree `operation` brings in into place at `<root>/game`, keeping
/// the tree in use where `operation` keeps it and carrying the player's files
/// across. `rename` makes one try of every move, including the ones that
/// undo a failed switch, so tests can make any of them fail; each move is
/// retried while Windows holds it ([`commit::retrying`]). It must never move
/// a file over another (see [`move_once`]).
#[cfg(test)]
fn replace<F>(root: &Path, operation: Operation, rename: F) -> Result<SwitchSummary, SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    replace_with(
        root,
        operation,
        MayReplace::Any,
        rename,
        Journal::save,
        &unchecked,
    )
}

/// [`replace`], with `save` writing the journal so tests can make that fail
/// too, and `may` saying which previous build a switch may replace. A switch
/// that may replace only the one agreed to checks that the folder at
/// `game.old` is still that one right before the journal is saved and right
/// before each try of each move out of it: its demos and screenshots, then
/// the tree itself. Found changed, nothing of the tree there moves,
/// everything done is undone, the journal is dropped, and the error is the
/// one [`agreed`] gives for the tree there now.
fn replace_with<F, S>(
    root: &Path,
    operation: Operation,
    may: MayReplace<'_>,
    rename: F,
    save: S,
    still: Still<'_>,
) -> Result<SwitchSummary, SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
    S: FnOnce(&Journal, &Path) -> io::Result<()>,
{
    replace_listed(root, operation, may, rename, save, still, &|| true)
}

/// [`replace_with`], with `listed` saying whether PG's list of files the
/// operation was approved against is still the one offered: asked right
/// before the journal is saved, and inside each try of every move before
/// the first irreversible one (an earlier tree's demos and screenshots
/// carried, the previous build retired, or the game in use moved aside),
/// as the last thing before the move. A no there moves nothing, undoes
/// what that try wrote (the journal, the note, a mark) and is
/// [`SwitchError::ListChanged`].
fn replace_listed<F, S>(
    root: &Path,
    operation: Operation,
    may: MayReplace<'_>,
    rename: F,
    save: S,
    still: Still<'_>,
    listed: &dyn Fn() -> bool,
) -> Result<SwitchSummary, SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
    S: FnOnce(&Journal, &Path) -> io::Result<()>,
{
    let once = std::cell::RefCell::new(rename);
    let mut rename = |from: &Path, to: &Path| commit::retrying(|| (once.borrow_mut())(from, to));
    // `withdrawn` remembers a no of `listed`.
    let withdrawn = std::cell::Cell::new(false);
    let offered = || {
        if listed() {
            Ok(())
        } else {
            withdrawn.set(true);
            Err(io::Error::other("PG's list of files changed"))
        }
    };
    let refused = |e: SwitchError| {
        if withdrawn.get() {
            SwitchError::ListChanged
        } else {
            e
        }
    };
    let journal_file = journal_path(root);
    if exists(&journal_file).map_err(SwitchError::NotStarted)? {
        return Err(SwitchError::Interrupted {
            journal: journal_file,
        });
    }
    // Copies an earlier operation displaced are left only when deleting
    // them failed after it was done: the launcher's folder goes now, before
    // anything else changes; one it didn't make stops the operation.
    clear_displaced(root)?;
    let trees = Trees::new(root, operation);
    let game: &Path = &trees.game;
    let incoming: &Path = &trees.incoming;
    let outgoing: &Path = &trees.outgoing;
    let new_record = BuildRecord::load(incoming).map_err(|source| SwitchError::Incoming {
        path: incoming.to_path_buf(),
        source,
    })?;
    match fs::symlink_metadata(game) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // A tree moving into place has its record, which is all the
            // proof of it needed from here on.
            still()?;
            if operation == Operation::Switch {
                remove_mark(&staging_mark(root));
            }
            commit::retrying(|| {
                offered()?;
                (once.borrow_mut())(incoming, game)
            })
            .map_err(|e| {
                refused(SwitchError::NotStarted(annotate(
                    e,
                    "move the new build into place",
                    incoming,
                )))
            })?;
            return Ok(SwitchSummary {
                carried: 0,
                left_behind: 0,
                kept: Vec::new(),
                set_aside: None,
                anti_cheat_dropped: 0,
                old_tag: None,
                new_tag: new_record.tag,
            });
        }
        Err(e) => {
            return Err(SwitchError::NotStarted(annotate(
                e,
                "inspect the game folder",
                game,
            )))
        }
    }
    let old_record = BuildRecord::load(game).map_err(|source| SwitchError::Current {
        path: game.to_path_buf(),
        source,
    })?;
    // The tree in `outgoing` is deleted once this operation is done, so
    // before anything changes it has to be one the launcher made: a previous
    // build has its record; a build staged since, which going back retires,
    // has its record or the launcher's note.
    let leftover = exists(outgoing).map_err(SwitchError::NotStarted)?;
    let mut replaced = None;
    if leftover {
        plain_dir(outgoing)?;
        match operation {
            Operation::Switch => replaced = Some(previous_build(outgoing)?),
            Operation::Revert => staged_by_launcher(root, outgoing)?,
        }
    }
    // The previous build a switch replaces is the one the player agreed to,
    // asked before its demos and screenshots move or anything else changes.
    agreed(root, replaced, may)?;
    // A clean tree gets only the player's recordings on its way in. On its
    // way out the rest of what the player made on it is set aside in
    // `kept`, so the tree left at `game.new` holds only its build and the
    // tree gone back to stays as it was. The plan goes into the journal
    // like any other.
    let scope = match operation {
        Operation::Switch if new_record.clean_install => Scope::Recordings,
        Operation::Revert if old_record.clean_install => Scope::SetAside,
        Operation::Switch | Operation::Revert => Scope::Everything,
    };
    // Every link this operation moves has to be one the launcher can move
    // aside as the link itself, asked before anything changes or the
    // journal is written: the links of the tree in use it carries or keeps,
    // and those of the tree in `outgoing`, which is deleted once it is done.
    links_carried_movable(root, game, &old_record, incoming, scope)
        .and_then(|()| {
            if leftover {
                links_movable(outgoing)
            } else {
                Ok(())
            }
        })
        .map_err(SwitchError::NotStarted)?;
    // Whether the previous build to replace is still the one agreed to,
    // asked again right before each try of each move out of it; `changed`
    // remembers a no. PG's list is asked last, right before the move.
    let only = match (operation, may) {
        (Operation::Switch, MayReplace::Only(Some(agreed))) if leftover => Some(agreed),
        _ => None,
    };
    let changed = std::cell::Cell::new(false);
    let approved = || {
        match only {
            Some(agreed) if !agreed.is_at(outgoing) => {
                changed.set(true);
                return Err(io::Error::other(
                    "the previous build is not the one agreed to any more",
                ));
            }
            _ => {}
        }
        offered()
    };
    // The refusal for a no of `approved`.
    let not_approved = || {
        if changed.get() {
            no_longer_agreed(root)
        } else {
            SwitchError::ListChanged
        }
    };
    let mut guarded = |from: &Path, to: &Path| {
        commit::retrying(|| {
            approved()?;
            (once.borrow_mut())(from, to)
        })
    };
    let mut retire = |from: &Path, to: &Path| {
        commit::retrying(|| {
            approved()?;
            let made = mark_tree(from, &retiring_mark(root))?;
            // Marking writes to disk: asked again with nothing between this
            // and the move. Found changed, only what this try wrote goes.
            if let Err(e) = approved() {
                remove_mark(&retiring_mark(root));
                if let Some(nonce) = made {
                    remove_made_sentinel(&sentinel(from), &nonce);
                }
                return Err(e);
            }
            (once.borrow_mut())(from, to)
        })
    };
    // A tree moving into place has its record, which is all the proof of it
    // needed from here on.
    if operation == Operation::Switch {
        remove_mark(&staging_mark(root));
    }
    // A tree an earlier operation did not finish deleting goes first. The
    // tree in `outgoing` stays until this operation is done, but gives its
    // demos and screenshots to the game in use now, which carries them on
    // with the rest. PG's list is asked before each of those moves.
    {
        let still = || {
            still()?;
            offered().map_err(|_| SwitchError::ListChanged)
        };
        let mut offered_rename = |from: &Path, to: &Path| {
            commit::retrying(|| {
                offered()?;
                (once.borrow_mut())(from, to)
            })
        };
        clear_retired(root, Some(game), &mut offered_rename, &still).map_err(refused)?;
    }
    if leftover {
        let still = || {
            still()?;
            approved().map_err(SwitchError::NotStarted)
        };
        let salvaged = salvage(root, outgoing, Some(game), &mut guarded, &still);
        if changed.get() || withdrawn.get() {
            return Err(not_approved());
        }
        salvaged?;
    }
    let plan = plan(root, game, Some(&old_record), Some(incoming), scope)
        .map_err(SwitchError::NotStarted)?;
    let note = NoteChange::of(root, operation);
    let mut journal = Journal::new(operation, leftover, &plan.moves, &plan.displaced)
        .map_err(SwitchError::NotStarted)?;
    journal.note = Some(note.clone());
    // The walk and the deletions above take time: the boundary's checks are
    // asked again right before the first move.
    still()?;
    if approved().is_err() {
        return Err(not_approved());
    }
    // From here until the trees are whole again, done or undone, the journal
    // lets the next start put them in order. Nothing has moved yet.
    if let Err(e) = save(&journal, root) {
        drop_journal(root);
        return Err(SwitchError::NotStarted(e));
    }
    // The note says now what it says once the operation is done; undoing it
    // puts the one before back. One that can't be put back keeps the
    // journal, and the next start puts it back.
    if let Err(e) = set_note(root, note.after.as_deref()) {
        match set_note(root, note.before.as_deref()) {
            Ok(()) => drop_journal(root),
            Err(back) => tracing::warn!("{back}"),
        }
        return Err(SwitchError::NotStarted(e));
    }

    let mut done = Done::default();
    // Without a previous build to retire, moving the game in use aside is
    // the first move: approved inside each try, as the last thing before.
    let mut aside = |from: &Path, to: &Path| {
        commit::retrying(|| {
            approved()?;
            (once.borrow_mut())(from, to)
        })
    };
    let first = if leftover {
        FirstMove::Retire(&mut retire)
    } else {
        FirstMove::Aside(&mut aside)
    };
    match move_trees(
        root,
        &trees,
        first,
        &plan.moves,
        &plan.displaced,
        &mut done,
        &mut rename,
    ) {
        Ok(()) => {
            finish(root, game, &mut rename, still);
            // Any build staged before is gone or in use, or is the tree just
            // moved aside, which has its record.
            remove_mark(&staging_mark(root));
            let kept_root = kept_dir(root);
            // Where the clean tree's files went: its one folder, or the kept
            // folder when names that differ only in case needed more.
            let set_aside = (scope == Scope::SetAside)
                .then(|| kept_folder(root, &plan.moves))
                .flatten();
            let kept: Vec<KeptFile> = plan
                .moves
                .into_iter()
                .filter(|planned| planned.kept)
                .map(|planned| KeptFile {
                    original: planned.from,
                    kept_at: kept_root.join(planned.to),
                })
                .collect();
            Ok(SwitchSummary {
                carried: plan.carried,
                left_behind: kept.len(),
                kept,
                set_aside,
                anti_cheat_dropped: plan.anti_cheat_dropped,
                old_tag: Some(old_record.tag),
                new_tag: new_record.tag,
            })
        }
        Err(error) => {
            // A link the carry moved as something else (what it points to)
            // is left where it is: undoing would move that on with the tree
            // it is in. The journal stays, so nothing is deleted until the
            // player has put it back and the next start finishes the job.
            if is_misplaced_link(&error) {
                return Err(SwitchError::NotRestored {
                    error,
                    rollback: io::Error::other(
                        "nothing was moved back, so that nothing of the link or of what it \
                         points to is lost",
                    ),
                    previous: trees.outgoing.clone(),
                    incoming: trees.game.clone(),
                    stranded: done.carried.into_iter().map(|(_, to)| to).collect(),
                });
            }
            let error = roll_back(error, &trees, done, &mut rename);
            if changed.get() {
                // Nothing of the tree at `outgoing` moved: it is not the one
                // marked, if one was, and keeps its own sentinel.
                remove_mark(&retiring_mark(root));
            } else if leftover && !trees.retired.exists() {
                // A tree marked to be deleted is back where it was: it is
                // not waiting to be deleted any more.
                unmark(root, &trees.outgoing);
            }
            // Undone, the journal has nothing left to say; not undone, it lets
            // `recover` finish the job.
            if matches!(
                error,
                SwitchError::NotStarted(_) | SwitchError::RolledBack(_)
            ) {
                // Undone, the note about the previous build is the one before
                // again; until it is, the journal stays for the next start.
                match set_note(root, note.before.as_deref()) {
                    Ok(()) => {
                        drop_journal(root);
                        // Undone, the launcher's folder for displaced copies
                        // holds nothing any more.
                        if let Err(e) = clear_displaced(root) {
                            tracing::warn!("{e}");
                        }
                    }
                    Err(e) => tracing::warn!("{e}"),
                }
            }
            // Undone with the journal gone: asked again, as before anything
            // moved.
            if (changed.get() || withdrawn.get()) && !journal_path(root).exists() {
                return Err(not_approved());
            }
            Err(error)
        }
    }
}

/// The first move of [`move_trees`], each try checked by the closure.
enum FirstMove<'a, G, H> {
    /// Retire the tree found in `outgoing` (marking it first).
    Retire(&'a mut G),
    /// No tree in `outgoing`: move the game in use there.
    Aside(&'a mut H),
}

/// Move the trees of an operation and carry `moves`, noting each step in
/// `done` so it can be undone: the tree found in `outgoing` (with `first`,
/// which marks it first, when there is one) to [`retired_dir`], the game in
/// use to `outgoing` (with `first` when nothing was in `outgoing`), the
/// incoming tree to `game`, its copies that give way to the player's to
/// [`DISPLACED`], then the player's files.
fn move_trees<F, G, H>(
    root: &Path,
    trees: &Trees,
    first: FirstMove<'_, G, H>,
    moves: &[Move],
    displaced: &[PathBuf],
    done: &mut Done,
    rename: &mut F,
) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
    G: FnMut(&Path, &Path) -> io::Result<()>,
    H: FnMut(&Path, &Path) -> io::Result<()>,
{
    let moved_aside = match first {
        FirstMove::Retire(retire) => {
            retire(&trees.outgoing, &trees.retired)
                .map_err(|e| annotate(e, "move the previous build away", &trees.outgoing))?;
            done.retired = true;
            rename(&trees.game, &trees.outgoing)
        }
        FirstMove::Aside(aside) => aside(&trees.game, &trees.outgoing),
    };
    moved_aside.map_err(|e| annotate(e, "move the game in use aside", &trees.game))?;
    done.moved_aside = true;
    rename(&trees.incoming, &trees.game)
        .map_err(|e| annotate(e, "move the new build into place", &trees.incoming))?;
    done.moved_in = true;
    displace(&trees.game, root, displaced, done, rename)?;
    carry(&trees.outgoing, &trees.game, root, moves, done, rename)
}

/// Delete [`DISPLACED`] under `root`, if it is there: the folder the launcher
/// made for the incoming build's own copies an operation displaced. Only a
/// folder [`displaced_mark`] vouches for is deleted, as [`clear_retired`]
/// does; any other, or a link, is refused and left as it is. Called only
/// with no journal pending, or once the journal is gone.
fn clear_displaced(root: &Path) -> Result<(), SwitchError> {
    let dir = root.join(DISPLACED);
    let mark = displaced_mark(root);
    if !displaced_is_ours(root)? {
        remove_mark(&mark);
        return Ok(());
    }
    delete_marked(root, &dir, &mut move_entry).map_err(SwitchError::Discard)?;
    remove_mark(&mark);
    Ok(())
}

/// Whether [`DISPLACED`] is under `root` (`false` when it is not), refusing
/// it unless it is a plain folder [`displaced_mark`] vouches for. Asked
/// before anything is read from, moved out of or deleted in it.
fn displaced_is_ours(root: &Path) -> Result<bool, SwitchError> {
    let dir = root.join(DISPLACED);
    if !exists(&dir).map_err(SwitchError::NotStarted)? {
        return Ok(false);
    }
    plain_dir(&dir)?;
    if !vouched(&dir, &displaced_mark(root)) {
        return Err(SwitchError::Refused {
            path: dir,
            reason: "the launcher didn't put it there, so it was left as it is; move or rename it, then try again"
                .to_string(),
        });
    }
    Ok(true)
}

/// Create [`DISPLACED`] under `root` as the launcher's: the note
/// ([`displaced_mark`]) first, then the folder, then its [`sentinel`]
/// holding the same nonce ([`mark_displaced`]), each on disk before the next
/// step. A folder already there is used only when it is the launcher's
/// ([`displaced_is_ours`]). One the note vouches for only because it is
/// empty (a stop between making it and marking it) gets its sentinel first:
/// once files go into it, nothing else could show it is the launcher's.
fn begin_displaced(root: &Path) -> io::Result<()> {
    begin_displaced_with(root, &|_| Ok(()))
}

/// [`begin_displaced`], with `cut` asked at each step so tests can stop it
/// there.
fn begin_displaced_with(root: &Path, cut: &dyn Fn(&str) -> io::Result<()>) -> io::Result<()> {
    let dir = root.join(DISPLACED);
    match displaced_is_ours(root) {
        Ok(true) => {
            let want = read_nonce(&displaced_mark(root));
            if read_nonce(&sentinel(&dir)) == want {
                return Ok(());
            }
            let empty = fs::read_dir(&dir)
                .map_err(|e| annotate(e, "list", &dir))?
                .next()
                .is_none();
            return match want {
                Some(nonce) if empty => mark_displaced(root, &dir, &nonce, cut),
                _ => Err(annotate(
                    io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "the launcher can't show it made this folder",
                    ),
                    "use folder",
                    &dir,
                )),
            };
        }
        Ok(false) => {}
        Err(e) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, e.to_string())),
    }
    let nonce = nonce();
    write_nonce(&displaced_mark(root), &nonce)?;
    fs::create_dir(&dir).map_err(|e| annotate(e, "create folder", &dir))?;
    cut("made")?;
    mark_displaced(root, &dir, &nonce, cut)
}

/// Give the empty folder at `dir` its [`sentinel`] holding `nonce`: written
/// whole into a temporary file in `root` and flushed, then moved in without
/// replacing anything. A stop at any point leaves the folder empty or with
/// its whole sentinel, never with a part of one that proves nothing.
fn mark_displaced(
    root: &Path,
    dir: &Path,
    nonce: &str,
    cut: &dyn Fn(&str) -> io::Result<()>,
) -> io::Result<()> {
    let target = sentinel(dir);
    let mut tmp = tempfile::Builder::new()
        .prefix(DISPLACED_MARK)
        .suffix(".tmp")
        .tempfile_in(root)
        .map_err(|e| annotate(e, "write mark", &target))?;
    cut("marking")?;
    tmp.write_all(nonce.as_bytes())
        .map_err(|e| annotate(e, "write mark", &target))?;
    let tmp = commit::finish(tmp).map_err(|e| annotate(e, "write mark", &target))?;
    commit::persist_new(tmp, &target).map_err(|e| annotate(e, "write mark", &target))?;
    sync_dir(dir)
}

/// Close an operation that is done: remove its journal, and only then delete
/// the tree it moved to [`retired_dir`], if any. The operation stands either
/// way, so a failure is logged rather than reported in place of its outcome:
/// a journal left behind describes trees that are whole and [`recover`]
/// finishes it, and a tree left at [`retired_dir`] is deleted by the next
/// operation.
fn finish<F>(root: &Path, game: &Path, rename: &mut F, still: Still<'_>)
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    if let Err(e) = remove_journal(root) {
        tracing::warn!("{e}");
        return;
    }
    if let Err(e) = clear_displaced(root) {
        tracing::warn!("{e}");
    }
    if let Err(e) = clear_retired(root, Some(game), rename, still) {
        tracing::warn!("{e}");
    }
}

/// One of the player's files to move, by relative paths.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Move {
    /// Where it is in the tree that was in use.
    from: PathBuf,
    /// Where it goes: in the tree moved into place, or, when `kept`, in
    /// [`kept_dir`].
    to: PathBuf,
    /// Whether it is kept aside because it can't go to its own path.
    kept: bool,
    /// Whether it moves as one of the player's recordings, which moves only
    /// as a normal file ([`normal_file`]): looked at again inside each try
    /// of its move ([`carry`]). Planned only where recordings are picked
    /// out ([`Scope::Recordings`], [`Scope::SetAside`]); a move of
    /// [`Scope::Everything`] moves whatever is there, as it is.
    recording: bool,
    /// Whether its folder's listing said it is a link when the move was
    /// planned ([`Entry::link`]): it moves, and is put back, only as the
    /// link itself ([`Moving::Link`]).
    link: bool,
}

impl Move {
    /// Where it goes, as the folder to create its parents from and the path
    /// from there, when the tree moved into place is at `tree`.
    fn target<'a>(&'a self, tree: &'a Path, root: &'a Path) -> (&'a Path, PathBuf) {
        if self.kept {
            (root, Path::new(KEPT).join(&self.to))
        } else {
            (tree, self.to.clone())
        }
    }

    /// Where it goes, when the tree moved into place is at `tree`.
    fn destination(&self, tree: &Path, root: &Path) -> PathBuf {
        let (base, relative) = self.target(tree, root);
        base.join(relative)
    }
}

/// The player's files to move and what was dropped.
#[derive(Debug, Default)]
struct Plan {
    /// Every file to carry or keep, in the order they move.
    moves: Vec<Move>,
    /// How many of `moves` are carried rather than kept.
    carried: usize,
    anti_cheat_dropped: usize,
    /// The incoming build's own copies, as built, of files of
    /// [`crate::ut99::record::REWRITTEN_FILES`] the player changed, by their
    /// path in that tree: they give way to the player's copy, carried to
    /// their path. Each is moved to [`DISPLACED`] after the trees moved and
    /// before the carries, in the journal like them, and deleted once the
    /// operation is done.
    displaced: Vec<PathBuf>,
}

/// Which of the player's files a [`Plan`] moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// All of them.
    Everything,
    /// Only the recordings (see [`is_recording`]) that are normal files.
    Recordings,
    /// The recordings that are normal files carried; every other file of
    /// the player's kept in a folder of [`kept_dir`] of its own, named after
    /// the tree (`<tag>-clean-reinstall-<n>`), whatever the incoming tree
    /// has. A settings file still exactly as the preset placed it
    /// ([`BuildRecord::placed_as_is`]) is the launcher's and stays.
    SetAside,
}

/// Work out which of the player's files in the tree at `current` go into the
/// tree at `incoming`, and where. The player's files are the ones `record`
/// does not own (all of them without a record), but the record itself and,
/// but for [`Scope::Recordings`], the anti-cheat's. The ones that
/// can't go to their own path, all of them when there is no `incoming`, and
/// those [`Scope::SetAside`] does not carry are kept in [`kept_dir`] under
/// `root`.
fn plan(
    root: &Path,
    current: &Path,
    record: Option<&BuildRecord>,
    incoming: Option<&Path>,
    scope: Scope,
) -> io::Result<Plan> {
    let new = incoming.map(walk).transpose()?;
    let has_incoming = new.is_some();
    let new = new.unwrap_or_default();
    let mut new_files: HashSet<String> = new.files.iter().map(|f| fold(&f.key)).collect();
    // The incoming build's own rewritten files, by folded path, with their
    // key as spelled there.
    let new_rewritten: HashMap<String, &Entry> = new
        .files
        .iter()
        .filter(|f| is_rewritten(&f.key))
        .map(|f| (fold(&f.key), f))
        .collect();
    let new_record = match incoming {
        Some(tree) if !new_rewritten.is_empty() => BuildRecord::load(tree).ok(),
        _ => None,
    };
    let mut new_dirs: HashMap<String, PathBuf> = new
        .dirs
        .into_iter()
        .map(|d| (fold(&d.key), d.path))
        .collect();
    let tag = record.map_or("", |record| record.tag.as_str());
    let stem = match scope {
        Scope::SetAside => format!("{tag}-clean-reinstall"),
        Scope::Everything | Scope::Recordings => tag.to_string(),
    };
    let mut kept = KeptFolders::new(kept_dir(root), &stem);
    let mut plan = Plan::default();
    // The launcher's notes of what it placed, read once for the whole walk.
    let noted = match scope {
        Scope::SetAside => super::record::noted_in(current),
        Scope::Everything | Scope::Recordings => Default::default(),
    };
    for file in walk(current)?.files {
        if is_launcher_marker(&file.key) {
            continue;
        }
        // Where recordings are picked out, a recording is a normal file at a
        // recording's path; a link there, even to one, is not.
        let recording = scope != Scope::Everything
            && is_recording(&file.key)
            && !file.link
            && normal_file(&current.join(&file.path))?;
        // Only recordings: any other file is not even looked at, so a build
        // file that can't be read stops nothing.
        if scope == Scope::Recordings && !recording {
            continue;
        }
        if let Some(record) = record {
            if record.owns_as_built(current, &file.key)? {
                continue;
            }
            // Set aside only what the player made: a settings file still
            // exactly as the launcher placed it stays with its build.
            if scope == Scope::SetAside
                && !recording
                && record.placed_as_noted(&noted, current, &file.key)?
            {
                continue;
            }
        }
        if !recording && is_anti_cheat(&file.key) {
            plan.anti_cheat_dropped += 1;
            continue;
        }
        // Whether the file may go into the incoming tree at all.
        let carried = scope != Scope::SetAside || recording;
        let mut displacing = None;
        // The player's copy of a rewritten file wins over the incoming
        // build's own copy as built, which is the launcher's, not the
        // player's: that one gives way. A copy the player changed there too
        // stays, and this one is kept aside as any other.
        if let (true, Some(theirs), Some(tree), Some(new_record)) = (
            carried,
            new_rewritten.get(&fold(&file.key)),
            incoming,
            new_record.as_ref(),
        ) {
            if new_record.owns_as_built(tree, &theirs.key)? {
                new_files.remove(&fold(&file.key));
                displacing = Some(theirs.path.clone());
            }
        }
        let to = if has_incoming && carried {
            destination(&file.path, &mut new_files, &mut new_dirs)
        } else {
            None
        };
        // Only a copy that makes room for the player's goes.
        if to.is_some() {
            plan.displaced.extend(displacing);
        }
        let planned = match to {
            Some(to) => {
                plan.carried += 1;
                Move {
                    from: file.path,
                    to,
                    kept: false,
                    recording,
                    link: file.link,
                }
            }
            None => Move {
                to: kept.place(&file.path, &file.key)?,
                from: file.path,
                kept: true,
                recording,
                link: file.link,
            },
        };
        plan.moves.push(planned);
    }
    Ok(plan)
}

/// The folders in [`kept_dir`] one operation keeps the player's files in, as
/// described there. Usually one; a file whose path (compared without regard
/// to case, see [`fold`]) is already taken in every folder so far opens the
/// next, so two of the player's files that differ only in case never share a
/// path.
struct KeptFolders {
    /// [`kept_dir`].
    kept: PathBuf,
    /// The folder names' part before the number.
    stem: String,
    /// Each folder handed out, with the folded paths placed in it.
    folders: Vec<(String, HashSet<String>)>,
    /// The number to try next.
    next: u64,
}

impl KeptFolders {
    /// The folders for keeping files of the tree whose patch tag is `tag`.
    fn new(kept: PathBuf, tag: &str) -> Self {
        let mut stem: String = tag
            .chars()
            .take(64)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if stem.is_empty() {
            stem.push_str("build");
        }
        Self {
            kept,
            stem,
            folders: Vec::new(),
            next: 1,
        }
    }

    /// Where the file at `relative` (`key` as a `/`-separated string) goes,
    /// relative to [`kept_dir`]: `<folder>/<relative>`.
    fn place(&mut self, relative: &Path, key: &str) -> io::Result<PathBuf> {
        let lower = fold(key);
        for (name, taken) in &mut self.folders {
            if !taken.contains(&lower) {
                taken.insert(lower);
                return Ok(Path::new(name).join(relative));
            }
        }
        let name = loop {
            let name = format!("{}-{}", self.stem, self.next);
            self.next += 1;
            if !exists(&self.kept.join(&name))? {
                break name;
            }
        };
        let to = Path::new(&name).join(relative);
        self.folders.push((name, HashSet::from([lower])));
        Ok(to)
    }
}

/// Where the file at `relative` goes in the new tree, reusing the spelling of
/// folders it already has (and of folders earlier files will create), or
/// `None` when the new tree has something at that path or a file where one
/// of its folders would be, names compared by [`fold`]. `files` holds the new
/// tree's files and gains each destination handed out, so two files that
/// differ only in case (possible on a case-sensitive file system) are never
/// both sent to the same path.
fn destination(
    relative: &Path,
    files: &mut HashSet<String>,
    dirs: &mut HashMap<String, PathBuf>,
) -> Option<PathBuf> {
    let mut components: Vec<String> = relative
        .components()
        .map(|c| fold(&c.as_os_str().to_string_lossy()))
        .collect();
    let name = components.pop()?;
    let mut key = String::new();
    let mut to = PathBuf::new();
    for (lower, component) in components.iter().zip(relative.components()) {
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(lower);
        if files.contains(&key) {
            return None;
        }
        to = dirs
            .entry(key.clone())
            .or_insert_with(|| to.join(component))
            .clone();
    }
    if !key.is_empty() {
        key.push('/');
    }
    key.push_str(&name);
    if files.contains(&key) || dirs.contains_key(&key) {
        return None;
    }
    let to = to.join(relative.file_name()?);
    files.insert(key);
    Some(to)
}

/// What an operation has moved so far, for undoing it.
#[derive(Debug, Default)]
struct Done {
    /// The tree found in `outgoing` has been moved to [`retired_dir`].
    retired: bool,
    /// The game in use has been moved to `outgoing`.
    moved_aside: bool,
    /// The incoming tree has been renamed to `<root>/game`.
    moved_in: bool,
    /// Where each of `carried` that is a link is now: undone, it moves back
    /// only as the link itself.
    links: HashSet<PathBuf>,
    /// `(where it was, where it is)` of every carried or kept file, in
    /// order.
    carried: Vec<(PathBuf, PathBuf)>,
    /// Folders created in the incoming tree or in [`kept_dir`], in order.
    created: Vec<PathBuf>,
}

/// Move the file at `from_rel` in the tree at `from_tree` to `to_rel` under
/// `base`, creating its folders there, noting the move and the folders in
/// `done`. Never through a link or junction ([`links`]).
fn move_one<F>(
    from_tree: &Path,
    from_rel: &Path,
    base: &Path,
    to_rel: &Path,
    step: &str,
    done: &mut Done,
    rename: &mut F,
) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let from = from_tree.join(from_rel);
    links::plain_below(from_tree, from.parent().unwrap_or(from_tree))
        .map_err(|e| annotate(e, step, &from))?;
    links::plain_folder(base).map_err(|e| annotate(e, "create folder", base))?;
    if let Some(parent) = to_rel.parent() {
        let mut dir = base.to_path_buf();
        for component in parent.components() {
            dir.push(component);
            if !links::plain_folder(&dir).map_err(|e| annotate(e, "create folder", &dir))? {
                fs::create_dir(&dir).map_err(|e| annotate(e, "create folder", &dir))?;
                done.created.push(dir.clone());
            }
        }
    }
    let to = base.join(to_rel);
    rename(&from, &to).map_err(|e| annotate(e, step, &from))?;
    done.carried.push((from, to));
    Ok(())
}

/// Move the incoming build's own copies `displaced` (paths in the tree at
/// `tree`) to [`DISPLACED`] under `root`, so the player's copies can take
/// their place.
fn displace<F>(
    tree: &Path,
    root: &Path,
    displaced: &[PathBuf],
    done: &mut Done,
    rename: &mut F,
) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    if !displaced.is_empty() {
        begin_displaced(root)?;
    }
    for relative in displaced {
        let to_rel = Path::new(DISPLACED).join(relative);
        move_one(
            tree,
            relative,
            root,
            &to_rel,
            "make room for your file",
            done,
            rename,
        )?;
    }
    Ok(())
}

/// Carry the planned files from the tree at `from_tree` into `to_tree`, or
/// keep them in [`kept_dir`] under `root`. No file is moved out of or into a
/// folder that is a link or junction ([`links`]): the move that would is an
/// error, as on a locked file. A recording ([`Move::recording`]) moves only
/// while it is a normal file: while it moves, every try of [`move_once`]
/// looks at it as the last thing before the move ([`MovingGuard`]).
fn carry<F>(
    from_tree: &Path,
    to_tree: &Path,
    root: &Path,
    moves: &[Move],
    done: &mut Done,
    rename: &mut F,
) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    for planned in moves {
        let (base, to_rel) = planned.target(to_tree, root);
        let step = if planned.kept {
            "keep your file aside"
        } else {
            "carry over your file"
        };
        let from = from_tree.join(&planned.from);
        // A link, by its folder's listing when the move was planned, moves
        // only as itself: shown to be the link before it moves (again inside
        // each try, [`move_once`]), and found at its new place as the link
        // afterwards ([`kept_as_link`]).
        let identity = if planned.link {
            Some(link_itself(&from)?)
        } else {
            None
        };
        let _moving = MovingGuard::start(match (planned.link, planned.recording) {
            (true, _) => Moving::Link,
            (false, true) => Moving::Recording,
            (false, false) => Moving::Anything,
        });
        move_one(from_tree, &planned.from, base, &to_rel, step, done, rename)?;
        if let Some(identity) = identity {
            let at = base.join(&to_rel);
            done.links.insert(at.clone());
            kept_as_link(&from, &at, &identity).map_err(misplaced_link)?;
        }
    }
    Ok(())
}

/// The marker of a link a carry moved as something else ([`kept_as_link`]
/// failed): the operation stops there rather than undo ([`replace_listed`]).
#[derive(Debug)]
struct MisplacedLink(io::Error);

impl std::fmt::Display for MisplacedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for MisplacedLink {}

/// `e`, marked as a [`MisplacedLink`].
fn misplaced_link(e: io::Error) -> io::Error {
    io::Error::other(MisplacedLink(e))
}

/// Whether `e` is a [`MisplacedLink`].
fn is_misplaced_link(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<MisplacedLink>())
}

/// Refuse an operation whose carry would move a link of the tree in use at
/// `game` (whose record is `record`) that the launcher can't move aside as
/// the link itself ([`link_itself`]): the links among the moves `scope`
/// plans into the tree at `incoming` or into [`kept_dir`] under `root`.
/// Only reads; asked before anything of the operation changes. Recordings
/// moved into the game in use later are normal files, never links.
fn links_carried_movable(
    root: &Path,
    game: &Path,
    record: &BuildRecord,
    incoming: &Path,
    scope: Scope,
) -> io::Result<()> {
    plan(root, game, Some(record), Some(incoming), scope)?
        .moves
        .iter()
        .filter(|planned| planned.link)
        .try_for_each(|planned| link_itself(&game.join(&planned.from)).map(|_| ()))
}

/// What the move [`move_once`] tries now is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moving {
    /// Anything: moved as it is.
    Anything,
    /// A recording, which moves only while it is a normal file ([`carry`]).
    Recording,
    /// A link by its folder's listing, which moves only as the link itself
    /// ([`move_link_once`]).
    Link,
}

thread_local! {
    /// What the move [`move_once`] tries now is of. Set by [`MovingGuard`].
    static MOVING: std::cell::Cell<Moving> = const { std::cell::Cell::new(Moving::Anything) };
}

/// While it lives, [`MOVING`] says what the move being made is of; dropped
/// (a panic too), it says what it said before.
struct MovingGuard(Moving);

impl MovingGuard {
    fn start(moving: Moving) -> Self {
        Self(MOVING.with(|now| now.replace(moving)))
    }
}

impl Drop for MovingGuard {
    fn drop(&mut self) {
        MOVING.with(|now| now.set(self.0));
    }
}

/// Refuse to move the recording at `path` unless it is still a normal file
/// ([`normal_file`]): a link put in its place is neither moved nor followed.
fn still_normal(path: &Path) -> io::Result<()> {
    if normal_file(path)? {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "it is not a normal file any more, so it was not moved",
        ))
    }
}

/// Undo an operation that failed with `error` after the steps in `done`, and
/// say how that went: [`SwitchError::NotStarted`] when the game in use had
/// not been moved yet, [`SwitchError::RolledBack`] when it had, and
/// [`SwitchError::NotRestored`] when a step of undoing failed.
fn roll_back<F>(error: io::Error, trees: &Trees, done: Done, rename: &mut F) -> SwitchError
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    for (i, (from, to)) in done.carried.iter().enumerate().rev() {
        let _moving = MovingGuard::start(if done.links.contains(to) {
            Moving::Link
        } else {
            Moving::Anything
        });
        if let Err(e) = rename(to, from) {
            return SwitchError::NotRestored {
                error,
                rollback: annotate(e, "put your file back", to),
                previous: trees.outgoing.clone(),
                incoming: trees.game.clone(),
                stranded: done.carried[..=i]
                    .iter()
                    .map(|(_, to)| to.clone())
                    .collect(),
            };
        }
    }
    // Empty now; one that will not go only leaves an empty folder in a tree
    // that is not in use.
    for dir in done.created.iter().rev() {
        let _ = fs::remove_dir(dir);
    }
    if done.moved_in {
        if let Err(e) = rename(&trees.game, &trees.incoming) {
            return SwitchError::NotRestored {
                error,
                rollback: annotate(e, "move the new build back", &trees.game),
                previous: trees.outgoing.clone(),
                incoming: trees.game.clone(),
                stranded: Vec::new(),
            };
        }
    }
    if done.moved_aside {
        if let Err(e) = rename(&trees.outgoing, &trees.game) {
            return SwitchError::NotRestored {
                error,
                rollback: annotate(e, "move the game back into place", &trees.outgoing),
                previous: trees.outgoing.clone(),
                incoming: trees.incoming.clone(),
                stranded: Vec::new(),
            };
        }
    }
    if done.retired {
        if let Err(e) = rename(&trees.retired, &trees.outgoing) {
            return SwitchError::NotRestored {
                error,
                rollback: annotate(e, "move the previous build back", &trees.retired),
                previous: trees.game.clone(),
                incoming: trees.incoming.clone(),
                stranded: Vec::new(),
            };
        }
    }
    if done.moved_aside {
        SwitchError::RolledBack(error)
    } else {
        SwitchError::NotStarted(error)
    }
}

/// [`recover`], with `rename` doing every move so tests can make any of them
/// fail.
#[cfg(test)]
fn recover_with<F>(root: &Path, rename: F) -> Result<Recovery, SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    recover_checked(root, rename, &unchecked).map(|recovered| recovered.recovery)
}

/// [`recover`] with `still` asked right before the moves after a long step.
fn recover_checked<F>(
    root: &Path,
    mut rename: F,
    still: Still<'_>,
) -> Result<Recovered, SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let journal_file = journal_path(root);
    let bad = |source| SwitchError::BadJournal {
        path: journal_file.clone(),
        source,
    };
    let Some(journal) = Journal::load(&journal_file).map_err(bad)? else {
        return Ok(Recovered::NOTHING);
    };
    let moves = journal.checked_moves().map_err(bad)?;
    // Where the plan puts the player's files, said once it is finished.
    let carried = moves.iter().filter(|planned| !planned.kept).count();
    let kept_in = kept_folder(root, &moves);
    let displaced = journal.checked_displaced().map_err(bad)?;
    let unresolved = |reason: String| SwitchError::Unresolved {
        journal: journal_file.clone(),
        reason,
    };
    let failed = |source| SwitchError::NotRecovered {
        journal: journal_file.clone(),
        source,
    };

    let operation = journal.operation;
    let (incoming_name, outgoing_name) = operation.roles();
    let trees = Trees::new(root, operation);
    let layout = (
        exists(&trees.game).map_err(failed)?,
        exists(&trees.incoming).map_err(failed)?,
        exists(&trees.outgoing).map_err(failed)?,
    );
    // Whether the tree the operation found in `outgoing` is out of the way at
    // `game.retired` now, or, as the journal says it moves one and none is
    // there, still (or again) in `outgoing`.
    let aside = journal.retired && exists(&trees.retired).map_err(failed)?;
    let in_place = journal.retired && !aside;
    let found = || {
        let found: Vec<&str> = [
            (GAME, layout.0),
            (incoming_name, layout.1),
            (outgoing_name, layout.2),
        ]
        .into_iter()
        .filter_map(|(name, there)| there.then_some(name))
        .collect();
        if found.is_empty() {
            "none".to_string()
        } else {
            format!("only {}", found.join(" and "))
        }
    };
    // Where the tree that was in use is now, and where the tree that was
    // moving in is now. A tree at `game.new` the layout does not call for is
    // a build staged since, and is left alone.
    let (previous, next) = match (layout, operation) {
        // Stopped before the tree in `outgoing` was moved out of the way, or
        // after a roll back put it back: the other two had not moved then.
        ((true, true, true), _) if in_place => (&trees.game, &trees.incoming),
        _ if in_place => {
            return Err(unresolved(format!(
                "the tree in {outgoing_name} was to be moved to {RETIRED}, which is not there, \
                 and of {GAME}, {incoming_name} and {outgoing_name} the install folder has {}, \
                 where it should have all three",
                found()
            )));
        }
        ((true, true, false), _) | ((true, true, true), Operation::Revert) => {
            (&trees.game, &trees.incoming)
        }
        ((false, true, true), _) => (&trees.outgoing, &trees.incoming),
        ((true, false, true), _) | ((true, true, true), Operation::Switch) => {
            (&trees.outgoing, &trees.game)
        }
        _ => {
            return Err(unresolved(format!(
                "of {GAME}, {incoming_name} and {outgoing_name} the install folder has {}, \
                 where an interrupted change leaves two",
                found()
            )));
        }
    };
    let forward = *next == trees.game;
    BuildRecord::load(if forward { next } else { previous }).map_err(|e| {
        unresolved(format!(
            "the game that would be in use has no valid build record: {e}"
        ))
    })?;
    if aside && !forward && layout.2 && *previous != trees.outgoing {
        return Err(unresolved(format!(
            "the previous build at {RETIRED} can't go back to {outgoing_name}, which is taken"
        )));
    }

    // Where each displaced copy is: still in the incoming tree, or already
    // in [`DISPLACED`]. Once it is there, the player's copy may be at its
    // place in the incoming tree; before, what is there is the build's.
    let displaced_dir = root.join(DISPLACED);
    // Nothing is taken from a folder of that name the launcher didn't make:
    // the journal stays, and recovery runs again once it is moved away.
    if !displaced.is_empty() {
        displaced_is_ours(root)?;
    }
    let incoming_record = if displaced.is_empty() {
        None
    } else {
        BuildRecord::load(next).ok()
    };
    let mut already_displaced = Vec::with_capacity(displaced.len());
    for relative in &displaced {
        let source = next.join(relative);
        let dest = displaced_dir.join(relative);
        links::plain_below(next, source.parent().unwrap_or(next))
            .and_then(|()| links::plain_below(root, dest.parent().unwrap_or(root)))
            .map_err(|e| unresolved(e.to_string()))?;
        let moved = exists(&dest).map_err(failed)?;
        if !moved && !exists(&source).map_err(failed)? {
            return Err(unresolved(format!(
                "the build's own copy is neither at {} nor at {}",
                source.display(),
                dest.display()
            )));
        }
        // With none in [`DISPLACED`], the file in its place is the build's
        // copy while its bytes are as built; else it is the player's,
        // carried after a finished operation deleted the displaced copy.
        let gone = !moved
            && !incoming_record
                .as_ref()
                .map_or(Ok(true), |record| {
                    record.owns_as_built(next, &slash_path(relative)?)
                })
                .map_err(failed)?;
        already_displaced.push(moved || gone);
    }
    let spelled = |path: &Path| path.to_string_lossy().to_ascii_lowercase();
    let not_yet_displaced: HashSet<String> = displaced
        .iter()
        .zip(&already_displaced)
        .filter(|(_, moved)| !**moved)
        .map(|(relative, _)| spelled(&next.join(relative)))
        .collect();

    // Where each planned file is, before anything moves: still in the tree
    // that was in use, or already carried (or kept); never both, never
    // neither. At the place of a copy not displaced yet, the file there is
    // the build's, not the carried one. A folder on either side that is a link or junction now is
    // never looked or moved through.
    let mut already_carried = Vec::with_capacity(moves.len());
    for planned in &moves {
        let source = previous.join(&planned.from);
        let dest = planned.destination(next, root);
        let (base, _) = planned.target(next, root);
        links::plain_below(previous, source.parent().unwrap_or(previous))
            .and_then(|()| links::plain_below(base, dest.parent().unwrap_or(base)))
            .map_err(|e| unresolved(e.to_string()))?;
        let carried_there = exists(&dest).map_err(failed)?
            && (planned.kept || !not_yet_displaced.contains(&spelled(&dest)));
        match (exists(&source).map_err(failed)?, carried_there) {
            (true, false) => already_carried.push(false),
            (false, true) => already_carried.push(true),
            (true, true) => {
                return Err(unresolved(format!(
                    "your file is both at {} and at {}",
                    source.display(),
                    dest.display()
                )))
            }
            (false, false) => {
                return Err(unresolved(format!(
                    "your file is neither at {} nor at {}",
                    source.display(),
                    dest.display()
                )))
            }
        }
    }

    // Looking at the whole journal takes time: the boundary's checks are
    // asked again right before the first move, and a game started since
    // stops the recovery with everything where it is.
    still()?;

    if forward {
        let pending_displaced: Vec<PathBuf> = displaced
            .iter()
            .zip(&already_displaced)
            .filter(|(_, moved)| !**moved)
            .map(|(relative, _)| relative.clone())
            .collect();
        displace(
            next,
            root,
            &pending_displaced,
            &mut Done::default(),
            &mut rename,
        )
        .map_err(failed)?;
        let pending: Vec<Move> = moves
            .into_iter()
            .zip(already_carried)
            .filter(|(_, carried)| !carried)
            .map(|(planned, _)| planned)
            .collect();
        carry(
            previous,
            next,
            root,
            &pending,
            &mut Done::default(),
            &mut rename,
        )
        .map_err(failed)?;
    } else {
        for (planned, _) in moves
            .iter()
            .zip(&already_carried)
            .rev()
            .filter(|(_, carried)| **carried)
        {
            let dest = planned.destination(next, root);
            let _moving = MovingGuard::start(if planned.link {
                Moving::Link
            } else {
                Moving::Anything
            });
            rename(&dest, &previous.join(&planned.from))
                .map_err(|e| failed(annotate(e, "put your file back", &dest)))?;
        }
        for (relative, _) in displaced
            .iter()
            .zip(&already_displaced)
            .rev()
            .filter(|(_, moved)| **moved)
        {
            let from = displaced_dir.join(relative);
            // Deleted only once the operation was done, which is not undone.
            if !exists(&from).map_err(failed)? {
                continue;
            }
            rename(&from, &next.join(relative))
                .map_err(|e| failed(annotate(e, "put the build's own copy back", &from)))?;
        }
        if *previous != trees.game {
            rename(previous, &trees.game)
                .map_err(|e| failed(annotate(e, "move the game back into place", previous)))?;
        }
        if aside {
            rename(&trees.retired, &trees.outgoing)
                .map_err(|e| failed(annotate(e, "move the previous build back", &trees.retired)))?;
        }
    }
    // The note about the previous build, as the operation leaves it, or as
    // it was before. A journal from before it carried the note says nothing
    // of it: then only a finished going back, which leaves no `game.old`,
    // removes it.
    match &journal.note {
        Some(note) => {
            let text = if forward { &note.after } else { &note.before };
            set_note(root, text.as_deref()).map_err(failed)?;
        }
        None if forward && operation == Operation::Revert => remove_mark(&root.join(OLD_NOTE)),
        None => {}
    }
    remove_journal(root).map_err(failed)?;
    // Done or undone, nothing displaced is needed any more: done, they are
    // the launcher's copies; undone, only their empty folders are left.
    if let Err(e) = clear_displaced(root) {
        tracing::warn!("{e}");
    }
    if forward && aside {
        // Done, so the tree moved out of the way can go, its demos and
        // screenshots first. A failure leaves it at `game.retired` for the
        // next operation; what was recovered stands.
        if let Err(e) = clear_retired(root, Some(trees.game.as_path()), &mut rename, still) {
            tracing::warn!("{e}");
        }
    }
    // As after an operation that is done, the note of a build staged before
    // goes: that build is in use, deleted, or the tree moved aside, which has
    // its record. A build staged since keeps the note that vouches for it.
    if forward && !unfinished_build(root) {
        remove_mark(&staging_mark(root));
    }
    // A tree undone back into place is no longer waiting to be deleted.
    if journal.retired && !forward && !trees.retired.exists() {
        unmark(root, &trees.outgoing);
    }
    Ok(if forward {
        Recovered {
            recovery: Recovery::Finished(operation),
            carried,
            kept_in,
        }
    } else {
        Recovered {
            recovery: Recovery::RolledBack(operation),
            ..Recovered::NOTHING
        }
    })
}

/// Where the planned `moves` into [`kept_dir`] under `root` go: their one
/// folder there, or [`kept_dir`] itself when they need more than one; `None`
/// when none goes there.
fn kept_folder(root: &Path, moves: &[Move]) -> Option<PathBuf> {
    let folders: HashSet<_> = moves
        .iter()
        .filter(|planned| planned.kept)
        .filter_map(|planned| planned.to.components().next())
        .collect();
    match folders.len() {
        0 => None,
        1 => folders
            .into_iter()
            .next()
            .map(|folder| kept_dir(root).join(folder)),
        _ => Some(kept_dir(root)),
    }
}

/// A path inside a tree: relative, and as a `/`-separated string.
#[derive(Debug)]
struct Entry {
    path: PathBuf,
    key: String,
    /// Whether its folder's listing says it is a link ([`listed_as_link`]),
    /// read once when the tree is listed; always `false` for a folder.
    link: bool,
}

/// Every file and folder of a tree, files sorted by key.
#[derive(Debug, Default)]
struct Listing {
    files: Vec<Entry>,
    dirs: Vec<Entry>,
}

/// List the tree at `tree`. Whether an entry is a link is read from its
/// folder's listing ([`listed_as_link`]), the one look every system answers
/// as itself (some open a link's own name as what it points to); a link is
/// listed as a file and never walked into.
fn walk(tree: &Path) -> io::Result<Listing> {
    let mut listing = Listing::default();
    let mut pending = vec![(PathBuf::new(), String::new())];
    while let Some((rel, key)) = pending.pop() {
        let dir = tree.join(&rel);
        let entries = fs::read_dir(&dir).map_err(|e| annotate(e, "list folder", &dir))?;
        for entry in entries {
            let entry = entry.map_err(|e| annotate(e, "list folder", &dir))?;
            // The listing's own metadata: a link is not followed.
            let meta = entry
                .metadata()
                .map_err(|e| annotate(e, "inspect", &entry.path()))?;
            let name = entry.file_name();
            let path = rel.join(&name);
            let link = listed_as_link(&tree.join(&path), &meta);
            let child = Entry {
                path,
                key: if key.is_empty() {
                    name.to_string_lossy().into_owned()
                } else {
                    format!("{key}/{}", name.to_string_lossy())
                },
                link,
            };
            if !link && meta.is_dir() {
                pending.push((child.path.clone(), child.key.clone()));
                listing.dirs.push(child);
            } else {
                listing.files.push(child);
            }
        }
    }
    listing.files.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(listing)
}

/// Move the player's demos and screenshots out of the tree at `tree`, which
/// is about to be deleted: into the game in use at `live`, spelled like its
/// folders, or into [`kept_dir`] when the game has a file at that path (or a
/// file where a folder is needed, or the reverse) and when there is no game
/// (`live` is `None`). Files the tree's own record owns are its build's and
/// stay. A move made stays made when a later one fails: each file is in one
/// of its two places at every step, so this needs no journal and can simply
/// run again.
fn salvage<F>(
    root: &Path,
    tree: &Path,
    live: Option<&Path>,
    rename: &mut F,
    still: Still<'_>,
) -> Result<(), SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let failed = |source| SwitchError::Salvage {
        tree: tree.to_path_buf(),
        source,
    };
    let record = BuildRecord::load(tree).ok();
    let plan = plan(root, tree, record.as_ref(), live, Scope::Recordings).map_err(failed)?;
    // The game in use gets files: asked again after the walk.
    if live.is_some() {
        still()?;
    }
    // Without a game every move is a kept one, which goes under `root`.
    let into = live.unwrap_or(root);
    let mut done = Done::default();
    carry(tree, into, root, &plan.moves, &mut done, rename).map_err(|e| {
        // The moves made stay made; a folder made for a move that did not
        // happen goes again if it is still empty.
        for dir in done.created.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
        failed(e)
    })
}

/// Delete the tree at `tree`, a folder directly under `root`, once its demos
/// and screenshots are out of it (see [`salvage`]). It is renamed to
/// [`retired_dir`] first and deleted there.
fn retire<F>(
    root: &Path,
    tree: &Path,
    live: Option<&Path>,
    rename: &mut F,
    still: Still<'_>,
) -> Result<(), SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    // Before anything of the deletion starts: a tree refused for its links
    // stays where it is, its recordings in it.
    links_movable(tree).map_err(SwitchError::Discard)?;
    clear_retired(root, live, rename, still)?;
    salvage(root, tree, live, rename, still)?;
    still()?;
    mark_tree(tree, &retiring_mark(root)).map_err(SwitchError::Discard)?;
    rename(tree, &retired_dir(root)).map_err(|e| {
        unmark(root, tree);
        SwitchError::Discard(annotate(e, "move it away to delete it", tree))
    })?;
    clear_retired(root, live, rename, still)
}

/// Delete the tree at [`retired_dir`], if one is there, once its demos and
/// screenshots are out of it (see [`salvage`]). Only a tree whose sentinel
/// matches [`retiring_mark`] (or an empty folder with the note) is touched;
/// any other is refused, left as it is. With no tree there, a note left
/// behind is removed.
fn clear_retired<F>(
    root: &Path,
    live: Option<&Path>,
    rename: &mut F,
    still: Still<'_>,
) -> Result<(), SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let retired = retired_dir(root);
    let mark = retiring_mark(root);
    if !exists(&retired).map_err(SwitchError::Discard)? {
        remove_mark(&mark);
        return Ok(());
    }
    plain_dir(&retired)?;
    if !vouched(&retired, &mark) {
        return Err(SwitchError::Refused {
            path: retired,
            reason: "the launcher didn't put it there, so it was left as it is; move or rename it, then try again"
                .to_string(),
        });
    }
    salvage(root, &retired, live, rename, still)?;
    delete_marked(root, &retired, rename).map_err(SwitchError::Discard)?;
    remove_mark(&mark);
    Ok(())
}

/// Refuse `path` unless it is a folder itself: not a file, and not a link to
/// a folder (on Windows also not a junction), which deleting or emptying
/// would reach through.
fn plain_dir(path: &Path) -> Result<(), SwitchError> {
    match links::kind(path) {
        Ok(links::Kind::Folder) => Ok(()),
        Ok(links::Kind::Link | links::Kind::File) => Err(SwitchError::Refused {
            path: path.to_path_buf(),
            reason: "it is a link or a file, not a folder".to_string(),
        }),
        Ok(links::Kind::Missing) => Err(SwitchError::Discard(annotate(
            io::ErrorKind::NotFound.into(),
            "inspect",
            path,
        ))),
        Err(e) => Err(SwitchError::Discard(annotate(e, "inspect", path))),
    }
}

/// Refuse an install root that is not a full path, or that is the top of a
/// drive or of the file system, before deleting anything under it.
fn check_root(root: &Path) -> Result<(), SwitchError> {
    if root.is_absolute() && root.parent().is_some() {
        Ok(())
    } else {
        Err(SwitchError::Refused {
            path: root.to_path_buf(),
            reason: "the install folder has to be a full path, and not the top of a drive"
                .to_string(),
        })
    }
}

/// The game in use under `root`, when it is one the launcher installed (a
/// folder with a valid [`BuildRecord`]) under a full install path: the trees
/// beside it are then the launcher's own, and the player's demos and
/// screenshots may be moved into it.
fn launcher_game(root: &Path) -> Result<PathBuf, SwitchError> {
    check_root(root)?;
    let game = game_dir(root);
    BuildRecord::load(&game).map_err(|e| SwitchError::Refused {
        path: game.clone(),
        reason: format!("it is not a game the launcher installed ({e})"),
    })?;
    plain_dir(&game)?;
    Ok(game)
}

/// Refuse while the journal of an interrupted operation is pending: the
/// trees may still hold some of the player's files.
fn refuse_pending(root: &Path) -> Result<(), SwitchError> {
    let journal = journal_path(root);
    if exists(&journal).map_err(SwitchError::Discard)? {
        Err(SwitchError::Interrupted { journal })
    } else {
        Ok(())
    }
}

/// Whether anything is at `path`; a symbolic link counts and is not followed.
fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(annotate(e, "inspect", path)),
    }
}

/// `name` as names are compared for a clash: each character's uppercase,
/// lowercased. Names a drive that ignores case takes for one file then
/// compare equal (`É` and `é`, `ſ` and `s`, ASCII case). It also joins a few
/// a given drive may keep apart (`ß` and `ss`), which only sends such a file
/// to [`kept_dir`] instead of its own path. A drive that differs in some
/// other way is caught by the move itself, which never replaces a file.
fn fold(name: &str) -> String {
    name.chars()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Every move this module makes, unless a test puts its own in: [`move_once`]
/// retried while Windows holds the file or folder ([`commit::retrying`]).
fn move_entry(from: &Path, to: &Path) -> io::Result<()> {
    commit::retrying(|| move_once(from, to))
}

/// One try of a move. A folder it moves is always one of its trees (it
/// carries files, never folders), which is renamed whole. Anything else is
/// one of the player's files, moved only to a free name
/// ([`no_replace::move_to_free_name`]): a name the plan took for free can be
/// a file on a drive that compares names differently, or have appeared
/// since. A taken name is an error of kind [`io::ErrorKind::AlreadyExists`],
/// which is not retried.
fn move_once(from: &Path, to: &Path) -> io::Result<()> {
    match MOVING.with(std::cell::Cell::get) {
        Moving::Recording => still_normal(from)?,
        Moving::Link => return move_link_once(from, to),
        Moving::Anything => {}
    }
    // What its folder's listing said when the move was planned decides; a
    // name that shows a link when looked at itself moves as one too.
    if path_shows_link(from) {
        return move_link_once(from, to);
    }
    let tree = fs::symlink_metadata(from).is_ok_and(|meta| meta.file_type().is_dir());
    if tree {
        fs::rename(from, to)
    } else if no_replace::move_to_free_name(from, to)? {
        Ok(())
    } else {
        Err(taken(to))
    }
}

/// The error of a move that found `to` taken: of kind
/// [`io::ErrorKind::AlreadyExists`], which is not retried.
fn taken(to: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "there is already a file at {}, so both files were left as they are",
            to.display()
        ),
    )
}

/// The plan of a [`switch`] or [`revert`] in progress, kept at
/// [`journal_path`] from before the first tree moves until the trees are
/// whole again.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    /// Which way the trees move.
    operation: Operation,
    /// Folder name of the tree moved into place (`game.new` or `game.old`).
    incoming: String,
    /// Folder name the tree in use is kept in.
    outgoing: String,
    /// Whether a tree was in `outgoing` when the operation started, and is
    /// moved to [`retired_dir`] before the game in use takes its place, to be
    /// deleted once the operation is done. Missing in a journal written
    /// before this was recorded, which never moves one.
    #[serde(default)]
    retired: bool,
    /// The player's files to carry or keep, in the order they move.
    moves: Vec<PlannedMove>,
    /// The incoming build's own copies that give way to the player's, by
    /// `/`-separated path in that tree, moved to [`DISPLACED`] before the
    /// carries ([`Plan::displaced`]). Missing in a journal written before
    /// this was, which displaces none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    displaced: Vec<String>,
    /// The note about the previous build before the operation and after
    /// it ([`NoteChange`]). Missing in a journal written before this was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<NoteChange>,
}

/// One of the player's files to carry or keep, by `/`-separated relative
/// paths.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlannedMove {
    /// Where it is in the tree that was in use.
    from: String,
    /// Where it goes: in the tree moved into place, or, when `kept`, in
    /// [`kept_dir`] (`<folder>/<path>`).
    to: String,
    /// Whether it is kept aside rather than carried.
    kept: bool,
    /// Whether it moves as a recording, only while it is a normal file
    /// ([`Move::recording`]). Missing in a journal written before this was,
    /// whose moves are not looked at that way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    recording: bool,
    /// Whether it moves as a link ([`Move::link`]). Missing in a journal
    /// written before this was, whose moves are taken for links only when
    /// their own names show one ([`path_shows_link`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    link: bool,
}

impl Journal {
    /// The journal of `operation` making `moves`, moving the tree in its
    /// `outgoing` folder out of the way first when `retired`.
    fn new(
        operation: Operation,
        retired: bool,
        moves: &[Move],
        displaced: &[PathBuf],
    ) -> io::Result<Self> {
        let displaced = displaced
            .iter()
            .map(|relative| slash_path(relative))
            .collect::<io::Result<_>>()?;
        let (incoming, outgoing) = operation.roles();
        let moves = moves
            .iter()
            .map(|planned| {
                Ok(PlannedMove {
                    from: slash_path(&planned.from)?,
                    to: slash_path(&planned.to)?,
                    kept: planned.kept,
                    recording: planned.recording,
                    link: planned.link,
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(Self {
            operation,
            incoming: incoming.to_string(),
            outgoing: outgoing.to_string(),
            retired,
            moves,
            displaced,
            note: None,
        })
    }

    /// Write the journal into the install root at `root`, whole or not at
    /// all, and on disk before anything moves: a temp file in the same
    /// folder, flushed, renamed into place, and on Unix the folder flushed
    /// too.
    fn save(&self, root: &Path) -> io::Result<()> {
        let path = journal_path(root);
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let mut tmp = NamedTempFile::new_in(root)
            .map_err(|e| annotate(e, "create temp switch journal", root))?;
        tmp.write_all(&json)
            .map_err(|e| annotate(e, "write switch journal", tmp.path()))?;
        let at = tmp.path().to_path_buf();
        super::commit::finish(tmp)
            .map_err(|e| annotate(e, "sync switch journal", &at))?
            .persist(&path)
            .map_err(|e| annotate(e.error, "put switch journal in place", &path))?;
        sync_dir(root)
    }

    /// Read the journal at `path`, or `None` when there is none.
    fn load(path: &Path) -> io::Result<Option<Self>> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(annotate(e, "read switch journal", path)),
        };
        serde_json::from_slice(&bytes).map(Some).map_err(|e| {
            annotate(
                io::Error::new(io::ErrorKind::InvalidData, e),
                "parse switch journal",
                path,
            )
        })
    }

    /// The displaced copies, each a path inside a tree, none twice.
    fn checked_displaced(&self) -> io::Result<Vec<PathBuf>> {
        let mut seen = HashSet::new();
        self.displaced
            .iter()
            .map(|relative| match inside_tree(relative) {
                Some(path) if seen.insert(relative.to_ascii_lowercase()) => Ok(path),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{relative:?} is not a file to displace inside the game folder"),
                )),
            })
            .collect()
    }

    /// The planned moves, once the journal is known to name the folders of
    /// its operation, every path to stay inside its tree (a kept file's
    /// inside a folder of [`kept_dir`]), and no file to be planned twice.
    fn checked_moves(&self) -> io::Result<Vec<Move>> {
        let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
        if (self.incoming.as_str(), self.outgoing.as_str()) != self.operation.roles() {
            return Err(invalid(format!(
                "{} moving in and {} kept are not the folders of a {:?}",
                self.incoming, self.outgoing, self.operation
            )));
        }
        let mut sources = HashSet::new();
        let mut destinations = HashSet::new();
        self.moves
            .iter()
            .map(|planned| {
                let to = inside_tree(&planned.to)
                    .filter(|to| !planned.kept || to.components().nth(1).is_some());
                let (Some(from), Some(to)) = (inside_tree(&planned.from), to) else {
                    return Err(invalid(format!(
                        "{:?} to {:?} is not a move inside the game folders and {KEPT}",
                        planned.from, planned.to
                    )));
                };
                if !sources.insert(planned.from.as_str())
                    || !destinations.insert((planned.kept, planned.to.to_ascii_lowercase()))
                {
                    return Err(invalid(format!(
                        "{:?} to {:?} is planned twice",
                        planned.from, planned.to
                    )));
                }
                Ok(Move {
                    from,
                    to,
                    kept: planned.kept,
                    recording: planned.recording,
                    link: planned.link,
                })
            })
            .collect()
    }
}

/// `relative` as a `/`-separated string, for the journal.
fn slash_path(relative: &Path) -> io::Result<String> {
    let mut out = String::new();
    for component in relative.components() {
        let name = component.as_os_str().to_str().ok_or_else(|| {
            annotate(
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the name is not valid Unicode; rename the file",
                ),
                "plan carrying your file",
                relative,
            )
        })?;
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(name);
    }
    Ok(out)
}

/// `relative` from the journal as a path, when it is made of plain names
/// only, so joining it to a tree can't lead out of the tree.
fn inside_tree(relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    let plain = path.components().all(|c| matches!(c, Component::Normal(_)));
    (plain && path.components().next().is_some()).then(|| path.to_path_buf())
}

/// Remove the journal; a missing one is fine.
fn remove_journal(root: &Path) -> io::Result<()> {
    let path = journal_path(root);
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(annotate(e, "remove switch journal", &path))
        }
        _ => Ok(()),
    }
}

/// Remove the journal of an operation that is over, done or undone. When
/// that fails, the journal only describes trees that are whole, which
/// [`recover`] removes without moving anything, so the failure is logged
/// rather than reported in place of the operation's own outcome.
fn drop_journal(root: &Path) {
    if let Err(e) = remove_journal(root) {
        tracing::warn!("{e}");
    }
}

/// Flush the folder at `dir`, so a file just renamed into it is still there
/// after a power loss.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)
        .and_then(|folder| folder.sync_all())
        .map_err(|e| annotate(e, "sync folder", dir))
}

/// Elsewhere a folder can't be opened to flush it without platform calls;
/// the file itself is flushed.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::panic::{self, AssertUnwindSafe};

    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    fn put(tree: &Path, relative: &str, content: &str) {
        let path = tree.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// Build a tree at `tree`: `owned` files go on the record, `others` do not.
    /// Every file's content is `<tag>:<path>`.
    fn build(tree: &Path, tag: &str, owned: &[&str], others: &[&str]) {
        for relative in owned.iter().chain(others) {
            put(tree, relative, &format!("{tag}:{relative}"));
        }
        BuildRecord {
            tag: tag.to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([7; 32]),
            files: owned.iter().map(|f| (*f).to_string()).collect(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(tree)
        .unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// Every path under `root`, with file contents (`None` for folders),
    /// but the note of when `game.old` was set aside: new every switch, so
    /// two runs of one operation never agree on it (its own tests read it).
    fn snapshot(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let key = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if key == OLD_NOTE {
                    continue;
                }
                if path.is_dir() {
                    out.insert(key, None);
                    pending.push(path);
                } else {
                    out.insert(key, Some(fs::read(&path).unwrap()));
                }
            }
        }
        out
    }

    /// The names in the folder at `dir`, spelled as the file system keeps
    /// them, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// `relative` (`/`-separated) as a key of [`snapshot`].
    fn key(relative: &str) -> String {
        relative
            .split('/')
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
    }

    fn put_files(tree: &Path, files: &[(String, String)]) {
        for (relative, content) in files {
            put(tree, relative, content);
        }
    }

    /// A demo and a screenshot made on the tree `made_on`, with names and
    /// contents no other file has; `shot` numbers the screenshot the way the
    /// game does.
    fn demo_and_screenshot(made_on: &str, shot: u32) -> Vec<(String, String)> {
        vec![
            (
                format!("Demos/{made_on}-match.dem"),
                format!("demo recorded on {made_on}"),
            ),
            (
                format!("System/Screenshots/Shot{shot:05}.png"),
                format!("screenshot taken on {made_on}"),
            ),
        ]
    }

    /// Each of `files` is exactly once under `root`, with its bytes.
    fn assert_each_once(root: &Path, files: &[(String, String)], context: &str) {
        let everything = snapshot(root);
        for (relative, content) in files {
            let copies = everything
                .values()
                .filter(|bytes| bytes.as_deref() == Some(content.as_bytes()))
                .count();
            assert_eq!(copies, 1, "{context}: {relative}");
        }
    }

    #[test]
    fn keeping_aside_moves_the_players_files_into_a_new_kept_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let game = game_dir(root);
        build(
            &game,
            "v469f-rc7",
            &["System/Core.dll"],
            &["Maps/CTF-PG.unr"],
        );
        // A kept folder of an earlier switch is never written into.
        put(&kept_dir(root), "v469f-rc7-1/System/User.ini", "earlier");

        let kept = crate::ut99::boundary::testing::guarded(root, |g| {
            keep_aside(g, &["Maps/CTF-PG.unr".to_string()]).unwrap()
        });
        let at = kept_dir(root)
            .join("v469f-rc7-2")
            .join("Maps")
            .join("CTF-PG.unr");
        assert_eq!(
            kept,
            [KeptFile {
                original: PathBuf::from("Maps").join("CTF-PG.unr"),
                kept_at: at.clone(),
            }]
        );
        assert_eq!(read(&at), "v469f-rc7:Maps/CTF-PG.unr");
        assert!(!game.join("Maps/CTF-PG.unr").exists());
        assert_eq!(
            read(&kept_dir(root).join("v469f-rc7-1/System/User.ini")),
            "earlier"
        );

        // The build's own files, the record and paths out of the game are not
        // the player's: refused before anything moves.
        for path in [
            "System/Core.dll",
            "system/core.dll",
            RECORD_FILE,
            "../x",
            "Maps/../../x",
        ] {
            assert!(
                matches!(
                    crate::ut99::boundary::testing::guarded(root, |g| keep_aside(
                        g,
                        &[path.to_string()]
                    )),
                    Err(SwitchError::Refused { .. })
                ),
                "{path}"
            );
        }
        assert_eq!(
            read(&game.join("System/Core.dll")),
            "v469f-rc7:System/Core.dll"
        );
        // A missing file is an error, not a silent pass.
        assert!(matches!(
            crate::ut99::boundary::testing::guarded(root, |g| keep_aside(
                g,
                &["Maps/Gone.unr".to_string()]
            )),
            Err(SwitchError::Keep(_))
        ));
    }

    const OLD_OWNED: &[&str] = &[
        "System/Core.dll",
        "System/Engine.u",
        "SystemLocalized/Old.int",
    ];
    const NEW_OWNED: &[&str] = &[
        "System/Core.dll",
        "System/Engine.u",
        "Textures/New.utx",
        "Textures/Custom.utx",
    ];
    const PLAYER: &[&str] = &[
        "System/User.ini",
        "System/UnrealTournament.ini",
        "Cache/abc.uxx",
        "Maps/MyMap.unr",
        "System/Screenshots/shot.bmp",
    ];

    /// An installed old build with the player's files, and a staged new one.
    fn installed(root: &Path) {
        build(&game_dir(root), "v469e", OLD_OWNED, PLAYER);
        build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
    }

    /// The player's files of [`installed_with_collisions`] that the new build
    /// has a file for: by the same name, and by a name that differs in case.
    const COLLIDING: &[&str] = &["Textures/Custom.utx", "Textures/NEW.UTX"];

    /// [`installed`], with the player's [`COLLIDING`] files in the old tree
    /// too.
    fn installed_with_collisions(root: &Path) {
        let others: Vec<&str> = PLAYER.iter().chain(COLLIDING).copied().collect();
        build(&game_dir(root), "v469e", OLD_OWNED, &others);
        build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
    }

    /// After `operation` succeeded, the tree it moved aside holds nothing
    /// but its record, the files the record owns and anti-cheat files, so
    /// deleting it loses nothing of the player's.
    fn assert_moved_aside_holds_only_its_build(root: &Path, operation: Operation) {
        let tree = root.join(operation.roles().1);
        let record = BuildRecord::load(&tree).unwrap();
        for file in walk(&tree).unwrap().files {
            assert!(
                file.key == RECORD_FILE || record.owns(&file.key) || is_anti_cheat(&file.key),
                "{} was left in {}",
                file.key,
                tree.display()
            );
        }
    }

    /// The editor's settings as a stock build has them.
    const UNREALED: &str = "System/UnrealEd.ini";
    /// What the game appends to them on exit.
    const GAME_LOG: &str = "[GameLog]\r\nX=0\r\nY=0\r\nW=512\r\nH=384\r\n";

    /// [`build`] with the stock `UnrealEd.ini` among `owned` and every owned
    /// file's digest recorded, as a real build's record has them.
    fn build_hashed(tree: &Path, tag: &str, owned: &[&str], others: &[&str]) {
        let owned: Vec<&str> = owned.iter().copied().chain([UNREALED]).collect();
        build(tree, tag, &owned, others);
        let mut record = BuildRecord::load(tree).unwrap();
        record.hashes = crate::ut99::tree::hash_files(tree, &record.files, |_, _| {}).unwrap();
        record.save(tree).unwrap();
    }

    #[test]
    fn the_players_changed_unrealed_ini_goes_with_every_update_and_going_back() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        build_hashed(&game_dir(root), "v469e", OLD_OWNED, PLAYER);
        build_hashed(&staging_dir(root), "v469f", NEW_OWNED, &[]);
        let edited = format!("v469e:{UNREALED}{GAME_LOG}");
        put(&game_dir(root), UNREALED, &edited);

        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_eq!(read(&game_dir(root).join(UNREALED)), edited);
        assert!(!kept_dir(root).exists());
        assert_moved_aside_holds_only_its_build(root, Operation::Switch);

        // Played on, then back to the previous build: it goes along again.
        let again = format!("{edited}[More]\r\n");
        put(&game_dir(root), UNREALED, &again);
        crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert_eq!(read(&game_dir(root).join(UNREALED)), again);
        assert!(!kept_dir(root).exists());

        // Deleting the build not in use loses nothing of it.
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert_eq!(read(&game_dir(root).join(UNREALED)), again);
    }

    /// The new build in use with the player's changed `UnrealEd.ini`, and the
    /// previous build with its own stock copy: going back displaces it.
    fn edited_with_stock_previous(root: &Path) {
        build_hashed(&game_dir(root), "v469f", NEW_OWNED, PLAYER);
        build_hashed(&old_dir(root), "v469e", OLD_OWNED, &[]);
        put(&game_dir(root), UNREALED, &edited_unrealed());
    }

    fn edited_unrealed() -> String {
        format!("v469f:{UNREALED}{GAME_LOG}")
    }

    #[test]
    fn going_back_with_a_failed_journal_write_leaves_the_stock_copy() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        edited_with_stock_previous(root);
        let before = snapshot(root);
        let fail = |_: &Journal, _: &Path| Err(io::Error::other("injected failure"));
        let err = replace_with(
            root,
            Operation::Revert,
            MayReplace::Any,
            move_entry,
            fail,
            &unchecked,
        )
        .unwrap_err();
        assert!(matches!(err, SwitchError::NotStarted(_)), "{err}");
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_failed_carry_after_the_stock_copy_gave_way_puts_it_back() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        edited_with_stock_previous(root);
        let before = snapshot(root);
        // The carry of the player's copy itself fails.
        let rename = |from: &Path, to: &Path| {
            if from.starts_with(staging_dir(root)) && from.ends_with(UNREALED) {
                return Err(io::Error::other("injected failure"));
            }
            move_entry(from, to)
        };
        let err = replace(root, Operation::Revert, rename).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root), before);
        assert_eq!(read(&game_dir(root).join(UNREALED)), edited_unrealed());
        assert_eq!(
            read(&old_dir(root).join(UNREALED)),
            format!("v469e:{UNREALED}")
        );
    }

    #[test]
    fn going_back_killed_at_any_step_keeps_both_copies() {
        let before = install_snapshot(edited_with_stock_previous);
        let finished = install_snapshot(|root| {
            edited_with_stock_previous(root);
            replace(root, Operation::Revert, move_entry).unwrap();
        });
        let mut steps = 0;
        {
            let root = tempfile::tempdir().unwrap();
            edited_with_stock_previous(root.path());
            replace(root.path(), Operation::Revert, |from: &Path, to: &Path| {
                steps += 1;
                move_entry(from, to)
            })
            .unwrap();
        }
        let mut finished_seen = false;
        for crash_at in 1..=steps {
            let root = tempfile::tempdir().unwrap();
            edited_with_stock_previous(root.path());
            crash(root.path(), Operation::Revert, crash_at);
            let outcome = recover_with(root.path(), move_entry)
                .unwrap_or_else(|e| panic!("killed before rename #{crash_at}: {e}"));
            let now = snapshot(root.path());
            match outcome {
                Recovery::Finished(_) => {
                    finished_seen = true;
                    assert_eq!(now, finished, "killed before rename #{crash_at}");
                    assert_eq!(
                        read(&game_dir(root.path()).join(UNREALED)),
                        edited_unrealed()
                    );
                }
                Recovery::RolledBack(_) => {
                    assert_eq!(now, before, "killed before rename #{crash_at}");
                }
                Recovery::Nothing => panic!("no journal after rename #{crash_at}"),
            }
        }
        assert!(finished_seen);
        let root = tempfile::tempdir().unwrap();
        edited_with_stock_previous(root.path());
        crash_before_removing_the_journal(root.path(), Operation::Revert);
        assert_eq!(
            recover_with(root.path(), move_entry).unwrap(),
            Recovery::Finished(Operation::Revert)
        );
        assert_eq!(snapshot(root.path()), finished);
    }

    /// The old build in use with the player's changed `UnrealEd.ini`, and a
    /// new build staged with its own stock copy: the update displaces it.
    fn edited_with_stock_staged(root: &Path) {
        build_hashed(&game_dir(root), "v469e", OLD_OWNED, PLAYER);
        build_hashed(&staging_dir(root), "v469f", NEW_OWNED, &[]);
        put(
            &game_dir(root),
            UNREALED,
            &format!("v469e:{UNREALED}{GAME_LOG}"),
        );
    }

    #[test]
    fn a_game_displaced_folder_the_launcher_did_not_make_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        edited_with_stock_staged(root);
        put(&root.join(DISPLACED), "notes.txt", "the player's own file");
        let before = snapshot(root);
        let err = replace(root, Operation::Switch, move_entry).unwrap_err();
        assert!(
            matches!(&err, SwitchError::Refused { path, .. } if path == &root.join(DISPLACED)),
            "{err}"
        );
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_marked_leftover_game_displaced_folder_is_cleared() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        edited_with_stock_staged(root);
        // Left by a finished operation whose deletion failed.
        begin_displaced(root).unwrap();
        put(&root.join(DISPLACED), UNREALED, "v469d:stock");
        replace(root, Operation::Switch, move_entry).unwrap();
        assert!(!root.join(DISPLACED).exists());
        assert!(!displaced_mark(root).exists());
        assert_eq!(
            read(&game_dir(root).join(UNREALED)),
            format!("v469e:{UNREALED}{GAME_LOG}")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_named_game_displaced_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let root = root.path();
        edited_with_stock_staged(root);
        put(elsewhere.path(), "keep.txt", "the player's own file");
        std::os::unix::fs::symlink(elsewhere.path(), root.join(DISPLACED)).unwrap();
        let before = snapshot(elsewhere.path());
        let err = replace(root, Operation::Switch, move_entry).unwrap_err();
        assert!(matches!(err, SwitchError::Refused { .. }), "{err}");
        assert_eq!(snapshot(elsewhere.path()), before);
        assert!(fs::symlink_metadata(root.join(DISPLACED))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
    }

    /// An update with a displacement, killed before it made its folder for
    /// the incoming build's stock copy (after the game went aside and the new
    /// build in).
    fn killed_before_displacing(root: &Path) {
        edited_with_stock_staged(root);
        crash(root, Operation::Switch, 3);
        let journal = Journal::load(&journal_path(root)).unwrap().unwrap();
        assert_eq!(journal.displaced, [UNREALED]);
        // As if killed before the launcher's own folder was made.
        assert!(displaced_is_ours(root).unwrap());
        fs::remove_dir_all(root.join(DISPLACED)).unwrap();
        fs::remove_file(displaced_mark(root)).unwrap();
    }

    /// Recovery refuses with what is at `game.displaced`, leaves everything
    /// as it was, and finishes once it is moved away.
    fn recovery_refuses_then_finishes(root: &Path, move_away: impl FnOnce()) {
        let before = snapshot(root);
        let err = recover_with(root, move_entry).unwrap_err();
        assert!(
            matches!(&err, SwitchError::Refused { path, .. } if path == &root.join(DISPLACED)),
            "{err}"
        );
        assert_eq!(snapshot(root), before);
        assert!(journal_path(root).exists());
        move_away();
        assert_eq!(
            recover_with(root, move_entry).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
        assert_eq!(
            read(&game_dir(root).join(UNREALED)),
            format!("v469e:{UNREALED}{GAME_LOG}")
        );
        assert_eq!(
            read(&old_dir(root).join("System/Core.dll")),
            "v469e:System/Core.dll"
        );
        assert!(!root.join(DISPLACED).exists());
        assert!(!journal_path(root).exists());
    }

    #[test]
    fn recovery_takes_nothing_from_a_game_displaced_folder_the_launcher_did_not_make() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        killed_before_displacing(root);
        put(&root.join(DISPLACED), UNREALED, "someone else's file");
        let aside = tempfile::tempdir().unwrap();
        recovery_refuses_then_finishes(root, || {
            fs::rename(root.join(DISPLACED), aside.path().join("moved")).unwrap();
        });
        assert_eq!(
            read(&aside.path().join("moved").join(UNREALED)),
            "someone else's file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn recovery_takes_nothing_through_a_link_named_game_displaced() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        killed_before_displacing(root);
        let elsewhere = tempfile::tempdir().unwrap();
        put(elsewhere.path(), UNREALED, "someone else's file");
        std::os::unix::fs::symlink(elsewhere.path(), root.join(DISPLACED)).unwrap();
        let target = snapshot(elsewhere.path());
        recovery_refuses_then_finishes(root, || fs::remove_file(root.join(DISPLACED)).unwrap());
        assert_eq!(snapshot(elsewhere.path()), target);
    }

    /// An update killed after it made its folder for the incoming build's
    /// stock copy and before it wrote that folder's sentinel: recovery
    /// finishes it and clears the folder, and later switches go through.
    #[test]
    fn killed_before_the_displaced_folder_had_its_sentinel_later_switches_go_through() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        edited_with_stock_staged(root);
        crash(root, Operation::Switch, 3);
        // As if killed right after the folder was made: the note is there,
        // the folder empty, its sentinel not written yet.
        fs::remove_dir_all(root.join(DISPLACED)).unwrap();
        fs::create_dir(root.join(DISPLACED)).unwrap();
        assert!(displaced_mark(root).is_file());
        assert_eq!(
            recover_with(root, move_entry).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
        assert!(!root.join(DISPLACED).exists());
        assert!(!displaced_mark(root).exists());
        // Back and forth again, each displacing the other build's copy.
        crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_eq!(
            read(&game_dir(root).join(UNREALED)),
            format!("v469e:{UNREALED}{GAME_LOG}")
        );
        assert!(!root.join(DISPLACED).exists());
    }

    /// A folder only the note vouches for, because it is empty, that is not
    /// empty when it is to be used: refused, as one of anyone else's is.
    #[test]
    fn displacing_into_an_unproven_folder_that_filled_up_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        begin_displaced(root).unwrap();
        fs::remove_file(sentinel(&root.join(DISPLACED))).unwrap();
        put(&root.join(DISPLACED), "notes.txt", "the player's own file");
        let err = begin_displaced(root).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        assert!(!sentinel(&root.join(DISPLACED)).exists());
    }

    #[test]
    fn displacing_refuses_a_game_displaced_folder_without_its_mark() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        put(&root.join(DISPLACED), "notes.txt", "the player's own file");
        let err = begin_displaced(root).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        assert!(!displaced_mark(root).exists());
        assert_eq!(
            read(&root.join(DISPLACED).join("notes.txt")),
            "the player's own file"
        );
    }

    /// Making the folder for displaced copies stopped at any point, its
    /// sentinel half written included, never leaves a folder with something
    /// in it and no proof it is the launcher's: a later switch clears or
    /// uses it and goes through. One a stop leaves empty, then used, too.
    #[test]
    fn the_displaced_folder_interrupted_while_it_is_marked_blocks_no_later_switch() {
        let stop_at = |step: &'static str| {
            move |at: &str| {
                if at == step {
                    Err(io::Error::other("killed"))
                } else {
                    Ok(())
                }
            }
        };
        for steps in [&["made"][..], &["marking"], &["made", "marking"]] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            edited_with_stock_staged(root);
            let dir = root.join(DISPLACED);
            for step in steps {
                begin_displaced_with(root, &stop_at(step)).unwrap_err();
            }
            let empty = fs::read_dir(&dir).unwrap().next().is_none();
            let proven = read_nonce(&sentinel(&dir)) == read_nonce(&displaced_mark(root));
            assert!(empty || proven, "{steps:?}: {:?}", names(&dir));
            crate::ut99::boundary::testing::guarded(root, switch)
                .unwrap_or_else(|e| panic!("{steps:?}: {e}"));
            assert_eq!(
                read(&game_dir(root).join(UNREALED)),
                format!("v469e:{UNREALED}{GAME_LOG}"),
                "{steps:?}"
            );
            assert!(!dir.exists(), "{steps:?}");
            assert!(!displaced_mark(root).exists(), "{steps:?}");
        }
    }

    #[test]
    fn an_unchanged_unrealed_ini_stays_with_its_build() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        build_hashed(&game_dir(root), "v469e", OLD_OWNED, PLAYER);
        build_hashed(&staging_dir(root), "v469f", NEW_OWNED, &[]);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_eq!(
            read(&game_dir(root).join(UNREALED)),
            format!("v469f:{UNREALED}")
        );
        assert_eq!(
            read(&old_dir(root).join(UNREALED)),
            format!("v469e:{UNREALED}")
        );
        assert!(!kept_dir(root).exists());
    }

    #[test]
    fn first_install_moves_the_staged_tree_into_place() {
        let root = tempfile::tempdir().unwrap();
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert_eq!(summary.old_tag, None);
        assert_eq!(summary.new_tag, "v469f");
        assert_eq!(summary.carried, 0);
        assert_eq!(
            BuildRecord::load(&game_dir(root.path())).unwrap().tag,
            "v469f"
        );
        assert!(!staging_dir(root.path()).exists());
        assert!(!old_dir(root.path()).exists());
    }

    #[test]
    fn update_carries_the_players_files_and_drops_the_old_builds() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert_eq!(
            summary,
            SwitchSummary {
                carried: PLAYER.len(),
                left_behind: 0,
                kept: Vec::new(),
                set_aside: None,
                anti_cheat_dropped: 0,
                old_tag: Some("v469e".to_string()),
                new_tag: "v469f".to_string(),
            }
        );
        let game = game_dir(root.path());
        for relative in PLAYER {
            assert_eq!(read(&game.join(relative)), format!("v469e:{relative}"));
        }
        assert_eq!(read(&game.join("System/Core.dll")), "v469f:System/Core.dll");
        assert!(game.join("Textures/New.utx").is_file());
        assert!(!game.join("SystemLocalized/Old.int").exists());
        assert_eq!(BuildRecord::load(&game).unwrap().tag, "v469f");
        let old = old_dir(root.path());
        assert_eq!(BuildRecord::load(&old).unwrap().tag, "v469e");
        assert!(old.join("SystemLocalized/Old.int").is_file());
        assert!(!old.join("System/User.ini").exists());
        assert!(!staging_dir(root.path()).exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn leftover_old_tree_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        // The previous build of an earlier update, with its record, and a
        // demo and a screenshot recorded on it.
        build(&old_dir(root), "v469d", OLD_OWNED, &[]);
        let recorded = demo_and_screenshot("v469d", 9);
        put_files(&old_dir(root), &recorded);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_eq!(BuildRecord::load(&old_dir(root)).unwrap().tag, "v469e");
        assert!(!retired_dir(root).exists());
        assert!(!retiring_mark(root).exists());
        assert_in_game_once(root, &recorded, "replaced");
        assert_moved_aside_holds_only_its_build(root, Operation::Switch);
    }

    /// A previous build (v469e, with a demo on it) set aside by a switch,
    /// the game in use (v469f) and another build staged: a second switch
    /// would replace the previous build.
    fn previous_and_staged(root: &Path) {
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        put(
            &old_dir(root),
            "Demos/kept-back.dem",
            "demo on the previous build",
        );
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
    }

    fn switch_only(
        root: &Path,
        agreed: Option<&PreviousBuild>,
    ) -> Result<SwitchSummary, SwitchError> {
        crate::ut99::boundary::testing::guarded(root, |inside| {
            switch_replacing(inside, MayReplace::Only(agreed))
        })
    }

    /// A previous build whose folder identity can't be read is never the
    /// one agreed to, even when everything else matches what was shown.
    #[test]
    fn a_previous_build_without_a_readable_identity_is_never_the_one_agreed_to() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let shown = previous_build_now(root).unwrap().unwrap();
        assert!(shown.tree.is_some());
        assert!(shown.is_the_one(&shown));
        let unreadable = PreviousBuild {
            tree: None,
            ..shown.clone()
        };
        assert!(!unreadable.is_the_one(&unreadable));
        assert!(!unreadable.is_the_one(&shown));
    }

    /// PG's list a Repair was approved against is withdrawn before the
    /// switch, or while it walks the trees: refused before the journal is
    /// saved, so the previous build is not retired, nothing is journaled
    /// and the trees stay where they were. A list that stays offered
    /// switches as before.
    #[test]
    fn a_list_withdrawn_before_the_journal_refuses_the_switch_and_retires_nothing() {
        for still_offered in [0, 1] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            previous_and_staged(root);
            let shown = previous_build_now(root).unwrap().unwrap();
            let before = snapshot(root);
            let asked = std::cell::Cell::new(0);
            let listed = || {
                asked.set(asked.get() + 1);
                asked.get() <= still_offered
            };
            let err = crate::ut99::boundary::testing::guarded(root, |inside| {
                switch_listed(inside, MayReplace::Only(Some(&shown)), &listed)
            })
            .unwrap_err();
            assert!(matches!(err, SwitchError::ListChanged), "{err}");
            assert!(asked.get() > still_offered, "asked {}", asked.get());
            assert!(!journal_path(root).exists());
            assert!(!retired_dir(root).exists());
            assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469f");
            assert_eq!(BuildRecord::load(&old_dir(root)).unwrap().tag, "v469e");
            assert_eq!(BuildRecord::load(&staging_dir(root)).unwrap().tag, "v469g");
            if still_offered == 0 {
                assert_eq!(snapshot(root), before);
            }
        }
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let shown = previous_build_now(root).unwrap().unwrap();
        crate::ut99::boundary::testing::guarded(root, |inside| {
            switch_listed(inside, MayReplace::Only(Some(&shown)), &|| true)
        })
        .unwrap();
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469g");
    }

    /// A previous build whose folder can't be identified is refused, not
    /// asked about again: nothing moves, whatever was agreed. One whose
    /// identity reads, but is another, is asked about again.
    #[test]
    fn a_previous_build_that_cant_be_identified_is_refused_not_asked_again() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let shown = previous_build_now(root).unwrap().unwrap();
        let before = snapshot(root);
        UNREADABLE_IDENTITY.with(|on| on.set(true));
        let unreadable = previous_build_now(root).unwrap().unwrap();
        for agreed in [None, Some(&shown), Some(&unreadable)] {
            let err = switch_only(root, agreed).unwrap_err();
            assert!(
                matches!(&err, SwitchError::Unidentified { path } if path == &old_dir(root)),
                "{err}"
            );
            assert_eq!(snapshot(root), before);
            assert!(!journal_path(root).exists());
        }
        // Delete previous build still gets the player out.
        let deleted = crate::ut99::boundary::testing::guarded(root, discard_old);
        UNREADABLE_IDENTITY.with(|on| on.set(false));
        deleted.unwrap();
        assert!(!old_dir(root).exists());

        // Readable but another tree: asked again.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let other = PreviousBuild {
            tree: Some("another folder".into()),
            ..previous_build_now(root).unwrap().unwrap()
        };
        let err = switch_only(root, Some(&other)).unwrap_err();
        assert!(matches!(err, SwitchError::NotAgreed { .. }), "{err}");
    }

    /// On Windows a folder made under the same name and given the same
    /// creation time is another tree: its file ID differs.
    #[cfg(windows)]
    #[test]
    fn a_folder_put_in_place_with_the_same_creation_time_is_another_tree() {
        use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("game.old");
        fs::create_dir(&tree).unwrap();
        let first = tree_identity(&tree).unwrap();
        let created = fs::metadata(&tree).unwrap().created().unwrap();
        // Kept, so its file ID can't be handed out again.
        fs::rename(&tree, root.path().join("agreed")).unwrap();
        fs::create_dir(&tree).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&tree)
            .unwrap()
            .set_times(fs::FileTimes::new().set_created(created))
            .unwrap();
        assert_eq!(fs::metadata(&tree).unwrap().created().unwrap(), created);
        assert_ne!(tree_identity(&tree).unwrap(), first);
    }

    /// The previous build the player agreed to replace, swapped for another
    /// tree of the same release, architecture and archive with the note left
    /// as it was: that tree is not the one agreed to, and nothing moves.
    #[test]
    fn a_previous_build_swapped_for_an_identical_release_is_not_the_one_agreed_to() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let shown = previous_build_now(root).unwrap().unwrap();
        // The agreed tree is moved out (kept, so nothing of it is reused)
        // and a tree of the same build, with a file of its own, put there.
        let aside = tempfile::tempdir().unwrap();
        fs::rename(old_dir(root), aside.path().join("agreed")).unwrap();
        build(&old_dir(root), "v469e", OLD_OWNED, &[]);
        put(
            &old_dir(root),
            "Maps/OnlyHere.unr",
            "only in the other tree",
        );
        let replacement = previous_build_now(root).unwrap().unwrap();
        assert_eq!(
            (&replacement.tag, replacement.arch, replacement.sha256),
            (&shown.tag, shown.arch, shown.sha256)
        );
        assert_eq!(replacement.note, shown.note);
        let before = snapshot(root);
        let err = switch_only(root, Some(&shown)).unwrap_err();
        assert!(matches!(err, SwitchError::NotAgreed { .. }), "{err}");
        assert_eq!(snapshot(root), before);
        assert!(!journal_path(root).exists());
        // The tree there now, as shown again, is replaced.
        switch_only(root, Some(&replacement)).unwrap();
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469g");
    }

    /// When, during a switch that may replace only the previous build
    /// agreed to, that build is swapped for another.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SwapAt {
        /// After the agreement is checked, before the previous build's demos
        /// and screenshots move.
        BeforeSalvage,
        /// While the move of the previous build's first demo or screenshot
        /// into the game waits to be tried again.
        SalvageRetryWait,
        /// While the trees are walked, before the journal is saved.
        Planning,
        /// Right after the journal is saved and before the note changes.
        JournalSaved,
        /// While the move of the previous build out of the way waits to be
        /// tried again.
        RetryWait,
        /// While the previous build is marked to be deleted, before its
        /// sentinel is made.
        MarkingSentinel,
        /// While the previous build is marked to be deleted, after its
        /// sentinel is made and before the note is written.
        MarkingNote,
    }

    /// The previous build agreed to is swapped, at `at`, for a backup of the
    /// same build the launcher made, with a file, a demo, a screenshot and,
    /// when `own_sentinel`, a sentinel of its own. The switch stops before
    /// anything of that backup moves and asks again; the backup is byte for
    /// byte as it was (it gains no sentinel and keeps its own), nothing of it
    /// is in the game, the game and the staged build are as they were (but
    /// for the agreed build's demo, which it gives the game before the
    /// swap), the note is the one before and nothing is left to recover.
    fn a_swapped_previous_build_is_left_alone(at: SwapAt, own_sentinel: bool) {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let shown = previous_build_now(root).unwrap().unwrap();
        let noted = fs::read(root.join(OLD_NOTE)).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let backup = elsewhere.path().join("backup");
        build(&backup, "v469e", OLD_OWNED, &[]);
        put(&backup, "Maps/OnlyInTheBackup.unr", "only in the backup");
        put(&backup, "Demos/backup.dem", "demo only in the backup");
        put(
            &backup,
            "System/Screenshots/Shot00042.png",
            "screenshot only in the backup",
        );
        if own_sentinel {
            put(&backup, SENTINEL, "the backup's own sentinel");
        }
        let backup_before = snapshot(&backup);
        let game_before = snapshot(&game_dir(root));
        let staged_before = snapshot(&staging_dir(root));
        let agreed_moved = elsewhere.path().join("agreed");
        let swap = || {
            fs::rename(old_dir(root), &agreed_moved).unwrap();
            fs::rename(&backup, old_dir(root)).unwrap();
        };
        let hook_paths = (old_dir(root), agreed_moved.clone(), backup.clone());
        let mut hooked = false;
        MARKING.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |step| {
                let now = match step {
                    Marking::Sentinel => SwapAt::MarkingSentinel,
                    Marking::Note => SwapAt::MarkingNote,
                };
                if now == at && !hooked {
                    hooked = true;
                    let (old, moved, backup) = &hook_paths;
                    fs::rename(old, moved).unwrap();
                    fs::rename(backup, old).unwrap();
                }
            }));
        });
        let calls = std::cell::Cell::new(0);
        let still = || {
            calls.set(calls.get() + 1);
            let now = match calls.get() {
                1 => SwapAt::BeforeSalvage,
                2 => SwapAt::Planning,
                _ => return Ok(()),
            };
            if now == at {
                swap();
            }
            Ok(())
        };
        let save = |journal: &Journal, root: &Path| {
            Journal::save(journal, root)?;
            if at == SwapAt::JournalSaved {
                swap();
            }
            Ok(())
        };
        let mut waited = false;
        let rename = |from: &Path, to: &Path| {
            let now = if to == retired_dir(root).as_path() {
                Some(SwapAt::RetryWait)
            } else if from.starts_with(old_dir(root)) && to.starts_with(game_dir(root)) {
                Some(SwapAt::SalvageRetryWait)
            } else {
                None
            };
            if now == Some(at) && !waited {
                waited = true;
                swap();
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            move_entry(from, to)
        };
        let err = replace_with(
            root,
            Operation::Switch,
            MayReplace::Only(Some(&shown)),
            rename,
            save,
            &still,
        )
        .unwrap_err();
        MARKING.with(|hook| *hook.borrow_mut() = None);

        // Asked again about the backup there now.
        assert!(
            matches!(
                &err,
                SwitchError::NotAgreed { found: Some(found) }
                    if found.tag == shown.tag && found.tree.is_some() && found.tree != shown.tree
                        && found.note == shown.note
            ),
            "{at:?}: {err}"
        );
        assert_eq!(snapshot(&old_dir(root)), backup_before, "{at:?}");
        let mut game_now = snapshot(&game_dir(root));
        if !matches!(at, SwapAt::BeforeSalvage | SwapAt::SalvageRetryWait) {
            assert_eq!(
                game_now.remove(&key("Demos/kept-back.dem")),
                Some(Some(b"demo on the previous build".to_vec())),
                "{at:?}"
            );
            if !game_before.contains_key("Demos") {
                game_now.remove("Demos");
            }
        }
        assert_eq!(game_now, game_before, "{at:?}");
        assert_eq!(snapshot(&staging_dir(root)), staged_before, "{at:?}");
        assert_eq!(fs::read(root.join(OLD_NOTE)).unwrap(), noted, "{at:?}");
        assert!(!journal_path(root).exists(), "{at:?}");
        assert!(!retired_dir(root).exists(), "{at:?}");
        assert!(!retiring_mark(root).exists(), "{at:?}");
        assert!(!root.join(DISPLACED).exists(), "{at:?}");
        assert!(
            matches!(recover_with(root, move_entry).unwrap(), Recovery::Nothing),
            "{at:?}"
        );
    }

    /// When PG's list a Repair was approved against is withdrawn.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum WithdrawnAt {
        /// After the walk, before the previous build's demos move.
        BeforeSalvage,
        /// While the move of the previous build's first demo into the game
        /// waits to be tried again.
        SalvageRetryWait,
        /// While the journal is saved.
        JournalSaved,
        /// While the first move of the trees waits to be tried again.
        RetryWait,
    }

    /// PG's list is withdrawn at `at`, with a previous build to retire
    /// (`leftover`) or none: the switch is refused before any tree moves,
    /// what it wrote is undone (journal, note, marks) and nothing is left to
    /// recover. The trees are byte for byte as they were, but for the
    /// previous build's demo the game got before the list changed.
    fn a_withdrawn_list_moves_no_tree(at: WithdrawnAt, leftover: bool) {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let may = if leftover {
            previous_and_staged(root);
            Some(previous_build_now(root).unwrap().unwrap())
        } else {
            installed(root);
            None
        };
        let mut before = snapshot(root);
        let note_before = fs::read(root.join(OLD_NOTE)).ok();
        let offered = std::cell::Cell::new(true);
        let listed = || offered.get();
        let calls = std::cell::Cell::new(0);
        let still = || {
            calls.set(calls.get() + 1);
            if at == WithdrawnAt::BeforeSalvage && calls.get() == 1 {
                offered.set(false);
            }
            Ok(())
        };
        let save = |journal: &Journal, root: &Path| {
            Journal::save(journal, root)?;
            if at == WithdrawnAt::JournalSaved {
                offered.set(false);
            }
            Ok(())
        };
        let mut waited = false;
        let rename = |from: &Path, to: &Path| {
            let first = if leftover {
                to == retired_dir(root).as_path()
            } else {
                from == game_dir(root).as_path() && to == old_dir(root).as_path()
            };
            let now = if first {
                Some(WithdrawnAt::RetryWait)
            } else if from.starts_with(old_dir(root)) && to.starts_with(game_dir(root)) {
                Some(WithdrawnAt::SalvageRetryWait)
            } else {
                None
            };
            if now == Some(at) && !waited {
                waited = true;
                offered.set(false);
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            move_entry(from, to)
        };
        let may = match &may {
            Some(shown) => MayReplace::Only(Some(shown)),
            None => MayReplace::Any,
        };
        let err = replace_listed(root, Operation::Switch, may, rename, save, &still, &listed)
            .unwrap_err();
        let context = format!("{at:?}, leftover {leftover}");
        assert!(matches!(err, SwitchError::ListChanged), "{context}: {err}");
        let salvaged = leftover
            && !matches!(
                at,
                WithdrawnAt::BeforeSalvage | WithdrawnAt::SalvageRetryWait
            );
        if salvaged {
            // The previous build's demo went to the game before the change.
            let demo = before.remove(&key("game.old/Demos/kept-back.dem")).unwrap();
            before.insert(key("game/Demos/kept-back.dem"), demo);
            before.entry(key("game/Demos")).or_insert(None);
        }
        assert_eq!(snapshot(root), before, "{context}");
        assert_eq!(fs::read(root.join(OLD_NOTE)).ok(), note_before, "{context}");
        assert!(!journal_path(root).exists(), "{context}");
        assert!(
            matches!(recover_with(root, move_entry).unwrap(), Recovery::Nothing),
            "{context}"
        );
    }

    #[test]
    fn a_list_withdrawn_before_the_previous_build_s_demos_move_moves_nothing() {
        a_withdrawn_list_moves_no_tree(WithdrawnAt::BeforeSalvage, true);
        a_withdrawn_list_moves_no_tree(WithdrawnAt::SalvageRetryWait, true);
    }

    #[test]
    fn a_list_withdrawn_while_the_journal_is_saved_moves_no_tree() {
        a_withdrawn_list_moves_no_tree(WithdrawnAt::JournalSaved, false);
        a_withdrawn_list_moves_no_tree(WithdrawnAt::JournalSaved, true);
    }

    #[test]
    fn a_list_withdrawn_while_the_first_move_waits_to_be_retried_moves_no_tree() {
        a_withdrawn_list_moves_no_tree(WithdrawnAt::RetryWait, false);
        a_withdrawn_list_moves_no_tree(WithdrawnAt::RetryWait, true);
    }

    #[test]
    fn a_previous_build_swapped_before_its_demos_move_gives_none_of_them() {
        a_swapped_previous_build_is_left_alone(SwapAt::BeforeSalvage, true);
    }

    #[test]
    fn a_previous_build_swapped_while_its_first_demo_waits_to_be_retried_gives_none_of_them() {
        a_swapped_previous_build_is_left_alone(SwapAt::SalvageRetryWait, true);
    }

    #[test]
    fn a_previous_build_swapped_while_the_switch_plans_is_not_replaced() {
        a_swapped_previous_build_is_left_alone(SwapAt::Planning, true);
    }

    #[test]
    fn a_previous_build_swapped_after_the_journal_is_saved_is_not_replaced() {
        a_swapped_previous_build_is_left_alone(SwapAt::JournalSaved, true);
    }

    #[test]
    fn a_previous_build_swapped_while_its_move_waits_to_be_retried_is_not_replaced() {
        a_swapped_previous_build_is_left_alone(SwapAt::RetryWait, true);
    }

    #[test]
    fn a_previous_build_swapped_while_its_sentinel_is_made_is_not_replaced_or_marked() {
        for own_sentinel in [true, false] {
            a_swapped_previous_build_is_left_alone(SwapAt::MarkingSentinel, own_sentinel);
        }
    }

    #[test]
    fn a_previous_build_swapped_while_its_note_is_written_is_not_replaced_or_marked() {
        for own_sentinel in [true, false] {
            a_swapped_previous_build_is_left_alone(SwapAt::MarkingNote, own_sentinel);
        }
    }

    #[test]
    fn a_switch_replaces_only_the_previous_build_agreed_to() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let shown = previous_build_now(root).unwrap().unwrap();
        assert_eq!(
            (shown.tag.as_str(), shown.arch),
            ("v469e", Arch::WindowsAmd64)
        );
        let noted = fs::read(root.join(OLD_NOTE)).unwrap();
        assert!(shown.set_aside_at.is_some_and(|at| at > 1_700_000_000));

        // None agreed to, or another tree of the same build: nothing moves,
        // the demo on the previous build included, and the note stays.
        let before = snapshot(root);
        let other = PreviousBuild {
            note: Some("1 another tree".into()),
            set_aside_at: Some(1),
            ..shown.clone()
        };
        for agreed in [None, Some(&other)] {
            let err = switch_only(root, agreed).unwrap_err();
            assert!(
                matches!(&err, SwitchError::NotAgreed { found } if found.as_deref() == Some(&shown)),
                "{err}"
            );
            assert_eq!(snapshot(root), before);
            assert_eq!(fs::read(root.join(OLD_NOTE)).unwrap(), noted);
            assert!(!journal_path(root).exists());
        }

        // The one shown: replaced, and the tree set aside now is told apart.
        switch_only(root, Some(&shown)).unwrap();
        let now = previous_build_now(root).unwrap().unwrap();
        assert_eq!(now.tag, "v469f");
        assert_ne!(now.note, shown.note);
        assert_eq!(
            read(&game_dir(root).join("Demos/kept-back.dem")),
            "demo on the previous build"
        );
    }

    #[test]
    fn with_no_previous_build_an_agreement_for_none_switches() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        switch_only(root, None).unwrap();
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469f");
        assert_eq!(previous_build_now(root).unwrap().unwrap().tag, "v469e");
    }

    /// The journal of a switch can't be saved: the note about the previous
    /// build is byte for byte the one before, as is everything else.
    #[test]
    fn a_switch_whose_journal_cant_be_saved_leaves_the_previous_build_s_note() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
        let noted = fs::read(root.join(OLD_NOTE)).unwrap();
        let before = snapshot(root);
        let fail = |_: &Journal, _: &Path| Err(io::Error::other("injected failure"));
        let err = replace_with(
            root,
            Operation::Switch,
            MayReplace::Any,
            move_entry,
            fail,
            &unchecked,
        )
        .unwrap_err();
        assert!(matches!(err, SwitchError::NotStarted(_)), "{err}");
        assert_eq!(fs::read(root.join(OLD_NOTE)).unwrap(), noted);
        assert_eq!(snapshot(root), before);
        assert!(!journal_path(root).exists());
    }

    #[test]
    fn the_note_of_the_previous_build_follows_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        previous_and_staged(root);
        let noted = fs::read(root.join(OLD_NOTE)).unwrap();
        // A switch undone: the previous build is the one noted before.
        let err = replace(root, Operation::Switch, failing_on(&[4])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(fs::read(root.join(OLD_NOTE)).unwrap(), noted);
        // Gone back: no previous build, no note.
        discard_staged_with(root, move_entry).unwrap();
        crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert!(previous_build_now(root).unwrap().is_none());
        assert!(!root.join(OLD_NOTE).exists());
        // Switched again, then the previous build deleted.
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert!(root.join(OLD_NOTE).is_file());
        discard_old_with(root, move_entry).unwrap();
        assert!(!root.join(OLD_NOTE).exists());
    }

    /// A `game.old` the launcher can't show it made: a copy of a game, a
    /// backup, a demo and a screenshot, and no build record (`record` is
    /// `None`) or `record` as the record file's content.
    fn unproven_previous_build(root: &Path, record: Option<&str>) {
        let old = old_dir(root);
        put(&old, "System/Core.dll", "a copy of the game");
        put(&old, "MyBackup.dat", "backup");
        put_files(&old, &demo_and_screenshot("backup", 8));
        if let Some(content) = record {
            put(&old, RECORD_FILE, content);
        }
    }

    #[test]
    fn update_and_reinstall_refuse_a_previous_build_the_launcher_did_not_make() {
        // Staged as the launcher stages: its note first.
        type Setup = (&'static str, fn(&Path));
        let setups: [Setup; 2] = [
            ("update", |root| {
                begin_staging(root).unwrap();
                installed(root);
            }),
            ("reinstall", |root| {
                begin_staging(root).unwrap();
                reinstall_staged(root);
            }),
        ];
        for (name, setup) in setups {
            for record in [None, Some("not a record"), Some(r#"{"tag":1}"#)] {
                let root = tempfile::tempdir().unwrap();
                let root = root.path();
                setup(root);
                unproven_previous_build(root, record);
                let before = snapshot(root);
                let context = format!("{name}, record {record:?}");
                let err = crate::ut99::boundary::testing::guarded(root, switch).unwrap_err();
                assert!(
                    matches!(&err, SwitchError::Refused { path, .. } if *path == old_dir(root)),
                    "{context}: {err}"
                );
                let named = old_dir(root).display().to_string();
                assert!(err.to_string().contains(&named), "{context}: {err}");
                assert_eq!(snapshot(root), before, "{context}");
            }
        }
    }

    #[test]
    fn checking_the_previous_build_only_reads_and_answers_as_an_update_would() {
        // No game.old, then a previous build of the launcher's.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        begin_staging(root).unwrap();
        installed(root);
        let before = snapshot(root);
        check_previous_build(root).unwrap();
        assert_eq!(snapshot(root), before);
        build(&old_dir(root), "v469d", OLD_OWNED, &[]);
        put_files(&old_dir(root), &demo_and_screenshot("v469d", 9));
        let before = snapshot(root);
        check_previous_build(root).unwrap();
        assert_eq!(snapshot(root), before);

        // Without a valid record: refused with the update's own words, and
        // not a byte changed in game, game.new or game.old.
        for record in [None, Some("not a record"), Some(r#"{"tag":1}"#)] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            begin_staging(root).unwrap();
            installed(root);
            unproven_previous_build(root, record);
            let before = snapshot(root);
            let err = check_previous_build(root).unwrap_err();
            assert!(
                matches!(&err, SwitchError::Refused { path, .. } if *path == old_dir(root)),
                "{record:?}: {err}"
            );
            assert_eq!(snapshot(root), before, "{record:?}");
            let by_update = crate::ut99::boundary::testing::guarded(root, switch).unwrap_err();
            assert_eq!(err.to_string(), by_update.to_string(), "{record:?}");
            assert_eq!(snapshot(root), before, "{record:?}");
        }

        // A file where the folder would be.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        put(root, OLD, "a file");
        let before = snapshot(root);
        let err = check_previous_build(root).unwrap_err();
        assert!(
            matches!(&err, SwitchError::Refused { path, .. } if *path == old_dir(root)),
            "{err}"
        );
        assert_eq!(snapshot(root), before);
    }

    // Making a link on Windows needs rights a test can't count on.
    #[cfg(unix)]
    #[test]
    fn checking_the_previous_build_refuses_a_link_and_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("tree");
        build(&target, "v469d", OLD_OWNED, &[]);
        std::os::unix::fs::symlink(&target, old_dir(root)).unwrap();
        let before = (snapshot(root), snapshot(&target));
        let err = check_previous_build(root).unwrap_err();
        assert!(
            matches!(&err, SwitchError::Refused { path, .. } if *path == old_dir(root)),
            "{err}"
        );
        assert_eq!((snapshot(root), snapshot(&target)), before);
    }

    #[test]
    fn anti_cheat_files_in_system_are_dropped_and_lookalikes_carried() {
        let root = tempfile::tempdir().unwrap();
        let anti_cheat = [
            "System/ACEv14g_C.u",
            "System/ACEv14g_C.dll",
            "System/ACEv14g_Cdll.u",
            "System/IACEv14.u",
            "System/NPLoader_v27.u",
            "System/NPLoaderLL_v27.dll",
            "System/NPLoaderLLU_v27.u",
            "System/NPLoader.ini",
            "System/ACE.ini",
            "system/acev15_c.u",
        ];
        let kept = [
            "Maps/ACE-Arena.unr",
            "System/Acetone.u",
            "System/Mods/ACEv14g_C.u",
        ];
        let others: Vec<&str> = anti_cheat.iter().chain(&kept).copied().collect();
        build(&game_dir(root.path()), "v469e", OLD_OWNED, &others);
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert_eq!(summary.anti_cheat_dropped, anti_cheat.len());
        assert_eq!(summary.carried, kept.len());
        let game = game_dir(root.path());
        for relative in anti_cheat {
            assert!(!game.join(relative).exists(), "{relative} was carried");
            assert!(old_dir(root.path()).join(relative).is_file());
        }
        for relative in kept {
            assert!(game.join(relative).is_file(), "{relative} was dropped");
        }
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn anti_cheat_rule_matches_only_ace_and_nploader_names_in_system() {
        for name in [
            "System/ACEv14g_C.u",
            "SYSTEM/iacev14.u",
            "System/ACE.ini",
            "System/NPLoader.ini",
            "System/nploaderll_v27.dll",
        ] {
            assert!(is_anti_cheat(name), "{name}");
        }
        for name in [
            "System/Acetone.u",
            "System/ACEvil.u",
            "System/Aces.u",
            "System/IACEtone.u",
            "Maps/ACEv14.unr",
            "System/Sub/NPLoader.ini",
            "Sys",
        ] {
            assert!(!is_anti_cheat(name), "{name}");
        }
    }

    #[test]
    fn path_the_new_build_has_in_other_case_is_kept() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Maps/CTF-Coret.unr", "textures/Mine.utx"],
        );
        build(
            &staging_dir(root.path()),
            "v469f",
            &["maps/ctf-coret.unr", "Textures/New.utx"],
            &[],
        );
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (1, 1));
        let kept_at = kept_dir(root.path()).join("v469e-1/Maps/CTF-Coret.unr");
        assert_eq!(
            summary.kept,
            [KeptFile {
                original: PathBuf::from("Maps/CTF-Coret.unr"),
                kept_at: kept_at.clone(),
            }]
        );
        assert_eq!(read(&kept_at), "v469e:Maps/CTF-Coret.unr");
        let game = game_dir(root.path());
        assert_eq!(
            read(&game.join("maps/ctf-coret.unr")),
            "v469f:maps/ctf-coret.unr"
        );
        // Carried into the new build's own spelling of the folder; the old
        // tree's spellings are nowhere in the game.
        assert_eq!(names(&game), ["Textures", RECORD_FILE, "maps"]);
        assert_eq!(names(&game.join("Textures")), ["Mine.utx", "New.utx"]);
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn player_file_where_the_new_build_has_a_file_for_its_folder_or_the_reverse_is_kept() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Help/ReadMe.txt", "Music"],
        );
        build(
            &staging_dir(root.path()),
            "v469f",
            &["help", "music/Track.umx"],
            &[],
        );
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (0, 2));
        let kept = kept_dir(root.path()).join("v469e-1");
        assert_eq!(read(&kept.join("Help/ReadMe.txt")), "v469e:Help/ReadMe.txt");
        assert_eq!(read(&kept.join("Music")), "v469e:Music");
        let game = game_dir(root.path());
        assert_eq!(read(&game.join("help")), "v469f:help");
        assert_eq!(read(&game.join("music/Track.umx")), "v469f:music/Track.umx");
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn ownership_ignores_case() {
        let root = tempfile::tempdir().unwrap();
        build(&game_dir(root.path()), "v469e", &["System/Core.dll"], &[]);
        fs::rename(
            game_dir(root.path()).join("System/Core.dll"),
            game_dir(root.path()).join("System/CORE.DLL"),
        )
        .unwrap();
        // The new build does not ship the file, so only ownership keeps it out.
        build(
            &staging_dir(root.path()),
            "v469f",
            &["Textures/New.utx"],
            &[],
        );
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (0, 0));
        assert!(!game_dir(root.path()).join("System").exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn missing_staged_record_refuses_and_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        fs::remove_file(staging_dir(root.path()).join(RECORD_FILE)).unwrap();
        let before = snapshot(root.path());
        let err = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap_err();
        assert!(matches!(err, SwitchError::Incoming { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn missing_record_in_use_refuses_and_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        put(&old_dir(root.path()), "stale.txt", "stale");
        fs::remove_file(game_dir(root.path()).join(RECORD_FILE)).unwrap();
        let before = snapshot(root.path());
        let err = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap_err();
        assert!(matches!(err, SwitchError::Current { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    /// [`move_entry`], failing on the given calls (1-based).
    fn failing_on(calls: &'static [usize]) -> impl FnMut(&Path, &Path) -> io::Result<()> {
        let mut count = 0;
        move |from, to| {
            count += 1;
            if calls.contains(&count) {
                Err(io::Error::other(format!("injected failure #{count}")))
            } else {
                move_entry(from, to)
            }
        }
    }

    /// [`move_entry`], but right before a move onto `at` a file with
    /// `content` appears there, as one the player saves at that moment.
    fn appearing_at(at: PathBuf, content: String) -> impl FnMut(&Path, &Path) -> io::Result<()> {
        move |from, to| {
            if to == at.as_path() && !at.exists() {
                fs::write(&at, &content).unwrap();
            }
            move_entry(from, to)
        }
    }

    #[test]
    fn failure_in_the_middle_of_the_carry_puts_everything_back() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let before = snapshot(root.path());
        // Calls 1 and 2 move the trees, 3.. carry files: fail the third carry.
        let err = replace(root.path(), Operation::Switch, failing_on(&[5])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn failure_moving_the_new_build_in_puts_the_game_back() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let before = snapshot(root.path());
        let err = replace(root.path(), Operation::Switch, failing_on(&[2])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn failed_roll_back_says_where_everything_is() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        // The second carry fails (call 4), then putting back the first carried
        // file fails too (call 5).
        let err = replace(root.path(), Operation::Switch, failing_on(&[4, 5])).unwrap_err();
        let SwitchError::NotRestored {
            previous,
            incoming,
            stranded,
            ..
        } = err
        else {
            panic!("expected NotRestored, got {err}");
        };
        assert_eq!(previous, old_dir(root.path()));
        assert_eq!(incoming, game_dir(root.path()));
        assert_eq!(stranded.len(), 1);
        assert!(stranded[0].is_file());
        assert!(stranded[0].starts_with(game_dir(root.path())));
    }

    #[test]
    fn revert_brings_back_the_old_build_with_changes_made_on_the_new_one() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        let game = game_dir(root.path());
        put(&game, "System/User.ini", "changed on v469f");
        put(&game, "Maps/Downloaded.unr", "downloaded on v469f");
        put(&game, "System/ACEv14h_C.u", "sent for v469f");

        crate::ut99::boundary::testing::guarded(root.path(), revert).unwrap();
        assert_eq!(BuildRecord::load(&game).unwrap().tag, "v469e");
        assert_eq!(read(&game.join("System/User.ini")), "changed on v469f");
        assert_eq!(
            read(&game.join("Maps/Downloaded.unr")),
            "downloaded on v469f"
        );
        assert_eq!(read(&game.join("Cache/abc.uxx")), "v469e:Cache/abc.uxx");
        assert!(game.join("SystemLocalized/Old.int").is_file());
        assert!(!game.join("Textures/New.utx").exists());
        assert!(!game.join("System/ACEv14h_C.u").exists());
        let staged = staging_dir(root.path());
        assert_eq!(BuildRecord::load(&staged).unwrap().tag, "v469f");
        assert!(staged.join("Textures/New.utx").is_file());
        assert!(!old_dir(root.path()).exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Revert);
    }

    #[test]
    fn discard_old_deletes_the_previous_tree_and_tolerates_none() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        crate::ut99::boundary::testing::guarded(root.path(), discard_old).unwrap();
        assert!(!old_dir(root.path()).exists());
        assert!(game_dir(root.path()).join("System/User.ini").is_file());
        crate::ut99::boundary::testing::guarded(root.path(), discard_old).unwrap();
    }

    type Snapshot = BTreeMap<String, Option<Vec<u8>>>;

    /// The whole install after `setup` on a fresh root.
    fn install_snapshot(setup: impl Fn(&Path)) -> Snapshot {
        let root = tempfile::tempdir().unwrap();
        setup(root.path());
        snapshot(root.path())
    }

    /// The new build in use after a switch, with a map downloaded on it: where
    /// a revert starts.
    fn switched(root: &Path) {
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        put(
            &game_dir(root),
            "Maps/Downloaded.unr",
            "downloaded on v469f",
        );
    }

    /// The player's files of [`installed`], with their contents.
    fn installed_players_files() -> Vec<(String, String)> {
        PLAYER
            .iter()
            .map(|relative| (relative.to_string(), format!("v469e:{relative}")))
            .collect()
    }

    /// The player's files of [`switched`], with their contents.
    fn switched_players_files() -> Vec<(String, String)> {
        let mut files = installed_players_files();
        files.push((
            "Maps/Downloaded.unr".to_string(),
            "downloaded on v469f".to_string(),
        ));
        files
    }

    /// Each of `files` is in the game in use with its content, and that
    /// content is nowhere else under `root`.
    fn assert_in_game_once(root: &Path, files: &[(String, String)], context: &str) {
        let everything = snapshot(root);
        for (relative, content) in files {
            assert_eq!(
                read(&game_dir(root).join(relative)),
                *content,
                "{context}: {relative}"
            );
            let copies = everything
                .values()
                .filter(|bytes| bytes.as_deref() == Some(content.as_bytes()))
                .count();
            assert_eq!(copies, 1, "{context}: {relative}");
        }
    }

    /// Run `operation` with `rename` doing every move, and stop it the way a
    /// killed launcher stops: rename call `crash_at` (1-based) panics, so
    /// neither it nor anything after it runs, the roll back included.
    fn crash_with<F>(root: &Path, operation: Operation, crash_at: usize, mut rename: F)
    where
        F: FnMut(&Path, &Path) -> io::Result<()>,
    {
        let mut count = 0;
        let crashing = |from: &Path, to: &Path| {
            count += 1;
            if count == crash_at {
                panic!("simulated crash before rename #{count}");
            }
            rename(from, to)
        };
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| replace(root, operation, crashing)));
        assert!(
            outcome.is_err(),
            "the {operation:?} ended before rename #{crash_at}"
        );
    }

    fn crash(root: &Path, operation: Operation, crash_at: usize) {
        crash_with(root, operation, crash_at, move_entry);
    }

    /// Run `operation` to the end and put its journal back, as when the
    /// launcher is killed right before removing it.
    fn crash_before_removing_the_journal(root: &Path, operation: Operation) {
        let journal = journal_path(root);
        let mut saved = None;
        replace(root, operation, |from: &Path, to: &Path| {
            saved.get_or_insert_with(|| fs::read(&journal).unwrap());
            move_entry(from, to)
        })
        .unwrap();
        fs::write(&journal, saved.unwrap()).unwrap();
    }

    /// Each of `kept` (original path and content) is exactly once under
    /// `root`: in [`kept_dir`] when `in_kept`, else in the game in use at its
    /// original path.
    fn assert_kept_once(root: &Path, kept: &[(String, String)], in_kept: bool, context: &str) {
        let everything = snapshot(root);
        for (relative, content) in kept {
            let places: Vec<&String> = everything
                .iter()
                .filter(|(_, bytes)| bytes.as_deref() == Some(content.as_bytes()))
                .map(|(path, _)| path)
                .collect();
            assert_eq!(places.len(), 1, "{context}: {relative} at {places:?}");
            let place = Path::new(places[0]);
            let wanted = if in_kept {
                place.starts_with(KEPT) && place.ends_with(relative)
            } else {
                place == Path::new(GAME).join(relative)
            };
            assert!(wanted, "{context}: {relative} is at {}", place.display());
        }
    }

    /// The note about a previous build set aside before the operation under
    /// test ([`OLD_NOTE`]): when and its nonce.
    const BEFORE_NOTE: &str = "1700000000 the-previous-build-before";

    /// Write [`BEFORE_NOTE`] into `root`.
    fn noted(root: &Path) {
        fs::write(root.join(OLD_NOTE), BEFORE_NOTE).unwrap();
    }

    /// Recover `root` after a crash and check it went the `expected` way, left
    /// exactly `want` behind with every one of `files` in the game once and
    /// each of `kept` once (back in the game when rolled back, in
    /// [`kept_dir`] when finished), that the note about the previous build
    /// ([`BEFORE_NOTE`] before the operation) is the one before when undone
    /// and the operation's own when finished, and that the trees can move
    /// again (re-staging the new build if needed).
    fn check_recovery(
        root: &Path,
        context: &str,
        expected: Recovery,
        want: &Snapshot,
        files: &[(String, String)],
        kept: &[(String, String)],
    ) {
        assert!(journal_path(root).is_file(), "{context}: no journal");
        let planned = Journal::load(&journal_path(root))
            .unwrap()
            .unwrap()
            .note
            .unwrap_or_else(|| panic!("{context}: the journal has no note"));
        assert_eq!(planned.before.as_deref(), Some(BEFORE_NOTE), "{context}");
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root, recover)
                .unwrap()
                .recovery,
            expected,
            "{context}"
        );
        assert!(!journal_path(root).exists(), "{context}");
        let note = match expected {
            Recovery::Finished(_) => planned.after.clone(),
            _ => planned.before.clone(),
        };
        if expected == Recovery::Finished(Operation::Switch) {
            assert!(
                note.as_deref().is_some_and(|n| n != BEFORE_NOTE),
                "{context}"
            );
        }
        assert_eq!(read_nonce(&root.join(OLD_NOTE)), note, "{context}: note");
        if old_dir(root).exists() {
            let previous = previous_build_now(root).unwrap().unwrap();
            assert_eq!(previous.note, note, "{context}: previous build");
            let at = note
                .as_deref()
                .and_then(|n| n.split_once(' ')?.0.parse().ok());
            assert_eq!(previous.set_aside_at, at, "{context}: set aside at");
        }
        BuildRecord::load(&game_dir(root)).unwrap();
        assert_in_game_once(root, files, context);
        let finished = matches!(expected, Recovery::Finished(_));
        assert_kept_once(root, kept, finished, context);
        if let Recovery::Finished(operation) = expected {
            assert_moved_aside_holds_only_its_build(root, operation);
        }
        assert_eq!(&snapshot(root), want, "{context}");

        if !staging_dir(root).exists() {
            build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
        }
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let context = format!("{context}, then switch");
        assert_in_game_once(root, files, &context);
        let everything = snapshot(root);
        for (relative, content) in kept {
            let copies = everything
                .values()
                .filter(|bytes| bytes.as_deref() == Some(content.as_bytes()))
                .count();
            assert_eq!(copies, 1, "{context}: {relative}");
        }
    }

    /// Kill `operation`, started from `setup`, at every point it can stop:
    /// before rename 1 (journal written, nothing moved), 2 (the game moved
    /// aside), 3 (the other tree moved in, nothing carried), every later one
    /// (after that many carried or kept files), and after the last of them,
    /// before the journal is removed; and check what [`recover`] makes of
    /// each. `files` are the player's files it carries, `kept` the ones it
    /// keeps.
    fn kill_at_every_step(
        setup: fn(&Path),
        operation: Operation,
        files: &[(String, String)],
        kept: &[(String, String)],
    ) {
        let before = install_snapshot(setup);
        let finished = install_snapshot(|root| {
            setup(root);
            replace(root, operation, move_entry).unwrap();
        });
        let moves = files.len() + kept.len();
        for crash_at in 1..=moves + 2 {
            let root = tempfile::tempdir().unwrap();
            setup(root.path());
            noted(root.path());
            crash(root.path(), operation, crash_at);
            if crash_at == 1 {
                let journal = Journal::load(&journal_path(root.path())).unwrap().unwrap();
                assert_eq!(journal.moves.len(), moves);
                let kept_moves = journal.moves.iter().filter(|m| m.kept).count();
                assert_eq!(kept_moves, kept.len());
            }
            let (expected, want) = if crash_at <= 2 {
                (Recovery::RolledBack(operation), &before)
            } else {
                (Recovery::Finished(operation), &finished)
            };
            let context = format!("{operation:?} killed before rename #{crash_at}");
            check_recovery(root.path(), &context, expected, want, files, kept);
        }
        let root = tempfile::tempdir().unwrap();
        setup(root.path());
        noted(root.path());
        crash_before_removing_the_journal(root.path(), operation);
        let context = format!("{operation:?} killed after the last carry");
        let expected = Recovery::Finished(operation);
        check_recovery(root.path(), &context, expected, &finished, files, kept);
    }

    #[test]
    fn switch_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(
            installed,
            Operation::Switch,
            &installed_players_files(),
            &[],
        );
    }

    #[test]
    fn revert_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(switched, Operation::Revert, &switched_players_files(), &[]);
    }

    #[test]
    fn roll_back_killed_part_way_is_put_in_order() {
        let before = install_snapshot(installed);
        let finished = install_snapshot(|root| {
            installed(root);
            crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        });
        // The third carry (call 5) fails; the roll back then puts the second
        // and the first carried file back (6, 7), moves the new build back
        // out (8) and the game back in (9).
        for (crash_at, expected, want) in [
            (6, Recovery::Finished(Operation::Switch), &finished),
            (7, Recovery::Finished(Operation::Switch), &finished),
            (8, Recovery::Finished(Operation::Switch), &finished),
            (9, Recovery::RolledBack(Operation::Switch), &before),
        ] {
            let root = tempfile::tempdir().unwrap();
            installed(root.path());
            noted(root.path());
            crash_with(root.path(), Operation::Switch, crash_at, failing_on(&[5]));
            let context = format!("roll back killed before rename #{crash_at}");
            check_recovery(
                root.path(),
                &context,
                expected,
                want,
                &installed_players_files(),
                &[],
            );
        }
    }

    #[test]
    fn failed_roll_back_keeps_the_journal_for_recover() {
        let finished = install_snapshot(|root| {
            installed(root);
            crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let err = replace(root.path(), Operation::Switch, failing_on(&[4, 5])).unwrap_err();
        assert!(matches!(err, SwitchError::NotRestored { .. }), "{err}");
        assert!(journal_path(root.path()).is_file());
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        assert_eq!(snapshot(root.path()), finished);
    }

    #[test]
    fn recover_failing_part_way_keeps_the_journal_and_can_run_again() {
        let finished = install_snapshot(|root| {
            installed(root);
            crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 3);
        // Carries the first two files, then fails.
        let err = recover_with(root.path(), failing_on(&[3])).unwrap_err();
        assert!(matches!(err, SwitchError::NotRecovered { .. }), "{err}");
        assert!(journal_path(root.path()).is_file());
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        assert_eq!(snapshot(root.path()), finished);
    }

    #[test]
    fn recover_without_a_journal_touches_nothing() {
        let root = tempfile::tempdir().unwrap();
        switched(root.path());
        let before = snapshot(root.path());
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Nothing
        );
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn recover_twice_does_nothing_the_second_time() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        let after = snapshot(root.path());
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Nothing
        );
        assert_eq!(snapshot(root.path()), after);
    }

    #[test]
    fn unusable_journal_is_an_error_that_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        let path = journal_path(root.path());
        let original = fs::read(&path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let edited = |pointer: &str, new: serde_json::Value| {
            let mut value = value.clone();
            *value.pointer_mut(pointer).unwrap() = new;
            serde_json::to_vec(&value).unwrap()
        };
        let damaged = [
            original[..original.len() / 2].to_vec(),
            b"not json".to_vec(),
            edited("/operation", "sideways".into()),
            edited("/operation", "revert".into()),
            edited("/outgoing", "game".into()),
            edited("/moves/0/to", "../escaped.uxx".into()),
            edited("/moves/1/from", "/etc/passwd".into()),
            edited("/moves/1/to", value["moves"][0]["to"].clone()),
            edited("/retired", "yes".into()),
        ];
        for (i, bytes) in damaged.iter().enumerate() {
            fs::write(&path, bytes).unwrap();
            let before = snapshot(root.path());
            let err = crate::ut99::boundary::testing::guarded(root.path(), recover).unwrap_err();
            assert!(matches!(err, SwitchError::BadJournal { .. }), "#{i}: {err}");
            assert_eq!(snapshot(root.path()), before, "#{i}");
        }
        fs::write(&path, &original).unwrap();
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
    }

    /// Kill a switch after its first carry (`Cache/abc.uxx` is in the new
    /// build, the other files still in the old one), `damage` the trees, and
    /// check that [`recover`] refuses and changes nothing.
    fn assert_recovery_refused(damage: impl FnOnce(&Path)) {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        damage(root.path());
        let before = snapshot(root.path());
        let err = crate::ut99::boundary::testing::guarded(root.path(), recover).unwrap_err();
        assert!(matches!(err, SwitchError::Unresolved { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn planned_file_in_neither_place_stops_recovery() {
        assert_recovery_refused(|root| {
            fs::remove_file(old_dir(root).join("System/User.ini")).unwrap();
        });
    }

    #[test]
    fn planned_file_in_both_places_stops_recovery() {
        assert_recovery_refused(|root| {
            fs::copy(
                game_dir(root).join("Cache/abc.uxx"),
                old_dir(root).join("Cache/abc.uxx"),
            )
            .unwrap();
        });
    }

    /// Put the folder `folder` of `tree` (its files, if there) into
    /// `outside` and a link to it in its place.
    #[cfg(unix)]
    fn link_folder_away(tree: &Path, folder: &str, outside: &Path) {
        let dir = tree.join(folder);
        let away = outside.join(folder.replace('/', "_"));
        if dir.exists() {
            fs::rename(&dir, &away).unwrap();
        } else {
            fs::create_dir_all(&away).unwrap();
        }
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&away, &dir).unwrap();
    }

    /// The folder of a player's file the interrupted switch has not carried
    /// yet.
    #[cfg(unix)]
    fn pending_folder(root: &Path) -> &'static str {
        let file = PLAYER
            .iter()
            .find(|f| old_dir(root).join(f).exists())
            .unwrap();
        file.rsplit_once('/').unwrap().0
    }

    #[cfg(unix)]
    #[test]
    fn recovery_never_moves_a_file_through_a_linked_folder() {
        // The folder a file still to carry goes into is a link now (what is
        // behind it is in the snapshot, which follows links).
        let outside = tempfile::tempdir().unwrap();
        assert_recovery_refused(|root| {
            link_folder_away(&game_dir(root), pending_folder(root), outside.path());
        });
        // The folder it comes from is a link now.
        let outside = tempfile::tempdir().unwrap();
        assert_recovery_refused(|root| {
            link_folder_away(&old_dir(root), pending_folder(root), outside.path());
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_switch_never_keeps_a_file_through_a_linked_folder() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        installed(root.path());
        // The player's map has a file of the new tree where its folder
        // would go, so it is kept aside, in a kept folder that is a link.
        put(&staging_dir(root.path()), "Maps", "a file");
        std::os::unix::fs::symlink(outside.path(), kept_dir(root.path())).unwrap();
        let before = snapshot(root.path());
        let err = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root.path()), before);
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn nothing_moves_or_is_deleted_while_a_journal_is_pending() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        // A build staged since. Without the journal a switch would go ahead
        // and delete `game.old`, which still holds most of the player's files.
        build(&staging_dir(root.path()), "v469g", NEW_OWNED, &[]);
        let before = snapshot(root.path());
        let err = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap_err();
        assert!(matches!(err, SwitchError::Interrupted { .. }), "{err}");
        let err = crate::ut99::boundary::testing::guarded(root.path(), revert).unwrap_err();
        assert!(matches!(err, SwitchError::Interrupted { .. }), "{err}");
        let err = crate::ut99::boundary::testing::guarded(root.path(), discard_old).unwrap_err();
        assert!(matches!(err, SwitchError::Interrupted { .. }), "{err}");
        let err = crate::ut99::boundary::testing::guarded(root.path(), discard_staged).unwrap_err();
        assert!(matches!(err, SwitchError::Interrupted { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);

        // Recovery leaves the staged build alone, and it can go in next.
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        let files = installed_players_files();
        assert_in_game_once(root.path(), &files, "recovered");
        let staged = BuildRecord::load(&staging_dir(root.path())).unwrap();
        assert_eq!(staged.tag, "v469g");
        crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        let game = BuildRecord::load(&game_dir(root.path())).unwrap();
        assert_eq!(game.tag, "v469g");
        assert_in_game_once(root.path(), &files, "switched again");
    }

    // Two names that differ only in case need a case-sensitive file system.
    #[cfg(target_os = "linux")]
    #[test]
    fn files_bound_for_the_same_path_are_not_carried_over_each_other() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Maps/X.unr", "maps/X.unr"],
        );
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (1, 1));
        assert_eq!(
            read(&game_dir(root.path()).join("Maps/X.unr")),
            "v469e:Maps/X.unr"
        );
        assert_eq!(
            read(&kept_dir(root.path()).join("v469e-1/maps/X.unr")),
            "v469e:maps/X.unr"
        );
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    /// The player's [`COLLIDING`] files of [`installed_with_collisions`],
    /// with their contents.
    fn colliding_players_files() -> Vec<(String, String)> {
        COLLIDING
            .iter()
            .map(|relative| (relative.to_string(), format!("v469e:{relative}")))
            .collect()
    }

    #[test]
    fn colliding_players_files_are_kept_and_outlive_the_old_tree() {
        let root = tempfile::tempdir().unwrap();
        installed_with_collisions(root.path());
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        let kept = kept_dir(root.path()).join("v469e-1");
        assert_eq!(
            (summary.carried, summary.left_behind),
            (PLAYER.len(), COLLIDING.len())
        );
        let listed: Vec<KeptFile> = COLLIDING
            .iter()
            .map(|relative| KeptFile {
                original: PathBuf::from(relative),
                kept_at: kept.join(relative),
            })
            .collect();
        assert_eq!(summary.kept, listed);
        let game = game_dir(root.path());
        assert_eq!(
            read(&game.join("Textures/Custom.utx")),
            "v469f:Textures/Custom.utx"
        );
        assert_eq!(
            read(&game.join("Textures/New.utx")),
            "v469f:Textures/New.utx"
        );
        // The player's file went to `kept`, not beside the build's.
        assert_eq!(names(&game.join("Textures")), ["Custom.utx", "New.utx"]);
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
        let files = colliding_players_files();
        assert_kept_once(root.path(), &files, true, "switched");

        crate::ut99::boundary::testing::guarded(root.path(), discard_old).unwrap();
        assert_kept_once(root.path(), &files, true, "old build discarded");

        build(&staging_dir(root.path()), "v469g", NEW_OWNED, &[]);
        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        assert!(summary.kept.is_empty());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
        crate::ut99::boundary::testing::guarded(root.path(), discard_old).unwrap();
        assert_kept_once(root.path(), &files, true, "switched to a third build");
        for relative in COLLIDING {
            assert_eq!(read(&kept.join(relative)), format!("v469e:{relative}"));
        }
    }

    #[test]
    fn a_later_collision_of_the_same_path_does_not_overwrite_the_first_kept_copy() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Textures/Custom.utx"],
        );
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        crate::ut99::boundary::testing::guarded(root.path(), revert).unwrap();
        let game = game_dir(root.path());
        put(&game, "Textures/Custom.utx", "second copy");

        let summary = crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        let kept = kept_dir(root.path());
        assert_eq!(
            summary.kept,
            [KeptFile {
                original: PathBuf::from("Textures/Custom.utx"),
                kept_at: kept.join("v469e-2/Textures/Custom.utx"),
            }]
        );
        assert_eq!(
            read(&kept.join("v469e-1/Textures/Custom.utx")),
            "v469e:Textures/Custom.utx"
        );
        assert_eq!(
            read(&kept.join("v469e-2/Textures/Custom.utx")),
            "second copy"
        );
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn revert_keeps_a_players_file_the_old_build_has_a_file_for() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        let game = game_dir(root.path());
        put(&game, "systemlocalized/OLD.INT", "made on v469f");

        let summary = crate::ut99::boundary::testing::guarded(root.path(), revert).unwrap();
        let kept_at = kept_dir(root.path()).join("v469f-1/systemlocalized/OLD.INT");
        assert_eq!(
            summary.kept,
            [KeptFile {
                original: PathBuf::from("systemlocalized/OLD.INT"),
                kept_at: kept_at.clone(),
            }]
        );
        assert_eq!(summary.carried, PLAYER.len());
        assert_eq!(
            read(&game.join("SystemLocalized/Old.int")),
            "v469e:SystemLocalized/Old.int"
        );
        let top = names(&game);
        assert!(top.iter().any(|name| name == "SystemLocalized"), "{top:?}");
        assert!(!top.iter().any(|name| name == "systemlocalized"), "{top:?}");
        assert_eq!(read(&kept_at), "made on v469f");
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Revert);

        // Switching to the new build again and discarding the old one leaves
        // it alone.
        crate::ut99::boundary::testing::guarded(root.path(), switch).unwrap();
        crate::ut99::boundary::testing::guarded(root.path(), discard_old).unwrap();
        assert_eq!(read(&kept_at), "made on v469f");
    }

    #[test]
    fn switch_with_kept_files_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(
            installed_with_collisions,
            Operation::Switch,
            &installed_players_files(),
            &colliding_players_files(),
        );
    }

    /// [`switched`], with a file of the player's that the old build has a
    /// file for.
    fn switched_with_collision(root: &Path) {
        switched(root);
        put(&game_dir(root), "SystemLocalized/Old.int", "made on v469f");
    }

    #[test]
    fn revert_with_kept_files_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(
            switched_with_collision,
            Operation::Revert,
            &switched_players_files(),
            &[(
                "SystemLocalized/Old.int".to_string(),
                "made on v469f".to_string(),
            )],
        );
    }

    #[test]
    fn failure_keeping_a_file_puts_everything_back() {
        let root = tempfile::tempdir().unwrap();
        installed_with_collisions(root.path());
        let before = snapshot(root.path());
        // Calls 1 and 2 move the trees, 3..=7 carry, 8 and 9 keep: fail the
        // second kept file.
        let err = replace(root.path(), Operation::Switch, failing_on(&[9])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn kept_file_bound_outside_the_kept_folder_is_a_bad_journal() {
        let root = tempfile::tempdir().unwrap();
        installed_with_collisions(root.path());
        // Killed before the first kept file moves.
        crash(root.path(), Operation::Switch, 8);
        let path = journal_path(root.path());
        let original = fs::read(&path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let first_kept = PLAYER.len();
        assert_eq!(value["moves"][first_kept]["kept"], true);
        let edited = |pointer: &str, new: Option<serde_json::Value>| {
            let mut value = value.clone();
            match new {
                Some(new) => *value.pointer_mut(pointer).unwrap() = new,
                None => {
                    let (parent, key) = pointer.rsplit_once('/').unwrap();
                    value
                        .pointer_mut(parent)
                        .unwrap()
                        .as_object_mut()
                        .unwrap()
                        .remove(key);
                }
            }
            serde_json::to_vec(&value).unwrap()
        };
        let to = format!("/moves/{first_kept}/to");
        let kept_flag = format!("/moves/{first_kept}/kept");
        let damaged = [
            edited(&to, Some("../game/System/Core.dll".into())),
            edited(&to, Some("v469e-1/../../switch-journal.json".into())),
            edited(&to, Some("/tmp/Custom.utx".into())),
            edited(&to, Some("Custom.utx".into())),
            edited(&to, Some("".into())),
            edited(&kept_flag, Some("yes".into())),
            edited(&kept_flag, None),
            edited(
                &format!("/moves/{}/to", first_kept + 1),
                Some(value["moves"][first_kept]["to"].clone()),
            ),
        ];
        for (i, bytes) in damaged.iter().enumerate() {
            fs::write(&path, bytes).unwrap();
            let before = snapshot(root.path());
            let err = crate::ut99::boundary::testing::guarded(root.path(), recover).unwrap_err();
            assert!(matches!(err, SwitchError::BadJournal { .. }), "#{i}: {err}");
            assert_eq!(snapshot(root.path()), before, "#{i}");
        }
        fs::write(&path, &original).unwrap();
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        assert_kept_once(root.path(), &colliding_players_files(), true, "recovered");
    }

    // ---- clean trees (reinstall) ----

    /// A player's file that sits in `System` among the build's own files.
    const PLAYER_MOD: &str = "System/MyMod.u";
    /// A file only the reinstalled tree has.
    const FRESH_ONLY: &str = "System/Fresh.ini";

    fn mark_clean(tree: &Path) {
        let mut record = BuildRecord::load(tree).unwrap();
        record.clean_install = true;
        record.save(tree).unwrap();
    }

    /// The installed old build with the player's files (settings, cache,
    /// maps, screenshots and a mod in `System`), and a clean tree staged by a
    /// reinstall, with its own fresh `User.ini` and a file only it has.
    fn reinstall_staged(root: &Path) {
        build(&game_dir(root), "v469e", OLD_OWNED, PLAYER);
        put(&game_dir(root), PLAYER_MOD, "the player's mod");
        build(
            &staging_dir(root),
            "v469f",
            NEW_OWNED,
            &["System/User.ini", FRESH_ONLY],
        );
        mark_clean(&staging_dir(root));
    }

    /// After the reinstall, played on: a map downloaded and `User.ini`
    /// changed in the clean tree. Where going back starts.
    fn reinstalled(root: &Path) {
        reinstall_staged(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        put(
            &game_dir(root),
            "Maps/NewOnly.unr",
            "downloaded after the reinstall",
        );
        put(
            &game_dir(root),
            "System/User.ini",
            "changed after the reinstall",
        );
    }

    /// The screenshot among [`PLAYER`]'s files, with its content.
    fn players_screenshot() -> (String, String) {
        let relative = "System/Screenshots/shot.bmp";
        (relative.to_string(), format!("v469e:{relative}"))
    }

    #[test]
    fn reinstall_carries_only_demos_and_screenshots_and_going_back_restores_the_old_tree() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        let old_tree = snapshot(&game_dir(root));
        let clean_tree = snapshot(&staging_dir(root));
        let (shot, shot_content) = players_screenshot();

        let summary = crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_eq!(
            (
                summary.carried,
                summary.left_behind,
                summary.anti_cheat_dropped
            ),
            (1, 0, 0)
        );
        // Of the old tree only the screenshot is in the new one; the old one
        // keeps everything else.
        let mut with_shot = clean_tree;
        with_shot.insert(key("System/Screenshots"), None);
        with_shot.insert(key(&shot), Some(shot_content.as_bytes().to_vec()));
        assert_eq!(snapshot(&game_dir(root)), with_shot);
        let mut without_shot = old_tree.clone();
        without_shot.remove(&key(&shot));
        assert_eq!(snapshot(&old_dir(root)), without_shot);
        for marker in [PLAYER_MOD, "Cache/abc.uxx", "Maps/MyMap.unr"] {
            assert!(!game_dir(root).join(marker).exists(), "{marker}");
        }
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "v469f:System/User.ini"
        );
        assert!(!kept_dir(root).exists());

        put(
            &game_dir(root),
            "Maps/NewOnly.unr",
            "downloaded after the reinstall",
        );
        put(
            &game_dir(root),
            "System/User.ini",
            "changed after the reinstall",
        );
        let played = snapshot(&game_dir(root));
        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        // The screenshot is carried; the clean tree's other files of the
        // player's (its settings, the map, the file only it had) are kept.
        assert_eq!((summary.carried, summary.left_behind), (1, 3));
        // The old tree is back exactly as it was, its screenshot too: its own
        // User.ini, no other file of the clean tree's.
        assert_eq!(snapshot(&game_dir(root)), old_tree);
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "v469e:System/User.ini"
        );
        assert!(!game_dir(root).join("Maps/NewOnly.unr").exists());
        assert!(!game_dir(root).join(FRESH_ONLY).exists());
        // Everything of the player's in the clean tree is in one folder of
        // `kept` named after it, as it was; the tree at game.new holds only
        // its build, so deleting it later loses nothing of theirs.
        let folder = kept_dir(root).join("v469f-clean-reinstall-1");
        assert_eq!(summary.set_aside.as_deref(), Some(folder.as_path()));
        let mut kept_files = played;
        kept_files.remove(&key(&shot));
        for (path, bytes) in &kept_files {
            let Some(bytes) = bytes else { continue };
            let in_build = staging_dir(root).join(path);
            let in_kept = folder.join(path);
            match (in_build.is_file(), in_kept.is_file()) {
                (true, false) => assert_eq!(&fs::read(&in_build).unwrap(), bytes, "{path}"),
                (false, true) => assert_eq!(&fs::read(&in_kept).unwrap(), bytes, "{path}"),
                other => panic!("{path}: {other:?}"),
            }
        }
        assert_eq!(
            read(&folder.join("System/User.ini")),
            "changed after the reinstall"
        );
        assert!(folder.join("Maps/NewOnly.unr").is_file());
        assert!(folder.join(FRESH_ONLY).is_file());
        assert_moved_aside_holds_only_its_build(root, Operation::Revert);
    }

    /// Record `files` of the clean tree at `tree` as placed by the settings
    /// preset, by their bytes now.
    fn mark_placed(tree: &Path, files: &[&str]) {
        let mut record = BuildRecord::load(tree).unwrap();
        let mut buffer = vec![0u8; 4096];
        for file in files {
            let hash =
                crate::ut99::tree::hash_file(&tree.join(file), &mut buffer, &mut |_| {}).unwrap();
            record.placed.insert((*file).to_string(), hash);
        }
        record.save(tree).unwrap();
    }

    /// A clean reinstall whose preset files are recorded as placed, gone
    /// back from untouched: nothing of it is set aside, so there is no kept
    /// folder and nothing to say; its files stay with its build at game.new.
    #[test]
    fn going_back_from_an_untouched_reinstall_sets_nothing_aside() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        mark_placed(&staging_dir(root), &["System/User.ini", FRESH_ONLY]);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert_eq!(summary.set_aside, None);
        assert!(summary.kept.is_empty());
        assert!(!kept_dir(root).exists());
        assert_eq!(
            read(&staging_dir(root).join("System/User.ini")),
            "v469f:System/User.ini"
        );
        assert!(staging_dir(root).join(FRESH_ONLY).is_file());
    }

    /// Among untouched preset files, one changed and one map added: only
    /// those two are set aside; the untouched one stays with its build.
    #[test]
    fn going_back_from_a_reinstall_sets_aside_only_what_the_player_changed_or_added() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        mark_placed(&staging_dir(root), &["System/User.ini", FRESH_ONLY]);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        put(
            &game_dir(root),
            "System/User.ini",
            "changed after the reinstall",
        );
        put(
            &game_dir(root),
            "Maps/NewOnly.unr",
            "downloaded after the reinstall",
        );
        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        let folder = kept_dir(root).join("v469f-clean-reinstall-1");
        assert_eq!(summary.set_aside.as_deref(), Some(folder.as_path()));
        let mut kept: Vec<_> = summary.kept.iter().map(|k| k.original.clone()).collect();
        kept.sort();
        assert_eq!(
            kept,
            [
                PathBuf::from("Maps/NewOnly.unr"),
                PathBuf::from("System/User.ini")
            ]
        );
        assert_eq!(
            read(&folder.join("System/User.ini")),
            "changed after the reinstall"
        );
        assert!(!folder.join(FRESH_ONLY).exists());
        assert_eq!(
            read(&staging_dir(root).join(FRESH_ONLY)),
            format!("v469f:{FRESH_ONLY}")
        );
    }

    /// PG's content and the runtime files, as the launcher puts them into
    /// the game: a map, a package, a runtime DLL.
    const PLACED: [(&str, &str); 3] = [
        ("Maps/CTF-PG.unr", "PG's map"),
        ("System/PGPack.u", "PG's package"),
        ("System/vcruntime140.dll", "the runtime"),
    ];

    /// A clean reinstall with its preset files noted, then PG's content and
    /// the runtime files placed into it and noted as they went in.
    fn reinstalled_with_placed(root: &Path) {
        reinstall_staged(root);
        mark_placed(&staging_dir(root), &["System/User.ini", FRESH_ONLY]);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        for (path, bytes) in PLACED {
            put(&game_dir(root), path, bytes);
        }
        crate::ut99::boundary::testing::guarded(root, |inside| {
            BuildRecord::note_placed_now(inside, &PLACED.map(|(path, _)| path.to_string()));
        });
    }

    /// [`reinstalled_with_placed`], then played on: one of PG's maps edited
    /// and `User.ini` changed.
    fn reinstalled_with_placed_and_edited(root: &Path) {
        reinstalled_with_placed(root);
        put(
            &game_dir(root),
            PLACED[0].0,
            "the map as the player edited it",
        );
        put(
            &game_dir(root),
            "System/User.ini",
            "changed after the reinstall",
        );
    }

    /// Nothing the launcher placed into the clean tree is set aside while it
    /// is as placed: no kept folder, and it all stays with that tree.
    #[test]
    fn going_back_leaves_untouched_content_and_runtime_files_with_their_tree() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstalled_with_placed(root);
        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert_eq!(summary.set_aside, None);
        assert!(summary.kept.is_empty());
        assert!(!kept_dir(root).exists());
        for (path, bytes) in PLACED {
            assert_eq!(read(&staging_dir(root).join(path)), bytes, "{path}");
        }
    }

    /// A PG map the player edited and a changed ini are theirs: exactly
    /// those two are set aside, the rest the launcher placed stays.
    #[test]
    fn going_back_sets_aside_an_edited_pg_map_and_a_changed_ini_only() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstalled_with_placed_and_edited(root);
        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        let folder = kept_dir(root).join("v469f-clean-reinstall-1");
        let mut kept: Vec<_> = summary.kept.iter().map(|k| k.original.clone()).collect();
        kept.sort();
        assert_eq!(
            kept,
            [PathBuf::from(PLACED[0].0), PathBuf::from("System/User.ini")]
        );
        assert_eq!(
            read(&folder.join(PLACED[0].0)),
            "the map as the player edited it"
        );
        for (path, bytes) in &PLACED[1..] {
            assert_eq!(read(&staging_dir(root).join(path)), *bytes, "{path}");
        }
    }

    #[test]
    fn going_back_with_placed_files_killed_at_any_step_is_put_in_order() {
        kill_clean_at_every_step(reinstalled_with_placed_and_edited, Operation::Revert);
    }

    /// After going back from a played clean reinstall, deleting its tree
    /// (what a rebuild does first), a rebuild that stops part-way and is
    /// cleared, and a switch to another build all leave the player's files
    /// from it as going back put them, byte for byte: its demos and
    /// screenshots in the game, the rest in its folder in `kept`.
    #[test]
    fn files_from_a_reinstall_gone_back_from_outlive_the_rebuilds_after() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstalled(root);
        put(&game_dir(root), "System/TheirMod.u", "their mod");
        let recorded = demo_and_screenshot("v469f", 7);
        put_files(&game_dir(root), &recorded);
        let theirs = [
            ("System/User.ini", "changed after the reinstall"),
            ("Maps/NewOnly.unr", "downloaded after the reinstall"),
            ("System/TheirMod.u", "their mod"),
        ];
        let folder = kept_dir(root).join("v469f-clean-reinstall-1");
        let check = |context: &str| {
            for (path, content) in theirs {
                assert_eq!(read(&folder.join(path)), content, "{context}: {path}");
            }
            assert_in_game_once(root, &recorded, context);
        };
        crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        check("gone back");
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        check("its tree deleted");
        begin_staging(root).unwrap();
        put(&staging_dir(root), "System/Core.dll", "half built");
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        check("a rebuild that stopped cleared");
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        check("switched to another build");
    }

    #[test]
    fn deleting_the_previous_build_after_a_reinstall_leaves_the_game_alone() {
        let root = tempfile::tempdir().unwrap();
        reinstalled(root.path());
        let game = snapshot(&game_dir(root.path()));
        crate::ut99::boundary::testing::guarded(root.path(), discard_old).unwrap();
        assert!(!old_dir(root.path()).exists());
        assert_eq!(snapshot(&game_dir(root.path())), game);
    }

    #[test]
    fn an_update_after_a_reinstall_carries_as_before() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstalled(root);
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
        let summary = crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        // The files made on the clean tree, and the screenshot the reinstall
        // carried into it, are the player's now: carried.
        assert_eq!(summary.carried, 4);
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "changed after the reinstall"
        );
        assert!(game_dir(root).join("Maps/NewOnly.unr").is_file());
        assert!(game_dir(root).join(FRESH_ONLY).is_file());
        assert_in_game_once(root, &[players_screenshot()], "updated");
        // The clean tree is the previous build now; the tree from before the
        // reinstall is gone, as after any second update.
        assert_moved_aside_holds_only_its_build(root, Operation::Switch);
        assert!(BuildRecord::load(&old_dir(root)).unwrap().clean_install);
        assert!(!retired_dir(root).exists());
        assert!(!snapshot(root)
            .values()
            .any(|b| b.as_deref() == Some(b"the player's mod")));

        // Going back from the ordinary tree into the clean one carries.
        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert_eq!(summary.carried, 4);
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "changed after the reinstall"
        );
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469f");
    }

    /// Kill a clean `operation`, started from `setup`, before each of its
    /// renames (the two of the trees, then one per demo or screenshot it
    /// carries) and before its journal is removed: [`recover`] gives back the
    /// whole layout from before or the whole one after, nothing deleted.
    fn kill_clean_at_every_step(setup: fn(&Path), operation: Operation) {
        let before = install_snapshot(setup);
        let finished = install_snapshot(|root| {
            setup(root);
            replace(root, operation, move_entry).unwrap();
        });
        let moves = {
            let root = tempfile::tempdir().unwrap();
            setup(root.path());
            crash(root.path(), operation, 1);
            let journal = Journal::load(&journal_path(root.path())).unwrap().unwrap();
            assert!(!journal.moves.is_empty());
            for planned in &journal.moves {
                assert!(
                    is_recording(&planned.from) || planned.kept,
                    "{}",
                    planned.from
                );
            }
            journal.moves.len()
        };
        for crash_at in 1..=moves + 2 {
            let root = tempfile::tempdir().unwrap();
            setup(root.path());
            crash(root.path(), operation, crash_at);
            let context = format!("clean {operation:?} killed before rename #{crash_at}");
            let (expected, want) = if crash_at <= 2 {
                (Recovery::RolledBack(operation), &before)
            } else {
                (Recovery::Finished(operation), &finished)
            };
            assert_eq!(
                crate::ut99::boundary::testing::guarded(root.path(), recover)
                    .unwrap()
                    .recovery,
                expected,
                "{context}"
            );
            assert!(!journal_path(root.path()).exists(), "{context}");
            assert_eq!(&snapshot(root.path()), want, "{context}");
        }
        let root = tempfile::tempdir().unwrap();
        setup(root.path());
        crash_before_removing_the_journal(root.path(), operation);
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root.path(), recover)
                .unwrap()
                .recovery,
            Recovery::Finished(operation)
        );
        assert_eq!(snapshot(root.path()), finished);
    }

    #[test]
    fn reinstall_killed_at_any_step_is_put_in_order() {
        kill_clean_at_every_step(reinstall_staged, Operation::Switch);
    }

    #[test]
    fn going_back_from_a_reinstall_killed_at_any_step_is_put_in_order() {
        kill_clean_at_every_step(reinstalled, Operation::Revert);
    }

    /// Going back from a reinstall, killed after the trees moved: the
    /// recovery says where the journal's files went, the clean tree's into
    /// their kept folder and its screenshot into the game. With no file of
    /// the player's in the clean tree, none went anywhere.
    #[test]
    fn a_finished_going_back_says_where_the_files_went() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstalled(root);
        crash(root, Operation::Revert, 3);
        let recovered = recover_checked(root, move_entry, &unchecked).unwrap();
        assert_eq!(
            recovered,
            Recovered {
                recovery: Recovery::Finished(Operation::Revert),
                carried: 1,
                kept_in: Some(kept_dir(root).join("v469f-clean-reinstall-1")),
            }
        );
        assert!(kept_dir(root)
            .join("v469f-clean-reinstall-1/Maps/NewOnly.unr")
            .is_file());

        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        build(&game_dir(root), "v469e", OLD_OWNED, &[]);
        build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
        mark_clean(&staging_dir(root));
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        crash_before_removing_the_journal(root, Operation::Revert);
        assert_eq!(
            recover_checked(root, move_entry, &unchecked).unwrap(),
            Recovered {
                recovery: Recovery::Finished(Operation::Revert),
                ..Recovered::NOTHING
            }
        );
        assert!(!kept_dir(root).exists());
        // Undone, nothing went anywhere either.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstalled(root);
        crash(root, Operation::Revert, 1);
        assert_eq!(
            recover_checked(root, move_entry, &unchecked).unwrap(),
            Recovered {
                recovery: Recovery::RolledBack(Operation::Revert),
                ..Recovered::NOTHING
            }
        );
    }

    #[test]
    fn clean_flag_survives_in_the_record_and_old_records_lack_it() {
        let dir = tempfile::tempdir().unwrap();
        build(dir.path(), "v469f", NEW_OWNED, &[]);
        let plain = fs::read_to_string(dir.path().join(RECORD_FILE)).unwrap();
        assert!(!plain.contains("clean_install"));
        assert!(!BuildRecord::load(dir.path()).unwrap().clean_install);
        mark_clean(dir.path());
        assert!(BuildRecord::load(dir.path()).unwrap().clean_install);
    }

    // ---- demos and screenshots are never deleted ----

    #[test]
    fn recordings_are_told_by_their_folders_and_by_the_demo_ending() {
        for name in [
            "Demos/match.dem",
            "demos/Cup/final.dem",
            "Demos/notes.txt",
            "System/Screenshots/Shot00001.png",
            "SYSTEM/screenshots/old.bmp",
            "System/foo.dem",
            "Maps/sub/x.DEM",
            "DemosOld/match.dem",
            "Maps/Demos/match.dem",
            "top.Dem",
        ] {
            assert!(is_recording(name), "{name}");
        }
        for name in [
            "Demos",
            "Demos/",
            "System/Shot00001.png",
            "System/ScreenshotsOld/Shot00001.png",
            "System/Screenshots",
            "System/foo.demo",
            "System/foo.dem.bak",
            "System/foodem",
            "dem",
            "System/é.de",
        ] {
            assert!(!is_recording(name), "{name}");
        }
    }

    #[test]
    fn an_update_keeps_every_demo_and_screenshot() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        let on_old = demo_and_screenshot("v469e", 1);
        put_files(&game_dir(root), &on_old);
        // The previous build of an earlier update still holds some, as a
        // reinstall by an earlier launcher left them.
        build(&old_dir(root), "v469d", OLD_OWNED, &[]);
        let on_previous = demo_and_screenshot("v469d", 2);
        put_files(&old_dir(root), &on_previous);
        // The staged build has some of its own, as a tree kept by going back
        // has.
        let on_new = demo_and_screenshot("v469f", 3);
        put_files(&staging_dir(root), &on_new);

        let summary = crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert!(summary.kept.is_empty());
        let all = [on_old, on_previous, on_new, vec![players_screenshot()]].concat();
        assert_in_game_once(root, &all, "updated");
        assert_eq!(BuildRecord::load(&old_dir(root)).unwrap().tag, "v469e");
        assert!(!retired_dir(root).exists());
        assert_moved_aside_holds_only_its_build(root, Operation::Switch);
    }

    #[test]
    fn a_reinstall_brings_every_demo_and_screenshot_into_the_clean_tree() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        let on_old = demo_and_screenshot("v469e", 1);
        put_files(&game_dir(root), &on_old);
        let on_clean = demo_and_screenshot("v469f", 2);
        put_files(&staging_dir(root), &on_clean);

        let summary = crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_eq!(
            (summary.carried, summary.left_behind),
            (on_old.len() + 1, 0)
        );
        let all = [on_old, on_clean, vec![players_screenshot()]].concat();
        assert_in_game_once(root, &all, "reinstalled");
        // Every other file of the player's stays with the old tree.
        for relative in [
            "System/User.ini",
            "Cache/abc.uxx",
            "Maps/MyMap.unr",
            PLAYER_MOD,
        ] {
            assert!(old_dir(root).join(relative).is_file(), "{relative}");
        }
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "v469f:System/User.ini"
        );
    }

    #[test]
    fn going_back_keeps_every_demo_and_screenshot() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        let on_old = demo_and_screenshot("v469e", 1);
        put_files(&game_dir(root), &on_old);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let on_new = demo_and_screenshot("v469f", 2);
        put_files(&game_dir(root), &on_new);
        // A build staged since, with some of its own, is replaced by going
        // back.
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
        let on_staged = demo_and_screenshot("v469g", 3);
        put_files(&staging_dir(root), &on_staged);

        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert!(summary.kept.is_empty());
        let all = [on_old, on_new, on_staged, vec![players_screenshot()]].concat();
        assert_in_game_once(root, &all, "went back");
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert_eq!(BuildRecord::load(&staging_dir(root)).unwrap().tag, "v469f");
        assert!(!retired_dir(root).exists());
        assert_moved_aside_holds_only_its_build(root, Operation::Revert);
    }

    #[test]
    fn going_back_from_a_reinstall_keeps_every_demo_and_screenshot() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        let on_old = demo_and_screenshot("v469e", 1);
        put_files(&game_dir(root), &on_old);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let on_clean = demo_and_screenshot("v469f", 2);
        put_files(&game_dir(root), &on_clean);
        // The old tree has a screenshot by the same name as one taken on the
        // clean tree, as a reinstall by an earlier launcher left it: the game
        // numbers screenshots from 0 again in a fresh tree.
        let same_name = "System/Screenshots/Shot00000.png";
        let older = (
            same_name.to_string(),
            "screenshot left in the old tree".to_string(),
        );
        let newer = (
            same_name.to_string(),
            "screenshot taken after the reinstall".to_string(),
        );
        put(&old_dir(root), &older.0, &older.1);
        put(&game_dir(root), &newer.0, &newer.1);

        let summary = crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        let folder = kept_dir(root).join("v469f-clean-reinstall-1");
        assert_eq!(
            summary.kept,
            ["System/Fresh.ini", same_name, "System/User.ini"].map(|file| KeptFile {
                original: PathBuf::from(file),
                kept_at: folder.join(file),
            })
        );
        let in_game = [on_old, on_clean, vec![players_screenshot(), older]].concat();
        assert_in_game_once(root, &in_game, "went back");
        assert_kept_once(root, &[newer], true, "went back");
        // The clean tree's other files of the player's are kept beside it;
        // the tree gone back to keeps its own.
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "v469e:System/User.ini"
        );
        assert_eq!(
            read(&folder.join("System/User.ini")),
            "v469f:System/User.ini"
        );
        assert_moved_aside_holds_only_its_build(root, Operation::Revert);
    }

    /// Taking the demos and screenshots out of a previous build before it
    /// is deleted reads none of its other files: a recorded settings file
    /// that can't be read does not stop it.
    #[cfg(unix)]
    #[test]
    fn deleting_the_previous_build_reads_only_its_demos_and_screenshots() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        build_hashed(&old_dir(root), "v469d", OLD_OWNED, &[]);
        put(&old_dir(root), "Demos/old.dem", "demo on v469d");
        let unreadable = old_dir(root).join(UNREALED);
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        discard_old_with(root, move_entry).unwrap();
        assert!(!old_dir(root).exists());
        assert_eq!(read(&game_dir(root).join("Demos/old.dem")), "demo on v469d");
    }

    #[test]
    fn deleting_the_previous_build_moves_its_demos_and_screenshots_into_the_game_first() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        let on_old = demo_and_screenshot("v469e", 1);
        put_files(&game_dir(root), &on_old);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let on_new = demo_and_screenshot("v469f", 2);
        put_files(&game_dir(root), &on_new);
        // Left in the previous build, as a reinstall by an earlier launcher
        // left them, one by a name the game has too.
        let left = demo_and_screenshot("left", 3);
        put_files(&old_dir(root), &left);
        let same_name = (
            on_new[0].0.clone(),
            "a demo by the same name left in the previous build".to_string(),
        );
        put(&old_dir(root), &same_name.0, &same_name.1);

        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert!(!retired_dir(root).exists());
        let in_game = [on_old, on_new, left, vec![players_screenshot()]].concat();
        assert_in_game_once(root, &in_game, "deleted the previous build");
        assert_kept_once(root, &[same_name], true, "deleted the previous build");
    }

    #[test]
    fn the_previous_build_stays_when_a_demo_cannot_be_moved_out_of_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let left = demo_and_screenshot("left", 3);
        put_files(&old_dir(root), &left);

        // The demo moves, the screenshot does not.
        let err = discard_old_with(root, failing_on(&[2])).unwrap_err();
        assert!(matches!(err, SwitchError::Salvage { .. }), "{err}");
        assert_eq!(BuildRecord::load(&old_dir(root)).unwrap().tag, "v469e");
        assert!(old_dir(root).join(&left[1].0).is_file());
        assert!(!retired_dir(root).exists());
        assert_each_once(root, &left, "failed");

        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert_in_game_once(root, &left, "deleted");
    }

    #[test]
    fn deleting_a_staged_build_moves_its_demos_and_screenshots_into_the_game_first() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        // As a tree kept at game.new by going back from a reinstall with an
        // earlier launcher holds them.
        let left = demo_and_screenshot("v469f", 2);
        put_files(&staging_dir(root), &left);

        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        assert!(!staging_dir(root).exists());
        assert!(!retired_dir(root).exists());
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert_in_game_once(root, &left, "deleted the staged build");
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
    }

    #[test]
    fn deleting_an_unfinished_build_with_no_game_keeps_its_demos_aside() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        // The build stopped part-way: no record yet, only the launcher's note.
        begin_staging(root).unwrap();
        put(&staging_dir(root), "System/Core.dll", "half unpacked");
        put(
            &staging_dir(root),
            "Demos/found.dem",
            "a demo found in an unfinished build",
        );

        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        assert!(!staging_dir(root).exists());
        assert_eq!(
            read(&kept_dir(root).join("build-1/Demos/found.dem")),
            "a demo found in an unfinished build"
        );
    }

    /// An update whose previous build still holds a demo and a screenshot,
    /// as a reinstall by an earlier launcher left them: one of each made on
    /// every build, and a newer build staged.
    fn update_with_demos_everywhere(root: &Path) {
        installed(root);
        put_files(&game_dir(root), &demo_and_screenshot("v469e", 1));
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        put_files(&game_dir(root), &demo_and_screenshot("v469f", 2));
        put_files(&old_dir(root), &demo_and_screenshot("left", 3));
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
    }

    /// Every demo and screenshot of [`update_with_demos_everywhere`], and
    /// the rest of the player's files, with their contents.
    fn demos_everywhere() -> Vec<(String, String)> {
        [
            demo_and_screenshot("v469e", 1),
            demo_and_screenshot("v469f", 2),
            demo_and_screenshot("left", 3),
            installed_players_files(),
        ]
        .concat()
    }

    #[test]
    fn an_update_killed_at_any_step_keeps_every_demo_and_screenshot() {
        let finished = install_snapshot(|root| {
            update_with_demos_everywhere(root);
            crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        });
        let files = demos_everywhere();
        // Renames 1 and 2 move the previous build's demo and screenshot into
        // the game, 3 moves the previous build out of the way, 4 the game
        // aside, 5 the new build in, and each later one carries a file.
        let last = 5 + files.len();
        for crash_at in 1..=last {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            update_with_demos_everywhere(root);
            crash(root, Operation::Switch, crash_at);
            let context = format!("update killed before rename #{crash_at}");
            let expected = match crash_at {
                1..=2 => Recovery::Nothing,
                3..=5 => Recovery::RolledBack(Operation::Switch),
                _ => Recovery::Finished(Operation::Switch),
            };
            assert_eq!(
                crate::ut99::boundary::testing::guarded(root, recover)
                    .unwrap()
                    .recovery,
                expected,
                "{context}"
            );
            assert!(!journal_path(root).exists(), "{context}");
            assert_each_once(root, &files, &context);
            if !matches!(expected, Recovery::Finished(_)) {
                // The previous build is whole until the switch is done.
                let previous = BuildRecord::load(&old_dir(root)).unwrap();
                assert_eq!(previous.tag, "v469e", "{context}");
                crate::ut99::boundary::testing::guarded(root, switch).unwrap();
            }
            assert_in_game_once(root, &files, &context);
            assert_eq!(snapshot(root), finished, "{context}");
        }

        // Killed after the last carry, before the journal is removed: the
        // previous build is still out of the way, and is deleted only now.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        update_with_demos_everywhere(root);
        crash(root, Operation::Switch, last);
        let journal = Journal::load(&journal_path(root)).unwrap().unwrap();
        let planned = journal.moves.last().unwrap();
        fs::rename(
            old_dir(root).join(&planned.from),
            game_dir(root).join(&planned.to),
        )
        .unwrap();
        assert!(retired_dir(root).is_dir());
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root, recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        assert!(!retired_dir(root).exists());
        assert_in_game_once(root, &files, "killed after the last carry");
        assert_eq!(snapshot(root), finished);
    }

    // ---- the previous build is kept until the switch is done ----

    /// [`reinstalled`] with a newer build staged: an update whose `game.old`
    /// holds the player's whole tree from before the reinstall.
    fn update_after_a_reinstall(root: &Path) {
        reinstalled(root);
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
    }

    #[test]
    fn failed_journal_write_deletes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        update_after_a_reinstall(root);
        let before = snapshot(root);
        let fail = |_: &Journal, _: &Path| Err(io::Error::other("injected failure"));
        let err = replace_with(
            root,
            Operation::Switch,
            MayReplace::Any,
            move_entry,
            fail,
            &unchecked,
        )
        .unwrap_err();
        assert!(matches!(err, SwitchError::NotStarted(_)), "{err}");
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn failure_before_the_switch_is_done_keeps_the_previous_build() {
        let before = install_snapshot(update_after_a_reinstall);
        // 1 moves the previous build out of the way, 2 the game aside, 3 the
        // new build in, 4 carries the first file.
        let cases: [(&'static [usize], bool); 4] =
            [(&[1], false), (&[2], false), (&[3], true), (&[4], true)];
        for (calls, rolled_back) in cases {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            update_after_a_reinstall(root);
            let err = replace(root, Operation::Switch, failing_on(calls)).unwrap_err();
            let as_expected = if rolled_back {
                matches!(err, SwitchError::RolledBack(_))
            } else {
                matches!(err, SwitchError::NotStarted(_))
            };
            assert!(as_expected, "{calls:?}: {err}");
            assert!(!journal_path(root).exists(), "{calls:?}");
            assert_eq!(snapshot(root), before, "{calls:?}");
        }
    }

    #[test]
    fn previous_build_that_could_not_be_put_back_is_put_back_by_recover() {
        let before = install_snapshot(update_after_a_reinstall);
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        update_after_a_reinstall(root);
        // Moving the game aside fails (2), and so does moving the previous
        // build back (3).
        let err = replace(root, Operation::Switch, failing_on(&[2, 3])).unwrap_err();
        assert!(matches!(err, SwitchError::NotRestored { .. }), "{err}");
        assert!(journal_path(root).is_file());
        assert!(retired_dir(root).is_dir());
        assert!(!old_dir(root).exists());
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root, recover)
                .unwrap()
                .recovery,
            Recovery::RolledBack(Operation::Switch)
        );
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_partly_deleted_build_is_never_gone_back_to_and_is_finished_later() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        // As a deletion stopped part-way leaves it: a record, some of the
        // build's files and a demo and a screenshot of the player's, and the
        // launcher's note that it moved the tree there.
        build(&retired_dir(root), "v469d", &["System/Core.dll"], &[]);
        let left = demo_and_screenshot("v469d", 4);
        put_files(&retired_dir(root), &left);
        mark_tree(&retired_dir(root), &retiring_mark(root)).unwrap();

        // Going back takes `game.old`, never the tree being deleted, and
        // finishes deleting that once its files are out.
        crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert!(!retired_dir(root).exists());
        assert_in_game_once(root, &left, "went back");

        // Deleting the previous build finishes one too.
        build(&retired_dir(root), "v469c", &["System/Core.dll"], &[]);
        mark_tree(&retired_dir(root), &retiring_mark(root)).unwrap();
        let more = demo_and_screenshot("v469c", 5);
        put_files(&retired_dir(root), &more);
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!retired_dir(root).exists());
        assert!(!retiring_mark(root).exists());
        assert_in_game_once(root, &[left, more].concat(), "deleted");
    }

    // ---- game.new and game.retired: only the launcher's are deleted ----

    /// A folder of someone else's under a name the launcher deletes.
    fn foreign(tree: &Path) -> Vec<(String, String)> {
        let files = vec![
            ("MyBackup.dat".to_string(), "backup".to_string()),
            ("Demos/mine.dem".to_string(), "a demo of mine".to_string()),
        ];
        put_files(tree, &files);
        files
    }

    #[test]
    fn a_foreign_game_new_is_left_byte_for_byte_and_named() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        foreign(&staging_dir(root));
        let before = snapshot(root);
        let err = crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap_err();
        assert!(
            matches!(&err, SwitchError::Refused { path, .. } if *path == staging_dir(root)),
            "{err}"
        );
        assert!(err.to_string().contains("didn't build it"), "{err}");
        // Going back would retire it: refused too.
        let err = crate::ut99::boundary::testing::guarded(root, revert).unwrap_err();
        assert!(matches!(err, SwitchError::Refused { .. }), "{err}");
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_foreign_game_retired_is_left_byte_for_byte_and_named() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        foreign(&retired_dir(root));
        let before = snapshot(root);
        for err in [
            crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap_err(),
            crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err(),
            crate::ut99::boundary::testing::guarded(root, revert).unwrap_err(),
        ] {
            assert!(
                matches!(&err, SwitchError::Refused { path, .. } if *path == retired_dir(root)),
                "{err}"
            );
            assert!(err.to_string().contains("didn't put it there"), "{err}");
        }
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_build_that_stopped_part_way_is_cleaned_by_the_launchers_note() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        begin_staging(root).unwrap();
        put(&staging_dir(root), "System/Core.dll", "half unpacked");
        let left = demo_and_screenshot("half", 6);
        put_files(&staging_dir(root), &left);
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        assert!(!staging_dir(root).exists());
        assert!(!staging_mark(root).exists());
        assert_in_game_once(root, &left, "deleted the unfinished build");
    }

    #[test]
    fn a_staged_build_with_its_record_needs_no_note() {
        // An install of an earlier launcher: a complete build at game.new,
        // with its record and no note.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        assert!(!staging_mark(root).exists());
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        assert!(!staging_dir(root).exists());
    }

    #[test]
    fn a_note_without_its_folder_vouches_for_nothing_later() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        // Killed after writing the notes, before either folder was made; a
        // folder of someone else's is put at both names before the next run.
        write_nonce(&staging_mark(root), &nonce()).unwrap();
        write_nonce(&retiring_mark(root), &nonce()).unwrap();
        foreign(&staging_dir(root));
        foreign(&retired_dir(root));
        let before = snapshot(root);
        assert!(crate::ut99::boundary::testing::guarded(root, discard_staged).is_err());
        assert!(crate::ut99::boundary::testing::guarded(root, discard_old).is_err());
        assert!(crate::ut99::boundary::testing::guarded(root, revert).is_err());
        assert_eq!(snapshot(root), before);
        // Even a sentinel with another nonce is no proof.
        fs::write(sentinel(&retired_dir(root)), "another").unwrap();
        fs::write(sentinel(&staging_dir(root)), "another").unwrap();
        let before = snapshot(root);
        assert!(crate::ut99::boundary::testing::guarded(root, discard_staged).is_err());
        assert_eq!(snapshot(root), before);
    }

    /// A deletion killed part-way: some files gone, or only the empty folder
    /// left. The next run finishes it, demos and screenshots first.
    #[test]
    fn a_deletion_killed_part_way_is_finished_by_the_next_run() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        build(&retired_dir(root), "v469d", &["System/Core.dll"], &[]);
        let left = demo_and_screenshot("v469d", 7);
        put_files(&retired_dir(root), &left);
        mark_tree(&retired_dir(root), &retiring_mark(root)).unwrap();
        fs::remove_file(retired_dir(root).join("System/Core.dll")).unwrap();
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        assert!(!retired_dir(root).exists());
        assert!(!retiring_mark(root).exists());
        assert_in_game_once(root, &left, "finished a deletion");

        // Killed after the sentinel went, before the folder did.
        fs::create_dir(retired_dir(root)).unwrap();
        write_nonce(&retiring_mark(root), &nonce()).unwrap();
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        assert!(!retired_dir(root).exists());
        assert!(!retiring_mark(root).exists());
    }

    #[test]
    fn an_update_leaves_no_note_behind() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        let old = BuildRecord::load(&old_dir(root)).unwrap();
        // A new build staged as an install does it, then switched in; the
        // build it replaces in game.old is retired on the way.
        begin_staging(root).unwrap();
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
        assert_ne!(old.tag, "v469g");
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert!(!staging_mark(root).exists());
        assert!(!retiring_mark(root).exists());
        assert!(!retired_dir(root).exists());
    }

    // ---- deleting only what the launcher made ----

    #[test]
    fn deleting_the_previous_build_refuses_a_tree_the_launcher_did_not_make() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        fs::remove_file(old_dir(root).join(RECORD_FILE)).unwrap();
        put(&old_dir(root), "Demos/mine.dem", "my demo");
        let before = snapshot(root);
        let err = crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err();
        assert!(matches!(err, SwitchError::Refused { .. }), "{err}");
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn deleting_the_previous_build_refuses_when_the_game_is_not_the_launchers() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        fs::remove_file(game_dir(root).join(RECORD_FILE)).unwrap();
        let before = snapshot(root);
        let err = crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err();
        assert!(matches!(err, SwitchError::Refused { .. }), "{err}");
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn deleting_refuses_an_install_folder_that_is_not_a_full_path() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().ancestors().last().unwrap().to_path_buf();
        for root in [PathBuf::new(), PathBuf::from("ut99"), top] {
            let err = crate::ut99::boundary::testing::guarded(&root, discard_old).unwrap_err();
            let at = root.display();
            assert!(matches!(err, SwitchError::Refused { .. }), "{at}: {err}");
            let err = crate::ut99::boundary::testing::guarded(&root, discard_staged).unwrap_err();
            assert!(matches!(err, SwitchError::Refused { .. }), "{at}: {err}");
        }
    }

    // Making a link on Windows needs rights a test can't count on.
    #[cfg(unix)]
    #[test]
    fn deleting_the_previous_build_refuses_a_link() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("tree");
        fs::rename(old_dir(root), &target).unwrap();
        std::os::unix::fs::symlink(&target, old_dir(root)).unwrap();
        let before = (snapshot(root), snapshot(&target));
        let err = crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err();
        assert!(matches!(err, SwitchError::Refused { .. }), "{err}");
        assert_eq!((snapshot(root), snapshot(&target)), before);
    }

    // ---- a file of the player's is never moved over another ----

    #[test]
    fn names_are_compared_without_regard_to_case_accented_letters_included() {
        assert_eq!(fold("Demos/Été.dem"), fold("demos/ÉTÉ.DEM"));
        assert_eq!(
            fold("System/Screenshots/Été.png"),
            fold("system/screenshots/été.png")
        );
        assert_eq!(fold("ſ"), fold("S"));
        assert_eq!(fold("Maps/CTF-Coret.unr"), "maps/ctf-coret.unr");
        assert_ne!(fold("Demos/Ete.dem"), fold("Demos/Été.dem"));
    }

    /// A demo and a screenshot named `Été` (`upper`) or `été`: on a drive
    /// that ignores case the two spellings are one file. Each content says
    /// where it was made.
    fn accented_pair(made_on: &str, upper: bool) -> Vec<(String, String)> {
        let name = if upper { "Été" } else { "été" };
        [
            format!("Demos/{name}.dem"),
            format!("System/Screenshots/{name}.png"),
        ]
        .into_iter()
        .map(|relative| {
            let content = format!("{relative} recorded on {made_on}");
            (relative, content)
        })
        .collect()
    }

    #[test]
    fn deleting_keeps_a_recording_named_like_one_in_the_game_but_for_accented_case() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched(root);
        let left = accented_pair("the previous build", true);
        let in_game = accented_pair("the game", false);
        put_files(&old_dir(root), &left);
        put_files(&game_dir(root), &in_game);

        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert_in_game_once(root, &in_game, "deleted the previous build");
        assert_kept_once(root, &left, true, "deleted the previous build");
    }

    #[test]
    fn a_switch_and_going_back_keep_recordings_named_alike_but_for_accented_case() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        build(&old_dir(root), "v469d", OLD_OWNED, &[]);
        let left = accented_pair("the previous build", true);
        put_files(&old_dir(root), &left);
        let in_game = accented_pair("the game", false);
        put_files(&game_dir(root), &in_game);

        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_in_game_once(root, &in_game, "switched");
        assert_kept_once(root, &left, true, "switched");

        // A build staged since holds recordings by those names too.
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
        let staged = accented_pair("a build staged since", true);
        put_files(&staging_dir(root), &staged);
        crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert_in_game_once(root, &in_game, "went back");
        assert_kept_once(root, &[left, staged].concat(), true, "went back");
    }

    /// An update whose previous build holds a demo and a screenshot named
    /// like the game's but for accented case.
    fn accented_update(root: &Path) {
        installed(root);
        build(&old_dir(root), "v469d", OLD_OWNED, &[]);
        put_files(&old_dir(root), &accented_pair("the previous build", true));
        put_files(&game_dir(root), &accented_pair("the game", false));
    }

    #[test]
    fn an_update_with_recordings_named_alike_killed_at_any_step_keeps_both() {
        let left = accented_pair("the previous build", true);
        let in_game = [accented_pair("the game", false), installed_players_files()].concat();
        // Renames 1 and 2 keep the previous build's demo and screenshot
        // aside, 3 moves it out of the way, 4 the game aside, 5 the new build
        // in, and each later one carries a file.
        let last = 5 + in_game.len();
        for crash_at in 1..=last {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            accented_update(root);
            crash(root, Operation::Switch, crash_at);
            let context = format!("update killed before rename #{crash_at}");
            let expected = match crash_at {
                1..=2 => Recovery::Nothing,
                3..=5 => Recovery::RolledBack(Operation::Switch),
                _ => Recovery::Finished(Operation::Switch),
            };
            assert_eq!(
                crate::ut99::boundary::testing::guarded(root, recover)
                    .unwrap()
                    .recovery,
                expected,
                "{context}"
            );
            if !matches!(expected, Recovery::Finished(_)) {
                crate::ut99::boundary::testing::guarded(root, switch).unwrap();
            }
            assert_in_game_once(root, &in_game, &context);
            assert_kept_once(root, &left, true, &context);
        }
    }

    #[test]
    fn recordings_differing_only_in_accented_case_are_never_carried_to_one_name() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        build(&game_dir(root), "v469e", OLD_OWNED, &[]);
        let both = [
            accented_pair("one take", true),
            accented_pair("another take", false),
        ]
        .concat();
        put_files(&game_dir(root), &both);
        // Two such names in one folder need a drive that tells them apart.
        if names(&game_dir(root).join("Demos")).len() < 2 {
            return;
        }
        build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
        let summary = crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (2, 2));
        assert_each_once(root, &both, "switched");
    }

    /// The installed old build whose only files of the player's are a demo
    /// and a screenshot ([`demo_and_screenshot`] `("v469e", 1)`), and a staged
    /// new one.
    fn recordings_only(root: &Path) {
        build(&game_dir(root), "v469e", OLD_OWNED, &[]);
        put_files(&game_dir(root), &demo_and_screenshot("v469e", 1));
        build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
    }

    /// A file the player saves at `relative` at the last moment, with its
    /// content.
    fn saved_late(relative: &str) -> (String, String) {
        (
            relative.to_string(),
            format!("{relative} saved at the last moment"),
        )
    }

    #[test]
    fn a_recording_that_appears_where_a_switch_carries_one_is_never_replaced() {
        let mine = demo_and_screenshot("v469e", 1);
        for (relative, content) in &mine {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            recordings_only(root);
            // It appears in the new build after the plan was made, right
            // before the carry.
            let late = saved_late(relative);
            let rename = appearing_at(game_dir(root).join(relative), late.1.clone());
            let err = replace(root, Operation::Switch, rename).unwrap_err();
            assert!(
                matches!(err, SwitchError::RolledBack(_)),
                "{relative}: {err}"
            );
            assert!(
                err.to_string().contains("already a file"),
                "{relative}: {err}"
            );
            assert!(!journal_path(root).exists(), "{relative}");
            assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
            assert_eq!(read(&game_dir(root).join(relative)), *content);
            assert_eq!(read(&staging_dir(root).join(relative)), late.1);
            assert_each_once(root, &[mine.clone(), vec![late]].concat(), relative);
        }
    }

    #[test]
    fn a_recording_that_appears_where_deleting_moves_one_is_never_replaced() {
        for i in 0..2 {
            // The previous build.
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            switched(root);
            let left = demo_and_screenshot("left", 3);
            put_files(&old_dir(root), &left);
            let (relative, content) = &left[i];
            let late = saved_late(relative);
            let rename = appearing_at(game_dir(root).join(relative), late.1.clone());
            let err = discard_old_with(root, rename).unwrap_err();
            assert!(
                matches!(err, SwitchError::Salvage { .. }),
                "{relative}: {err}"
            );
            assert_eq!(BuildRecord::load(&old_dir(root)).unwrap().tag, "v469e");
            assert_eq!(read(&old_dir(root).join(relative)), *content);
            assert_eq!(read(&game_dir(root).join(relative)), late.1);
            let all = [left.clone(), vec![late.clone()]].concat();
            assert_each_once(root, &all, relative);
            // Asked again, the game's file stays and the previous build's
            // goes aside.
            crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
            assert!(!old_dir(root).exists());
            assert_each_once(root, &all, relative);
            assert_eq!(read(&game_dir(root).join(relative)), late.1);
            assert_kept_once(root, &left[i..=i], true, relative);

            // An unfinished build.
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            switched(root);
            begin_staging(root).unwrap();
            put(&staging_dir(root), "System/Core.dll", "half unpacked");
            let half = demo_and_screenshot("half", 6);
            put_files(&staging_dir(root), &half);
            let (relative, content) = &half[i];
            let late = saved_late(relative);
            let rename = appearing_at(game_dir(root).join(relative), late.1.clone());
            let err = discard_staged_with(root, rename).unwrap_err();
            assert!(
                matches!(err, SwitchError::Salvage { .. }),
                "{relative}: {err}"
            );
            assert!(unfinished_build(root), "{relative}");
            assert_eq!(read(&staging_dir(root).join(relative)), *content);
            let all = [half.clone(), vec![late.clone()]].concat();
            assert_each_once(root, &all, relative);
            crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
            assert!(!staging_dir(root).exists());
            assert_each_once(root, &all, relative);
            assert_eq!(read(&game_dir(root).join(relative)), late.1);
            assert_kept_once(root, &half[i..=i], true, relative);
        }
    }

    #[test]
    fn a_recording_that_appears_where_a_roll_back_puts_one_back_is_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        recordings_only(root);
        let mine = demo_and_screenshot("v469e", 1);
        // Calls 1 and 2 move the trees, 3 carries the demo, 4 (the
        // screenshot) fails, and 5 puts the demo back where, at that moment,
        // a file of the same name appears.
        let late = saved_late(&mine[0].0);
        let at = old_dir(root).join(&late.0);
        let mut count = 0;
        let rename = |from: &Path, to: &Path| {
            count += 1;
            match count {
                4 => return Err(io::Error::other("injected failure #4")),
                5 => fs::write(&at, &late.1).unwrap(),
                _ => {}
            }
            move_entry(from, to)
        };
        let err = replace(root, Operation::Switch, rename).unwrap_err();
        assert!(matches!(err, SwitchError::NotRestored { .. }), "{err}");
        assert!(journal_path(root).is_file());
        let all = [mine, vec![late]].concat();
        assert_each_once(root, &all, "not put back");
        // Recovery won't choose between the two: nothing changes.
        let before = snapshot(root);
        let err = crate::ut99::boundary::testing::guarded(root, recover).unwrap_err();
        assert!(matches!(err, SwitchError::Unresolved { .. }), "{err}");
        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_recording_that_appears_where_recovery_carries_one_is_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        recordings_only(root);
        let mine = demo_and_screenshot("v469e", 1);
        // Killed once the trees had moved, before anything was carried.
        crash(root, Operation::Switch, 3);
        let late = saved_late(&mine[1].0);
        let rename = appearing_at(game_dir(root).join(&late.0), late.1.clone());
        let err = recover_with(root, rename).unwrap_err();
        assert!(matches!(err, SwitchError::NotRecovered { .. }), "{err}");
        assert!(journal_path(root).is_file());
        let all = [mine, vec![late]].concat();
        assert_each_once(root, &all, "recovery stopped");
        let before = snapshot(root);
        let err = crate::ut99::boundary::testing::guarded(root, recover).unwrap_err();
        assert!(matches!(err, SwitchError::Unresolved { .. }), "{err}");
        assert_eq!(snapshot(root), before);
    }

    // ---- an unfinished build stays provably the launcher's ----

    /// [`switched`], and a build begun at `game.new` that stopped part-way:
    /// the launcher's note and some files, no record.
    fn switched_with_unfinished_build(root: &Path) {
        switched(root);
        begin_staging(root).unwrap();
        put(&staging_dir(root), "System/Core.dll", "half unpacked");
    }

    #[test]
    fn an_unfinished_build_whose_move_away_fails_is_deleted_when_tried_again() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        switched_with_unfinished_build(root);
        let left = demo_and_screenshot("half", 6);
        put_files(&staging_dir(root), &left);
        // 1 and 2 move its demo and screenshot into the game; 3, the move to
        // game.retired, fails as on a file another program holds.
        let err = discard_staged_with(root, failing_on(&[3])).unwrap_err();
        assert!(matches!(err, SwitchError::Discard(_)), "{err}");
        assert_eq!(
            read(&staging_dir(root).join("System/Core.dll")),
            "half unpacked"
        );
        assert!(unfinished_build(root));
        assert!(!retiring_mark(root).exists());

        // Tried again once it is free.
        crate::ut99::boundary::testing::guarded(root, discard_staged).unwrap();
        assert!(!staging_dir(root).exists());
        assert!(!staging_mark(root).exists());
        assert!(!retired_dir(root).exists());
        assert_in_game_once(root, &left, "deleted the unfinished build");
    }

    #[test]
    fn going_back_undone_leaves_an_unfinished_build_the_launchers() {
        // 1 moves the unfinished build out of the way, 2 the game aside, 3
        // the old build in, 4 carries the first file.
        let cases: [&'static [usize]; 4] = [&[1], &[2], &[3], &[4]];
        for calls in cases {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            switched_with_unfinished_build(root);
            // Taken here: the launcher's note holds a nonce of this run.
            let before = snapshot(root);
            let err = replace(root, Operation::Revert, failing_on(calls)).unwrap_err();
            assert!(
                matches!(err, SwitchError::NotStarted(_) | SwitchError::RolledBack(_)),
                "{calls:?}: {err}"
            );
            assert_eq!(snapshot(root), before, "{calls:?}");
            assert!(unfinished_build(root), "{calls:?}");

            // Going back again works, and deletes it once done.
            crate::ut99::boundary::testing::guarded(root, revert).unwrap();
            assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
            assert_eq!(BuildRecord::load(&staging_dir(root)).unwrap().tag, "v469f");
            assert!(!retired_dir(root).exists(), "{calls:?}");
            assert!(!retiring_mark(root).exists(), "{calls:?}");
            assert!(!staging_mark(root).exists(), "{calls:?}");
        }
    }

    #[test]
    fn going_back_killed_with_an_unfinished_build_is_put_in_order() {
        let finished = install_snapshot(|root| {
            switched_with_unfinished_build(root);
            crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        });
        let files = switched_players_files();
        // 1 moves the unfinished build out of the way, 2 the game aside, 3
        // the old build in, and each later one carries a file.
        for crash_at in 1..=3 + files.len() {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            switched_with_unfinished_build(root);
            // Taken here: the launcher's note holds a nonce of this run.
            let before = snapshot(root);
            crash(root, Operation::Revert, crash_at);
            let context = format!("going back killed before rename #{crash_at}");
            // Still an install folder the launcher may recover.
            assert_eq!(
                crate::ut99::owner::check(root),
                Ok(crate::ut99::owner::Owned::Switching),
                "{context}"
            );
            let undone = crash_at <= 3;
            let expected = if undone {
                Recovery::RolledBack(Operation::Revert)
            } else {
                Recovery::Finished(Operation::Revert)
            };
            assert_eq!(
                crate::ut99::boundary::testing::guarded(root, recover)
                    .unwrap()
                    .recovery,
                expected,
                "{context}"
            );
            if undone {
                assert_eq!(snapshot(root), before, "{context}");
                assert!(unfinished_build(root), "{context}");
                crate::ut99::boundary::testing::guarded(root, revert).unwrap();
            }
            assert_in_game_once(root, &files, &context);
            assert_eq!(snapshot(root), finished, "{context}");
        }
    }

    /// The game is started while the switch walks the trees (after the
    /// boundary was entered, before the first move): the check asked again
    /// right before the first move stops it, nothing moved and no journal
    /// is left. The same for going back and deleting the previous build.
    #[test]
    fn a_game_started_during_the_walk_stops_every_operation_before_its_first_move() {
        use crate::ut99::boundary::testing::Slot;
        use crate::ut99::boundary::{Door, Ownership};
        use std::cell::Cell;

        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        build(&old_dir(root), "v469d", OLD_OWNED, &["Demos/old.dem"]);
        let before = snapshot(root);
        // Closed when the boundary is entered, running from the next look.
        let asked = Cell::new(0);
        let probe = |_: &Path| {
            asked.set(asked.get() + 1);
            asked.get() > 1
        };
        let door = Door::new(root, &Slot, &probe, Ownership::Root);
        let err = door.enter(switch).unwrap().unwrap_err();
        assert!(matches!(err, SwitchError::GameRunning), "{err:?}");
        assert_eq!(snapshot(root), before);
        assert!(!journal_path(root).exists());

        asked.set(0);
        let err = door.enter(discard_old).unwrap().unwrap_err();
        assert!(matches!(err, SwitchError::GameRunning), "{err:?}");
        assert_eq!(snapshot(root), before);
    }

    /// A game started while recovery reads the journal and looks at every
    /// planned file: recovery stops before its first move, forward or back,
    /// and leaves the journal for the next try.
    #[test]
    fn a_game_started_while_recovery_looks_stops_it_before_its_first_move() {
        use crate::ut99::boundary::testing::Slot;
        use crate::ut99::boundary::{Door, Ownership};
        use std::cell::Cell;

        // Killed before rename 4 is finished forward, before rename 2 undone.
        for (crash_at, done) in [
            (4, Recovery::Finished(Operation::Switch)),
            (2, Recovery::RolledBack(Operation::Switch)),
        ] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            installed(root);
            crash(root, Operation::Switch, crash_at);
            let before = snapshot(root);
            // Closed when the boundary is entered, running from the next look.
            let asked = Cell::new(0);
            let probe = |_: &Path| {
                asked.set(asked.get() + 1);
                asked.get() > 1
            };
            let door = Door::new(root, &Slot, &probe, Ownership::Root);
            let err = door.enter(recover).unwrap().unwrap_err();
            assert!(matches!(err, SwitchError::GameRunning), "{err:?}");
            assert_eq!(snapshot(root), before, "killed before rename #{crash_at}");
            assert!(journal_path(root).exists());
            assert_eq!(recover_with(root, move_entry).unwrap(), done);
        }
    }

    // ---- demos anywhere, and links in a tree being deleted ----

    /// Demos the game's `demorec` writes outside `Demos/`, with contents no
    /// other file has.
    fn stray_demos() -> Vec<(String, String)> {
        [
            ("System/foo.dem", "recorded with demorec"),
            ("Maps/sub/x.DEM", "a demo kept among the maps"),
        ]
        .map(|(path, content)| (path.to_string(), content.to_string()))
        .to_vec()
    }

    #[test]
    fn demos_anywhere_outlive_a_clean_reinstall_and_deleting_the_previous_build() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        let demos = stray_demos();
        put_files(&game_dir(root), &demos);

        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_in_game_once(root, &demos, "reinstalled");
        // One left in the previous build, as an earlier launcher left it.
        let left = vec![(
            "System/left.dem".to_string(),
            "a demo left in the previous build".to_string(),
        )];
        put_files(&old_dir(root), &left);

        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert!(!retired_dir(root).exists());
        assert_in_game_once(root, &[demos, left].concat(), "previous build deleted");
    }

    /// [`reinstall_staged`] with [`stray_demos`] in the game in use.
    fn reinstall_staged_with_stray_demos(root: &Path) {
        reinstall_staged(root);
        put_files(&game_dir(root), &stray_demos());
    }

    #[test]
    fn a_reinstall_with_stray_demos_killed_at_any_step_is_put_in_order() {
        kill_clean_at_every_step(reinstall_staged_with_stray_demos, Operation::Switch);
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged_with_stray_demos(root);
        replace(root, Operation::Switch, move_entry).unwrap();
        assert_in_game_once(root, &stray_demos(), "reinstalled");
    }

    #[cfg(unix)]
    #[test]
    fn linked_recordings_are_not_carried_and_their_targets_stay_as_they_are() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        let outside = tempfile::tempdir().unwrap();
        let demo = outside.path().join("real.dem");
        let shot = outside.path().join("shot.png");
        fs::write(&demo, "a demo kept somewhere else").unwrap();
        fs::write(&shot, "a screenshot kept somewhere else").unwrap();
        symlink(&demo, game_dir(root).join("System/linked.dem")).unwrap();
        fs::create_dir_all(game_dir(root).join("Demos")).unwrap();
        symlink(&shot, game_dir(root).join("Demos/link.png")).unwrap();
        let links = [("System/linked.dem", &demo), ("Demos/link.png", &shot)];

        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        for (link, _) in links {
            assert!(
                fs::symlink_metadata(game_dir(root).join(link)).is_err(),
                "{link}"
            );
            assert!(
                fs::symlink_metadata(old_dir(root).join(link))
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{link}"
            );
        }
        assert!(!kept_dir(root).exists());

        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert!(!retired_dir(root).exists());
        for (link, target) in links {
            assert!(
                fs::symlink_metadata(game_dir(root).join(link)).is_err(),
                "{link}"
            );
            let kept = kept_dir(root).join("v469e-1").join(link);
            assert!(
                fs::symlink_metadata(&kept)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{link}"
            );
            assert_eq!(&fs::read_link(&kept).unwrap(), target, "{link}");
        }
        assert_eq!(read(&demo), "a demo kept somewhere else");
        assert_eq!(read(&shot), "a screenshot kept somewhere else");
    }

    /// A demo replaced by a link between one try of its move and the next
    /// is not moved: the switch is undone, the link stays where the demo
    /// was, and what it points at is as it was.
    #[cfg(unix)]
    #[test]
    fn a_demo_that_becomes_a_link_while_it_moves_is_not_carried() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        put(&game_dir(root), "System/foo.dem", "recorded with demorec");
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("real.dem");
        fs::write(&target, "a demo kept somewhere else").unwrap();
        // The game in use is `game.old` by the time its files move.
        let demo = old_dir(root).join("System/foo.dem");
        let mut swapped = false;
        let rename = |from: &Path, to: &Path| {
            if from == demo.as_path() && !swapped {
                swapped = true;
                fs::remove_file(from).unwrap();
                std::os::unix::fs::symlink(&target, from).unwrap();
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            move_entry(from, to)
        };
        let err = replace(root, Operation::Switch, rename).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert!(err.to_string().contains("foo.dem"), "{err}");
        let at = game_dir(root).join("System/foo.dem");
        assert!(fs::symlink_metadata(&at).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&at).unwrap(), target);
        assert!(fs::symlink_metadata(staging_dir(root).join("System/foo.dem")).is_err());
        assert_eq!(read(&target), "a demo kept somewhere else");
    }

    #[cfg(unix)]
    #[test]
    fn links_in_a_build_being_deleted_are_kept_as_links_and_their_targets_left_alone() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let outside = tempfile::tempdir().unwrap();
        put(outside.path(), "Music/song.umx", "the player's music");
        put(outside.path(), "notes.txt", "the player's notes");
        let old = old_dir(root);
        let links = [
            ("Music", outside.path().join("Music")),
            ("System/Notes.txt", outside.path().join("notes.txt")),
            // Relative, so it still leads to the file once the tree is
            // moved to `game.retired`; one that leads nowhere is refused.
            (
                "SystemLocalized/Core.lnk",
                PathBuf::from("../System/Core.dll"),
            ),
        ];
        for (link, target) in &links {
            symlink(target, old.join(link)).unwrap();
        }
        assert!(!kept_dir(root).exists());

        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert!(!retired_dir(root).exists());
        for (link, target) in &links {
            let kept = kept_dir(root).join("v469e-1").join(link);
            assert!(
                fs::symlink_metadata(&kept)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{link}"
            );
            assert_eq!(&fs::read_link(&kept).unwrap(), target, "{link}");
        }
        assert_eq!(
            read(&outside.path().join("Music/song.umx")),
            "the player's music"
        );
        assert_eq!(
            read(&outside.path().join("notes.txt")),
            "the player's notes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_cannot_be_kept_stops_the_deletion_and_names_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let outside = tempfile::tempdir().unwrap();
        put(outside.path(), "Music/song.umx", "the player's music");
        std::os::unix::fs::symlink(outside.path().join("Music"), old_dir(root).join("Music"))
            .unwrap();

        let err = discard_old_with(root, |from: &Path, to: &Path| {
            if from.ends_with("Music") {
                Err(io::Error::other("injected failure"))
            } else {
                move_entry(from, to)
            }
        })
        .unwrap_err();
        assert!(matches!(err, SwitchError::Discard(_)), "{err}");
        assert!(
            err.to_string()
                .contains(&retired_dir(root).join("Music").display().to_string()),
            "{err}"
        );
        // Nothing of the tree is deleted, and the link is where it was.
        assert_eq!(BuildRecord::load(&retired_dir(root)).unwrap().tag, "v469e");
        assert!(retired_dir(root).join("System/Core.dll").is_file());
        assert!(fs::symlink_metadata(retired_dir(root).join("Music"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            read(&outside.path().join("Music/song.umx")),
            "the player's music"
        );

        // The next run finishes it.
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!retired_dir(root).exists());
        assert!(fs::symlink_metadata(kept_dir(root).join("v469e-1/Music"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            read(&outside.path().join("Music/song.umx")),
            "the player's music"
        );
    }

    /// A junction (made with `mklink /J`, which needs no privilege) in the
    /// previous build is moved into `kept` as the junction itself; the folder
    /// it points at and its file stay as they were.
    #[cfg(windows)]
    #[test]
    fn a_junction_in_the_previous_build_is_kept_and_its_folder_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let outside = tempfile::tempdir().unwrap();
        put(outside.path(), "Music/song.umx", "the player's music");
        let link = old_dir(root).join("Music");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path().join("Music"))
            .status()
            .unwrap();
        assert!(made.success());
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!kept_dir(root).exists());

        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert!(!retired_dir(root).exists());
        let kept = kept_dir(root).join("v469e-1").join("Music");
        assert!(fs::symlink_metadata(&kept)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            read(&outside.path().join("Music/song.umx")),
            "the player's music"
        );
        assert_eq!(names(&outside.path().join("Music")), ["song.umx"]);
    }

    /// A previous build (after an update from [`installed`]) holding
    /// `Music`, a link to a folder outside the install with one file in it.
    /// Returns that outside folder's parent.
    #[cfg(unix)]
    fn previous_build_with_linked_music(root: &Path) -> tempfile::TempDir {
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let outside = tempfile::tempdir().unwrap();
        put(outside.path(), "Music/song.umx", "the player's music");
        std::os::unix::fs::symlink(outside.path().join("Music"), old_dir(root).join("Music"))
            .unwrap();
        outside
    }

    /// The tree waiting at `game.retired` is whole and still the launcher's
    /// to delete: its record, its sentinel matching the note, and its link
    /// `Music` pointing where it did.
    #[cfg(unix)]
    fn assert_retired_whole(root: &Path, outside: &Path, context: &str) {
        let retired = retired_dir(root);
        assert_eq!(
            BuildRecord::load(&retired).unwrap().tag,
            "v469e",
            "{context}"
        );
        assert!(retired.join("System/Core.dll").is_file(), "{context}");
        assert!(vouched(&retired, &retiring_mark(root)), "{context}");
        assert_eq!(
            fs::read_link(retired.join("Music")).unwrap(),
            outside.join("Music"),
            "{context}"
        );
    }

    /// While it lives, [`link_identities`] reads `answer` for every path;
    /// dropped (a failing test too), it reads the real identities again.
    struct FakeIdentities;

    impl FakeIdentities {
        fn reading(answer: (Option<String>, Followed)) -> Self {
            LINK_IDENTITIES.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |_: &Path| answer.clone()));
            });
            Self
        }
    }

    impl Drop for FakeIdentities {
        fn drop(&mut self) {
            LINK_IDENTITIES.with(|hook| *hook.borrow_mut() = None);
        }
    }

    /// Identity reads a system that can't address a link itself gives: the
    /// same both ways, its own unreadable, or what it leads to there but
    /// unreadable.
    #[cfg(unix)]
    fn indistinct_identities() -> [(Option<String>, Followed); 3] {
        let same = || "1:2:3".to_string();
        [
            (Some(same()), Followed::Identity(same())),
            (None, Followed::Identity(same())),
            (Some(same()), Followed::Unreadable),
        ]
    }

    /// [`previous_build_with_linked_music`] with a demo and a screenshot
    /// left in the previous build.
    #[cfg(unix)]
    fn previous_build_with_linked_music_and_recordings(
        root: &Path,
    ) -> (tempfile::TempDir, Vec<(String, String)>) {
        let outside = previous_build_with_linked_music(root);
        let left = demo_and_screenshot("left", 3);
        put_files(&old_dir(root), &left);
        (outside, left)
    }

    /// The refusal of a link the launcher can't move aside, as the error of
    /// an operation that says `prefix`.
    fn link_refusal(prefix: &str, link: &Path) -> String {
        format!(
            "{prefix} {} is a link the launcher can't move aside safely on this system. Remove \
             that link yourself, then try again.",
            link.display()
        )
    }

    /// Where the system can't tell a link in the previous build from what
    /// it points to, deleting that build is refused before anything of it
    /// starts: it stays `game.old` with its note and its recordings, nothing
    /// goes to `game.retired` or `kept`, and what the link points to is as
    /// it was. Once the link is removed, the deletion goes through.
    #[cfg(unix)]
    #[test]
    fn deleting_a_previous_build_with_a_link_it_cannot_move_aside_changes_nothing() {
        for answer in indistinct_identities() {
            let context = format!("{answer:?}");
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            let (outside, left) = previous_build_with_linked_music_and_recordings(root);
            let before = snapshot(root);
            let note = fs::read(root.join(OLD_NOTE)).unwrap();
            let link = old_dir(root).join("Music");

            let err = {
                let _fake = FakeIdentities::reading(answer);
                crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err()
            };
            assert!(matches!(err, SwitchError::Discard(_)), "{context}: {err}");
            assert_eq!(
                err.to_string(),
                link_refusal(
                    "couldn't delete an old game build (the game in use was not changed):",
                    &link
                ),
                "{context}"
            );
            assert_eq!(snapshot(root), before, "{context}");
            assert_eq!(fs::read(root.join(OLD_NOTE)).unwrap(), note, "{context}");
            assert!(!retired_dir(root).exists(), "{context}");
            assert!(!kept_dir(root).exists(), "{context}");
            assert_eq!(
                fs::read_link(&link).unwrap(),
                outside.path().join("Music"),
                "{context}"
            );
            assert_eq!(names(&outside.path().join("Music")), ["song.umx"]);

            // The player removes the link: the deletion goes through.
            fs::remove_file(&link).unwrap();
            {
                let _fake = FakeIdentities::reading(indistinct_identities()[0].clone());
                crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
            }
            assert!(!old_dir(root).exists(), "{context}");
            assert!(!retired_dir(root).exists(), "{context}");
            assert_in_game_once(root, &left, &context);
            assert_eq!(
                read(&outside.path().join("Music/song.umx")),
                "the player's music"
            );
        }
    }

    /// After that refusal the previous build is still one to go back to.
    #[cfg(unix)]
    #[test]
    fn a_previous_build_refused_for_its_link_can_still_be_restored() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let (outside, left) = previous_build_with_linked_music_and_recordings(root);
        let _fake = FakeIdentities::reading(indistinct_identities()[0].clone());
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err();
        assert!(previous_build_now(root).unwrap().is_some());

        crate::ut99::boundary::testing::guarded(root, revert).unwrap();
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert_in_game_once(root, &left, "restored");
        assert_eq!(
            fs::read_link(game_dir(root).join("Music")).unwrap(),
            outside.path().join("Music")
        );
        assert_eq!(names(&outside.path().join("Music")), ["song.umx"]);
    }

    /// A switch that would replace a previous build with a link the system
    /// can't tell from what it points to is refused before its journal is
    /// written: the game in use, the previous build with its note and
    /// recordings, and the staged build all stay as they were.
    #[cfg(unix)]
    #[test]
    fn a_switch_replacing_a_previous_build_with_a_link_it_cannot_move_aside_changes_nothing() {
        for answer in indistinct_identities() {
            let context = format!("{answer:?}");
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            let (outside, _left) = previous_build_with_linked_music_and_recordings(root);
            build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
            let before = snapshot(root);
            let note = fs::read(root.join(OLD_NOTE)).unwrap();

            let err = {
                let _fake = FakeIdentities::reading(answer);
                crate::ut99::boundary::testing::guarded(root, switch).unwrap_err()
            };
            assert!(
                matches!(err, SwitchError::NotStarted(_)),
                "{context}: {err}"
            );
            assert_eq!(
                err.to_string(),
                link_refusal(
                    "couldn't switch the game's files (the game in use was not changed):",
                    &old_dir(root).join("Music")
                ),
                "{context}"
            );
            assert!(!journal_path(root).exists(), "{context}");
            assert_eq!(snapshot(root), before, "{context}");
            assert_eq!(fs::read(root.join(OLD_NOTE)).unwrap(), note, "{context}");
            assert_eq!(names(&outside.path().join("Music")), ["song.umx"]);
        }
    }

    /// A tree already at `game.retired` (left by an earlier run) whose link
    /// the system can't tell from what it points to stays there whole, still
    /// the launcher's to delete; the next run tries again.
    #[cfg(unix)]
    #[test]
    fn a_retired_tree_with_a_link_it_cannot_move_aside_stays_for_the_next_run() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outside = previous_build_with_linked_music(root);
        mark_tree(&old_dir(root), &retiring_mark(root)).unwrap();
        fs::rename(old_dir(root), retired_dir(root)).unwrap();
        let link = retired_dir(root).join("Music");
        let err = {
            let _fake = FakeIdentities::reading(indistinct_identities()[0].clone());
            crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err()
        };
        assert_eq!(
            err.to_string(),
            link_refusal(
                "couldn't delete an old game build (the game in use was not changed):",
                &link
            )
        );
        assert!(!kept_dir(root).exists());
        assert_retired_whole(root, outside.path(), "refused");
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!retired_dir(root).exists());
        assert_eq!(
            fs::read_link(kept_dir(root).join("v469e-1/Music")).unwrap(),
            outside.path().join("Music")
        );
        assert_eq!(names(&outside.path().join("Music")), ["song.umx"]);
    }

    /// A move that said it moved the link but moved what it points to
    /// instead (as Wine did with a Unix link) is caught: nothing is moved
    /// back and nothing is deleted, the error says where the folder is now,
    /// and its file is as it was. The tree stays the launcher's to delete;
    /// the next run keeps the link, which leads nowhere now, and deletes it,
    /// leaving the folder where the error said.
    #[cfg(unix)]
    #[test]
    fn a_link_move_that_moved_what_it_points_to_is_caught_and_nothing_is_deleted() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outside = previous_build_with_linked_music(root);
        let link = retired_dir(root).join("Music");
        let err = discard_old_with(root, |from: &Path, to: &Path| {
            if from == link.as_path() {
                let target = fs::read_link(from)?;
                return fs::rename(target, to);
            }
            move_entry(from, to)
        })
        .unwrap_err();
        let landed = kept_dir(root).join("v469e-1/Music");
        assert!(matches!(err, SwitchError::Discard(_)), "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "couldn't delete an old game build (the game in use was not changed): {} is a \
                 link the launcher couldn't move aside: the link is still there, and what is \
                 now at {} is not the link (most likely what it points to). Nothing was \
                 deleted. Move that back to where the link points, remove the link yourself, \
                 then try again.",
                link.display(),
                landed.display()
            )
        );
        assert_retired_whole(root, outside.path(), "caught");
        assert_eq!(read(&landed.join("song.umx")), "the player's music");
        assert!(!outside.path().join("Music").exists());

        // The next run keeps the link, which leads nowhere now, and deletes
        // the tree; the folder stays where the error said.
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!retired_dir(root).exists());
        assert_eq!(
            fs::read_link(kept_dir(root).join("v469e-2/Music")).unwrap(),
            outside.path().join("Music")
        );
        assert_eq!(read(&landed.join("song.umx")), "the player's music");
    }

    /// A move that said it moved the link but left it at neither place is
    /// caught too, with nothing deleted.
    #[cfg(unix)]
    #[test]
    fn a_link_move_that_lost_the_link_is_caught_and_nothing_is_deleted() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outside = previous_build_with_linked_music(root);
        let elsewhere = tempfile::tempdir().unwrap();
        let link = retired_dir(root).join("Music");
        let err = discard_old_with(root, |from: &Path, to: &Path| {
            if from == link.as_path() {
                return fs::rename(from, elsewhere.path().join("Music"));
            }
            move_entry(from, to)
        })
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "couldn't delete an old game build (the game in use was not changed): {} is a \
                 link the launcher couldn't move aside: it did not arrive at {}. Nothing was \
                 deleted. Check both places, then try again.",
                link.display(),
                kept_dir(root).join("v469e-1/Music").display()
            )
        );
        assert_eq!(BuildRecord::load(&retired_dir(root)).unwrap().tag, "v469e");
        assert!(vouched(&retired_dir(root), &retiring_mark(root)));
        assert_eq!(
            read(&outside.path().join("Music/song.umx")),
            "the player's music"
        );
    }

    /// A symbolic link to a file in the previous build is moved into `kept`
    /// as the link itself; the file stays as it was. Making one needs a
    /// privilege (or Developer Mode): without it the test has nothing to
    /// check and says so.
    #[cfg(windows)]
    #[test]
    fn a_file_symlink_in_the_previous_build_is_kept_and_its_file_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let notes = outside.path().join("notes.txt");
        fs::write(&notes, "the player's notes").unwrap();
        let link = old_dir(root).join("System/Notes.txt");
        if let Err(e) = std::os::windows::fs::symlink_file(&notes, &link) {
            eprintln!("skipped: can't make a file symlink here: {e}");
            return;
        }
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert!(!retired_dir(root).exists());
        let kept = kept_dir(root).join("v469e-1/System/Notes.txt");
        assert!(fs::symlink_metadata(&kept)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&kept).unwrap(), notes);
        assert_eq!(read(&notes), "the player's notes");
    }

    // ---- links among the player's files a switch carries ----

    /// [`installed`] with `Music` in the game in use, a link to a folder
    /// with one file in it, outside the trees (in `elsewhere` under the
    /// install root, so a test that only gets the root can find it).
    #[cfg(unix)]
    fn installed_with_linked_music(root: &Path) {
        installed(root);
        put(root, "elsewhere/Music/song.umx", "the player's music");
        std::os::unix::fs::symlink(root.join("elsewhere/Music"), game_dir(root).join("Music"))
            .unwrap();
    }

    /// The link of [`installed_with_linked_music`] is at `at`, still a link
    /// to the same folder, and that folder is as it was.
    #[cfg(unix)]
    fn assert_linked_music(root: &Path, at: &Path, context: &str) {
        assert!(
            fs::symlink_metadata(at).unwrap().file_type().is_symlink(),
            "{context}"
        );
        assert_eq!(
            fs::read_link(at).unwrap(),
            root.join("elsewhere/Music"),
            "{context}"
        );
        assert_eq!(
            names(&root.join("elsewhere/Music")),
            ["song.umx"],
            "{context}"
        );
        assert_eq!(
            read(&root.join("elsewhere/Music/song.umx")),
            "the player's music",
            "{context}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_update_carries_a_link_as_the_link_itself() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed_with_linked_music(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        assert_linked_music(root, &game_dir(root).join("Music"), "updated");
        assert!(fs::symlink_metadata(old_dir(root).join("Music")).is_err());
        assert!(!kept_dir(root).exists());
    }

    /// An update whose carry would move a link the system can't tell from
    /// what it points to is refused before its journal: both trees as they
    /// were, nothing in `kept`.
    #[cfg(unix)]
    #[test]
    fn an_update_with_a_link_it_cannot_move_aside_changes_nothing() {
        for answer in indistinct_identities() {
            let context = format!("{answer:?}");
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            installed_with_linked_music(root);
            let before = snapshot(root);
            let err = {
                let _fake = FakeIdentities::reading(answer);
                crate::ut99::boundary::testing::guarded(root, switch).unwrap_err()
            };
            assert!(
                matches!(err, SwitchError::NotStarted(_)),
                "{context}: {err}"
            );
            assert_eq!(
                err.to_string(),
                link_refusal(
                    "couldn't switch the game's files (the game in use was not changed):",
                    &game_dir(root).join("Music")
                ),
                "{context}"
            );
            assert!(!journal_path(root).exists(), "{context}");
            assert_eq!(snapshot(root), before, "{context}");
            assert!(!kept_dir(root).exists(), "{context}");
            assert_linked_music(root, &game_dir(root).join("Music"), &context);
        }
    }

    /// A carry whose move said it moved the link but moved what it points
    /// to instead is caught and the switch stops there, undoing nothing:
    /// undoing would take that folder away with the new build. The journal
    /// stays, so nothing is deleted, and recovery refuses until the player
    /// has put the folder back; then it finishes the switch.
    #[cfg(unix)]
    #[test]
    fn a_carry_that_moved_what_a_link_points_to_stops_with_nothing_lost() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed_with_linked_music(root);
        let link = old_dir(root).join("Music");
        let err = replace(root, Operation::Switch, |from: &Path, to: &Path| {
            if from == link.as_path() {
                return fs::rename(fs::read_link(from)?, to);
            }
            move_entry(from, to)
        })
        .unwrap_err();
        let landed = game_dir(root).join("Music");
        assert!(matches!(err, SwitchError::NotRestored { .. }), "{err}");
        assert!(
            err.to_string().contains(&format!(
                "{} is a link the launcher couldn't move aside: the link is still there, and \
                 what is now at {} is not the link",
                link.display(),
                landed.display()
            )),
            "{err}"
        );
        assert!(journal_path(root).exists());
        assert_eq!(BuildRecord::load(&old_dir(root)).unwrap().tag, "v469e");
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469f");
        assert_eq!(read(&landed.join("song.umx")), "the player's music");
        assert_eq!(fs::read_link(&link).unwrap(), root.join("elsewhere/Music"));
        // Nothing can be deleted while the journal is there, and recovery
        // won't guess which of the two places is right.
        assert!(matches!(
            crate::ut99::boundary::testing::guarded(root, discard_old).unwrap_err(),
            SwitchError::Interrupted { .. }
        ));
        assert!(matches!(
            crate::ut99::boundary::testing::guarded(root, recover).unwrap_err(),
            SwitchError::Unresolved { .. }
        ));
        assert_eq!(read(&landed.join("song.umx")), "the player's music");
        // The player puts the folder back: recovery finishes the switch,
        // carrying the link itself.
        fs::rename(&landed, root.join("elsewhere/Music")).unwrap();
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root, recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        assert_linked_music(root, &game_dir(root).join("Music"), "recovered");
    }

    /// An update with a carried link killed before each of its renames (and
    /// before its journal is removed) is put in order by recovery, the link
    /// moved only as itself; a failure after the link was carried undoes it
    /// the same way.
    #[cfg(unix)]
    #[test]
    fn an_update_with_a_carried_link_killed_at_any_step_is_put_in_order() {
        let before = install_snapshot(installed_with_linked_music);
        let finished = install_snapshot(|root| {
            installed_with_linked_music(root);
            replace(root, Operation::Switch, move_entry).unwrap();
        });
        // 1 moves the game aside, 2 the new build in, then one per carry.
        let moves = PLAYER.len() + 1;
        for crash_at in 1..=moves + 2 {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            installed_with_linked_music(root);
            crash(root, Operation::Switch, crash_at);
            let context = format!("killed before rename #{crash_at}");
            let (expected, want) = if crash_at <= 2 {
                (Recovery::RolledBack(Operation::Switch), &before)
            } else {
                (Recovery::Finished(Operation::Switch), &finished)
            };
            assert_eq!(
                crate::ut99::boundary::testing::guarded(root, recover)
                    .unwrap()
                    .recovery,
                expected,
                "{context}"
            );
            assert!(!journal_path(root).exists(), "{context}");
            assert_eq!(&snapshot(root), want, "{context}");
            assert_linked_music(root, &game_dir(root).join("Music"), &context);
        }
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed_with_linked_music(root);
        crash_before_removing_the_journal(root, Operation::Switch);
        assert_eq!(
            crate::ut99::boundary::testing::guarded(root, recover)
                .unwrap()
                .recovery,
            Recovery::Finished(Operation::Switch)
        );
        assert_eq!(snapshot(root), finished);
        assert_linked_music(root, &game_dir(root).join("Music"), "journal left");

        // The last carry fails after the link was carried: undone, the link
        // goes back as itself.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed_with_linked_music(root);
        let err = replace(root, Operation::Switch, failing_on(&[8])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root), before);
        assert_linked_music(root, &game_dir(root).join("Music"), "rolled back");
    }

    // ---- which reparse points move as links; links that lead nowhere ----

    #[test]
    fn only_reparse_points_that_name_another_file_move_as_links() {
        let reparse = REPARSE_POINT_ATTRIBUTE;
        for (what, read, link) in [
            ("symbolic link", Some((reparse, 0xA000_000C)), true),
            ("junction (mount point)", Some((reparse, 0xA000_0003)), true),
            ("cloud placeholder", Some((reparse, 0x9000_001A)), false),
            (
                "cloud placeholder, other kind",
                Some((reparse, 0x9000_601A)),
                false,
            ),
            ("deduplicated file", Some((reparse, 0x8000_0013)), false),
            (
                "compressed by Windows (WOF)",
                Some((reparse, 0x8000_0017)),
                false,
            ),
            ("not a reparse point", Some((0x20, 0)), false),
            ("tag unreadable", None, true),
        ] {
            assert_eq!(name_surrogate(read), link, "{what}");
        }
    }

    #[test]
    fn a_listed_link_stays_a_link_and_only_a_shown_ordinary_reparse_point_is_not_one() {
        let reparse = REPARSE_POINT_ATTRIBUTE;
        let plain = Some((0x20, 0));
        let cloud = Some((reparse, 0x9000_001A));
        let junction = Some((reparse, 0xA000_0003));
        for (what, symlink, listed_reparse, handle, link) in [
            (
                "listed as a link, the handle reads an ordinary file",
                true,
                true,
                plain,
                true,
            ),
            (
                "listed as a link, the handle reads a cloud tag",
                true,
                true,
                cloud,
                true,
            ),
            (
                "listed as a link, the handle can't be read",
                true,
                true,
                None,
                true,
            ),
            (
                "reparse point, the handle reads no reparse point",
                false,
                true,
                plain,
                true,
            ),
            (
                "reparse point, the handle can't be read",
                false,
                true,
                None,
                true,
            ),
            (
                "reparse point, the handle reads a junction",
                false,
                true,
                junction,
                true,
            ),
            (
                "reparse point, the handle reads a cloud tag",
                false,
                true,
                cloud,
                false,
            ),
        ] {
            assert_eq!(
                link_by_probes(symlink, listed_reparse, || handle),
                link,
                "{what}"
            );
        }
        // Neither listed as a link nor with the reparse attribute: no link,
        // and no handle is opened to ask.
        assert!(!link_by_probes(false, false, || panic!("asked the handle")));
    }

    /// While it lives, the looks at an entry read what `probe` says for its
    /// path (`None`: the disk); dropped (a failing test too), the disk again.
    struct FakeProbes;

    impl FakeProbes {
        fn reading(probe: impl Fn(&Path) -> Option<Readings> + 'static) -> Self {
            LINK_PROBES.with(|hook| *hook.borrow_mut() = Some(Box::new(probe)));
            Self
        }
    }

    impl Drop for FakeProbes {
        fn drop(&mut self) {
            LINK_PROBES.with(|hook| *hook.borrow_mut() = None);
        }
    }

    /// The folders `Linked/Nested` (real folders, so a walk that took
    /// `Linked` for a folder would go into it), with `Linked`'s listing read
    /// as `linked` says (listed as a symbolic link, with the reparse
    /// attribute, the handle) and its own name as a plain folder; the links
    /// [`links_in`] finds.
    fn links_found_with(linked: (bool, bool, Option<(u32, u32)>)) -> Vec<String> {
        let tree = tempfile::tempdir().unwrap();
        fs::create_dir_all(tree.path().join("Linked/Nested")).unwrap();
        let _fake = FakeProbes::reading(move |path| {
            Some(if path.file_name().is_some_and(|name| name == "Linked") {
                Readings {
                    listing: (linked.0, linked.1),
                    path: (false, false),
                    handle: linked.2,
                }
            } else {
                // Nested would read as a junction, were it looked at.
                Readings {
                    listing: (false, true),
                    path: (false, true),
                    handle: Some((REPARSE_POINT_ATTRIBUTE, 0xA000_0003)),
                }
            })
        });
        links_in(tree.path())
            .unwrap()
            .into_iter()
            .map(|entry| entry.key)
            .collect()
    }

    #[test]
    fn a_folder_listed_as_a_link_is_not_walked_into_whatever_its_handle_reads() {
        let plain = Some((0x20, 0));
        // Listed as a link; the handle, opened by following the name, reads
        // the ordinary folder it points to.
        assert_eq!(links_found_with((true, true, plain)), ["Linked"]);
        // Listed with the reparse attribute; the handle reads no reparse
        // point at all.
        assert_eq!(links_found_with((false, true, plain)), ["Linked"]);
        // Listed with the reparse attribute; the handle shows a cloud
        // placeholder folder: an ordinary folder, walked into.
        assert_eq!(
            links_found_with((false, true, Some((REPARSE_POINT_ATTRIBUTE, 0x9000_001A)))),
            ["Linked/Nested"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_update_carries_a_link_that_leads_nowhere_as_itself() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        let nowhere = root.join("nowhere");
        std::os::unix::fs::symlink(&nowhere, game_dir(root).join("Ghost")).unwrap();
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let carried = game_dir(root).join("Ghost");
        assert!(fs::symlink_metadata(&carried)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&carried).unwrap(), nowhere);
        assert!(fs::symlink_metadata(old_dir(root).join("Ghost")).is_err());
        assert!(fs::symlink_metadata(&nowhere).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_previous_build_keeps_a_link_that_leads_nowhere_as_itself() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        let nowhere = root.join("nowhere");
        std::os::unix::fs::symlink(&nowhere, old_dir(root).join("Ghost")).unwrap();
        crate::ut99::boundary::testing::guarded(root, discard_old).unwrap();
        assert!(!old_dir(root).exists());
        assert!(!retired_dir(root).exists());
        let kept = kept_dir(root).join("v469e-1/Ghost");
        assert!(fs::symlink_metadata(&kept)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&kept).unwrap(), nowhere);
    }

    /// A link whose target is there but can't be read (a folder on the way
    /// closed to the player) is still refused, before anything moves.
    #[cfg(unix)]
    #[test]
    fn an_update_with_a_link_whose_target_cannot_be_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        put(root, "locked/inner/song.umx", "the player's music");
        let link = game_dir(root).join("Locked");
        std::os::unix::fs::symlink(root.join("locked/inner"), &link).unwrap();
        let locked = root.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let err = crate::ut99::boundary::testing::guarded(root, switch).unwrap_err();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            err.to_string(),
            link_refusal(
                "couldn't switch the game's files (the game in use was not changed):",
                &link
            )
        );
        assert!(!journal_path(root).exists());
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert_eq!(
            read(&root.join("locked/inner/song.umx")),
            "the player's music"
        );
    }

    /// A relative link that leads somewhere in the tree in use leads nowhere
    /// from the new build: when the switch fails after carrying it, undoing
    /// puts it back as itself, and it leads where it did.
    #[cfg(unix)]
    #[test]
    fn undoing_the_carry_of_a_relative_link_puts_it_back() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        let link = game_dir(root).join("Maps/Old.lnk");
        let target = PathBuf::from("../SystemLocalized/Old.int");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // 1 moves the game aside, 2 the new build in, 3 to 8 carry; the
        // link is the third carry, the last one fails.
        let err = replace(root, Operation::Switch, failing_on(&[8])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469e");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), target);
        assert_eq!(read(&link), "v469e:SystemLocalized/Old.int");
        assert!(fs::symlink_metadata(staging_dir(root).join("Maps/Old.lnk")).is_err());
    }

    // ---- a system where only a folder's listing knows a link is one ----

    /// The looks a system that opens a link's own name as what it points to
    /// gives for the folder link `Music` (measured under Wine/Proton): its
    /// folder's listing says a symbolic link with the reparse attribute, its
    /// own name a plain folder, a handle to it a plain folder, and both
    /// identity reads the same. Every other entry reads as it is on disk.
    /// `Music` is a real folder here, standing for the folder the link leads
    /// to as every open of its name finds it.
    fn reading_music_as_wine_does() -> (FakeProbes, FakeIdentities) {
        let probes = FakeProbes::reading(|path| {
            path.file_name()
                .is_some_and(|name| name == "Music")
                .then_some(Readings {
                    listing: (true, true),
                    path: (false, false),
                    handle: Some((0x10, 0)),
                })
        });
        let same = "7:42:1".to_string();
        let identities = FakeIdentities::reading((Some(same.clone()), Followed::Identity(same)));
        (probes, identities)
    }

    /// A switch, going back or a deletion of the tree `music_in` (under
    /// `root`) as `operation` does it, with `Music` in that tree read as
    /// Wine reads a link to a folder: refused before anything changes, with
    /// the refusal `prefix` names `Music` by.
    fn refused_for_music_as_wine_reads_it(
        root: &Path,
        music_in: &Path,
        operation: fn(&Closed<'_>) -> Result<(), SwitchError>,
        prefix: &str,
    ) {
        put(music_in, "Music/song.umx", "the player's music");
        let before = snapshot(root);
        let err = {
            let _fake = reading_music_as_wine_does();
            crate::ut99::boundary::testing::guarded(root, operation).unwrap_err()
        };
        assert_eq!(
            err.to_string(),
            link_refusal(prefix, &music_in.join("Music"))
        );
        assert!(!journal_path(root).exists());
        assert!(!kept_dir(root).exists());
        assert!(!retired_dir(root).exists());
        assert_eq!(snapshot(root), before);
        assert_eq!(read(&music_in.join("Music/song.umx")), "the player's music");
    }

    const SWITCH_REFUSED: &str =
        "couldn't switch the game's files (the game in use was not changed):";

    #[test]
    fn an_update_carrying_a_folder_link_only_its_listing_knows_is_refused_before_the_journal() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        refused_for_music_as_wine_reads_it(
            root,
            &game_dir(root),
            |inside| switch(inside).map(|_| ()),
            SWITCH_REFUSED,
        );
    }

    #[test]
    fn restoring_the_previous_build_carrying_a_folder_link_only_its_listing_knows_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        refused_for_music_as_wine_reads_it(
            root,
            &game_dir(root),
            |inside| revert(inside).map(|_| ()),
            SWITCH_REFUSED,
        );
    }

    #[test]
    fn deleting_a_previous_build_with_a_folder_link_only_its_listing_knows_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        crate::ut99::boundary::testing::guarded(root, switch).unwrap();
        refused_for_music_as_wine_reads_it(
            root,
            &old_dir(root),
            discard_old,
            "couldn't delete an old game build (the game in use was not changed):",
        );
    }

    /// Were the early check skipped, the carry itself refuses such a link:
    /// the move function is never called for it, and a link-only move of it
    /// (what every try of a link's move is) refuses too.
    #[test]
    fn a_carry_of_a_folder_link_only_its_listing_knows_never_renames_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        installed(root);
        let game = game_dir(root);
        put(&game, "Music/song.umx", "the player's music");
        let _fake = reading_music_as_wine_does();
        // The plan's verdict, from the listing as such a system gives it.
        let link = walk(&game)
            .unwrap()
            .files
            .iter()
            .any(|entry| entry.key == "Music" && entry.link);
        assert!(link);
        let planned = Move {
            from: PathBuf::from("Music"),
            to: PathBuf::from("Music"),
            kept: false,
            recording: false,
            link,
        };
        let mut renamed = Vec::new();
        let err = carry(
            &game,
            &staging_dir(root),
            root,
            &[planned],
            &mut Done::default(),
            &mut |from: &Path, to: &Path| {
                renamed.push(from.to_path_buf());
                move_entry(from, to)
            },
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            link_refusal("", &game.join("Music")).trim_start()
        );
        assert!(renamed.is_empty(), "{renamed:?}");
        let err = {
            let _link = MovingGuard::start(Moving::Link);
            move_entry(&game.join("Music"), &staging_dir(root).join("Music")).unwrap_err()
        };
        assert_eq!(
            err.to_string(),
            link_refusal("", &game.join("Music")).trim_start()
        );
        assert_eq!(read(&game.join("Music/song.umx")), "the player's music");
        assert!(!staging_dir(root).join("Music").exists());
    }
}
