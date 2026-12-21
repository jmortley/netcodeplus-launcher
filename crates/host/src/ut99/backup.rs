//! Settings backups: complete, immutable restore points of the game's three
//! settings files, taken before a step that changes them (an import,
//! Restore PG settings, a restore) when the player wants one, and when the
//! player clicks Back up now.
//!
//! A backup is a folder `<root>/backups/<stamp>[-n]` beside the game, not
//! inside it: a clean reinstall or a deleted previous build takes a game
//! folder away, never the backups. It holds `System/<file>` with the exact
//! bytes of each settings file that was there, and `backup.json` ([`Meta`]),
//! written last. Only a folder that holds exactly that, every copy matching
//! `backup.json`, with no link in it, is a backup ([`list`]); anything else
//! under `backups` is never listed, counted, restored or deleted.
//!
//! Only the [`Plan::limit`] most recently used backups are kept, by the later of
//! when each was made and when it was last put back ([`Backup::used`]):
//! once a new one is complete, older ones are deleted, oldest first, never
//! the one just made nor one a restore reads from. A backup put back is
//! marked so (`restored_at`) and so is kept. Only a step that took a new
//! backup deletes old ones: a restore without one marks the backup it put
//! back and deletes none. A deletion that fails is a note, not an error.
//!
//! Every backup belongs to a line ([`Meta::line`]: a hidden id each capture
//! writes, the folder's name for backups of earlier launchers). The player
//! can lock a backup ([`set_locked`], `locked` in its `backup.json`, kept in
//! its own folder so it outlives the launcher's state) and name it
//! ([`set_name`]). The newest copy of a line ([`Backup::revision`]), when locked, is
//! pinned ([`Backup::is_pinned`]): never deleted by the launcher and not
//! counted toward [`Plan::limit`]; the pin is read again right before a
//! deletion starts, so a lock taken meanwhile keeps the backup. Overwrite
//! ([`overwrite`]) takes a new backup of the pinned one's line with its name
//! and lock: the copy it replaces is ordinary from then on.
//!
//! The folders are made fresh with plain names, nothing followed through a
//! link (the folder `backups` itself included), the files placed with moves
//! that never replace. Before a backup is started, the free space is
//! compared with what it needs: too little refuses the step before anything
//! is written. A backup that fails part-way takes away only the folder it
//! made. The game's files are read and written only inside the boundary.
//!
//! [`restore`] takes a new backup of the files as they are first (when the
//! player wants one), then puts each file back only while it still holds
//! exactly the bytes backed up, or (without a backup) the bytes all three
//! held when read first, compared again right before every try ([`commit::replace_if`],
//! [`commit::remove_if`]); a file that changed meanwhile stops it there,
//! written over by nothing. A file that needed no change is read again
//! right before it is passed over: one that changed meanwhile stops it
//! there too. Once a file is put back, the backup restored is marked so
//! (`restored_at` in its `backup.json`); a restore that changed nothing
//! marks nothing, even when it took a backup first. Every state it can stop
//! in is a valid one, so no journal is needed: Restore runs again.
//!
//! A backup made on the installed build is put back exactly: a file it
//! didn't have is removed. One made on another build ([`restore_onto`]) puts
//! each file it holds back with its bytes, plus each setting that is new in
//! the installed build and that file lacks, with PG's value: new means in
//! PG's settings list for the installed build and not in the one for the
//! backup's build, whose setting names the backup recorded when it was made
//! ([`Meta::pg_keys`]). Composed in memory and written once; a value the
//! backup has is never changed, a setting both builds have stays absent
//! when the backup lacks it, and a file it doesn't hold is left as it is.
//! Without either list nothing is added.
//!
//! Folders `game/LauncherImport` and files `*.backup-*.ini` that earlier
//! launchers made are never read or touched.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use ncp_manifest::ut99::Arch;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;

use super::boundary::Closed;
use super::check::Index;
use super::commit;
use super::import::read::find_in;
use super::ini::IniDoc;
use super::links;
use super::preset::SettingsFile;
use super::record::BuildRecord;
use super::verified::read_here;

/// The folder of the backups in the install root.
pub const BACKUPS: &str = "backups";

/// A backup's description, written last.
pub const META_FILE: &str = "backup.json";

/// The folder of a backup that holds the copies.
const COPIES: &str = "System";

/// The schema of [`Meta`] this launcher writes and reads.
const SCHEMA: u32 = 1;

/// What a backup needs on top of its copies: its `backup.json` and room to
/// spare on the drive.
const MARGIN: u64 = 1024 * 1024;

/// The settings files of a backup, in the order they are listed and put
/// back.
pub const ORDER: [SettingsFile; 3] = [
    SettingsFile::UnrealTournament,
    SettingsFile::User,
    SettingsFile::InstaGibPlus,
];

/// The folder of the backups of the install at `root`.
#[must_use]
pub fn backups_dir(root: &Path) -> PathBuf {
    root.join(BACKUPS)
}

/// What made a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// An import, from this folder or file.
    Import {
        /// The folder or file the settings came from.
        source: String,
    },
    /// Restore PG settings of this file.
    RestorePg {
        /// The settings file put back to PG's.
        file: String,
    },
    /// A restore of the backup made at this time.
    Restore {
        /// When the backup restored was made.
        from: DateTime<Utc>,
    },
    /// Use PG's value for all, in the settings check.
    UsePgAll,
    /// A clean reinstall, of the install in use before it.
    CleanReinstall,
    /// An update or a switch to this build.
    Update {
        /// The build switched to.
        tag: String,
        /// Its architecture.
        arch: Arch,
    },
    /// Repair, when it made the game's files again.
    RepairGame,
    /// Restore previous build.
    RestorePrevious,
    /// The player clicked Back up now.
    Manual,
}

/// The build a backup was made on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// Its patch tag.
    pub tag: String,
    /// Its architecture.
    pub arch: Arch,
}

impl Build {
    /// The build `record` names.
    #[must_use]
    pub fn of(record: &BuildRecord) -> Self {
        Self {
            tag: record.tag.clone(),
            arch: record.arch,
        }
    }

    /// "64-bit" or "32-bit".
    #[must_use]
    pub fn bits(&self) -> &'static str {
        match self.arch {
            Arch::WindowsAmd64 => "64-bit",
            Arch::WindowsX86 => "32-bit",
        }
    }
}

/// One settings file in [`Meta`]: whether it was there, and its size and
/// digest when it was (`present: false` means the game had no such file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// The file's name in `System`.
    pub name: String,
    /// The game had it.
    pub present: bool,
    /// Its size in bytes (0 when absent).
    pub size_bytes: u64,
    /// SHA-256 of its bytes, lower-case hex; `None` when absent.
    pub sha256: Option<String>,
}

/// `backup.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// [`SCHEMA`].
    pub schema: u32,
    /// When it was made.
    pub at: DateTime<Utc>,
    /// The build it was made on.
    pub build: Build,
    /// What made it.
    pub reason: Reason,
    /// All three settings files, in [`ORDER`].
    pub files: Vec<FileEntry>,
    /// When it was last put back; absent when never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_at: Option<DateTime<Utc>>,
    /// The settings PG's list had for the build it was made on, names only;
    /// absent when no list was at hand then, and in backups of earlier
    /// launchers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pg_keys: Option<Keys>,
    /// The player locked it: never deleted by the launcher, not counted
    /// toward the limit. Absent when not, and in backups of earlier
    /// launchers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// The name the player gave it ([`set_name`]); duplicates are allowed.
    /// Shown only as text, never used in a path. Absent when none, and in
    /// backups of earlier launchers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The hidden id of the line of copies it belongs to: a fresh random one
    /// at every capture, or the overwritten backup's ([`overwrite`]).
    /// Absent in backups of earlier launchers, read as the folder's name
    /// ([`Backup::line`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// Its revision in its line: 0 for a new line, one more than the copy it
    /// overwrote ([`overwrite`]). The newest copy of a line is the one of the
    /// highest revision, so a clock set back never makes an overwrite older
    /// than its source; time and folder name only break a tie (backups of
    /// earlier launchers, which have none: 0).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rev: u32,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The settings of a PG settings list by name only, no values: per file
/// name, per section, its keys, each once (names compared with ASCII case
/// ignored, kept as the list spells them).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keys(std::collections::BTreeMap<String, Vec<(String, Vec<String>)>>);

impl Keys {
    /// The names of every setting `index` has.
    #[must_use]
    pub fn of(index: &Index) -> Self {
        let mut keys = Self::default();
        for known in &index.known {
            let sections = keys.0.entry(known.file.name().to_string()).or_default();
            let at = match sections
                .iter()
                .position(|(s, _)| s.eq_ignore_ascii_case(&known.section))
            {
                Some(at) => at,
                None => {
                    sections.push((known.section.clone(), Vec::new()));
                    sections.len() - 1
                }
            };
            let names = &mut sections[at].1;
            if !names.iter().any(|k| k.eq_ignore_ascii_case(&known.key)) {
                names.push(known.key.clone());
            }
        }
        keys
    }

    /// It names the setting `key` of `section` in `file`.
    #[must_use]
    pub fn has(&self, file: SettingsFile, section: &str, key: &str) -> bool {
        self.0.get(file.name()).is_some_and(|sections| {
            sections.iter().any(|(s, keys)| {
                s.eq_ignore_ascii_case(section) && keys.iter().any(|k| k.eq_ignore_ascii_case(key))
            })
        })
    }
}

/// A complete backup, its copies checked against its [`Meta`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// Its folder's name.
    pub id: String,
    /// Its description.
    pub meta: Meta,
    /// Each file's bytes, `None` for a file the game didn't have, in
    /// [`ORDER`].
    copies: Vec<(SettingsFile, Option<Vec<u8>>)>,
    /// It is the newest copy of its line ([`Self::line`], [`Self::revision`]), never
    /// by last use. Set only by [`list`]; `false` elsewhere.
    pub is_newest: bool,
    /// It is pinned: [`Self::is_newest`] and locked. Never deleted by the
    /// launcher, not counted toward the limit. Set only by [`list`]; `false`
    /// elsewhere.
    pub is_pinned: bool,
}

impl Backup {
    /// The names of the files it holds, in [`ORDER`].
    #[must_use]
    pub fn files(&self) -> Vec<&'static str> {
        self.copies
            .iter()
            .filter(|(_, bytes)| bytes.is_some())
            .map(|(file, _)| file.name())
            .collect()
    }

    /// Whether it was made on the build `installed` is: only then is it put
    /// back exactly ([`restore_onto`]).
    #[must_use]
    pub fn same_build(&self, installed: &BuildRecord) -> bool {
        self.meta.build == Build::of(installed)
    }

    /// The settings files a restore of it would remove from the game whose
    /// files are `held`, in [`ORDER`]: made on the installed build, each one
    /// the game has (an empty file too) that the backup didn't have; made on
    /// another build, none (a file it doesn't hold is left as it is).
    #[must_use]
    pub fn would_remove(&self, installed: &BuildRecord, held: &Held) -> Vec<&'static str> {
        removals(&wanted(self, self.same_build(installed), None).0, held)
    }

    /// What a restore of it onto `installed` does about the settings new in
    /// that build ([`NewSettings`]), with `pg` PG's settings list for it
    /// (`None`: not at hand): PG's values are added only when both that list
    /// and the backup's record of its own build's list are there, and
    /// [`NewSettings::Added`] then names each setting that gets one.
    #[must_use]
    pub fn new_settings(&self, installed: &BuildRecord, pg: Option<&Index>) -> NewSettings {
        wanted(self, self.same_build(installed), pg).1
    }

    /// When it was last made or put back, whichever is later: the order of
    /// the list and of what is kept.
    #[must_use]
    pub fn used(&self) -> DateTime<Utc> {
        self.meta
            .restored_at
            .map_or(self.meta.at, |r| r.max(self.meta.at))
    }

    /// The hidden id of its line of copies: [`Meta::line`], or its folder's
    /// name for a backup of an earlier launcher.
    #[must_use]
    pub fn line(&self) -> &str {
        self.meta.line.as_deref().unwrap_or(&self.id)
    }

    /// Its place in its line: by revision ([`Meta::rev`]), then creation time,
    /// then folder name. The greatest is the newest copy.
    #[must_use]
    pub fn revision(&self) -> (u32, DateTime<Utc>, &str) {
        (self.meta.rev, self.meta.at, &self.id)
    }
}

/// The settings files of the game in use as read: each one's path (as
/// spelled there, or where it would be) and its bytes, `None` when it isn't
/// there, in [`ORDER`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// (file, path in the game, bytes).
    pub files: Vec<(SettingsFile, PathBuf, Option<Vec<u8>>)>,
}

impl Held {
    /// The bytes of `file`; `None` when the game had no such file.
    #[must_use]
    pub fn bytes(&self, file: SettingsFile) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(f, _, _)| *f == file)
            .and_then(|(_, _, b)| b.as_deref())
    }

    /// The path of `file` in the game.
    #[must_use]
    pub fn path(&self, file: SettingsFile) -> Option<&Path> {
        self.files
            .iter()
            .find(|(f, _, _)| *f == file)
            .map(|(_, p, _)| p.as_path())
    }
}

/// A backup just taken: its folder's name, what it holds, and the older
/// backups deleted after it (or not, with why).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    /// Its folder's name.
    pub id: String,
    /// The files as backed up.
    pub held: Held,
    /// Older backups deleted to keep [`Plan::limit`].
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
}

/// When and how a backup is taken: its time, its folder's name (`stamp`,
/// local time as `YYYYMMDD-HHMMSS`, `stamp-2` and up when that is taken),
/// how many backups are kept after it (asked right before the old ones are
/// chosen, so a limit saved meanwhile decides), and how the free space of a
/// folder is read.
#[derive(Clone, Copy)]
pub struct Plan<'a> {
    /// When.
    pub now: DateTime<Utc>,
    /// The folder's name.
    pub stamp: &'a str,
    /// How many backups are kept once it is complete.
    pub limit: &'a dyn Fn() -> usize,
    /// The free space of the drive a folder is on; `None` when unknown.
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    /// The setting names of PG's verified settings list for the build the
    /// settings files are of, recorded in the backup ([`Meta::pg_keys`]).
    /// `None`: none recorded.
    pub keys: Option<&'a Keys>,
}

impl<'a> Plan<'a> {
    /// A plan that reads the drive's free space ([`crate::disk`]), with
    /// `keys` as [`Plan::keys`].
    #[must_use]
    pub fn new(
        now: DateTime<Utc>,
        stamp: &'a str,
        limit: &'a dyn Fn() -> usize,
        keys: Option<&'a Keys>,
    ) -> Self {
        Self {
            now,
            stamp,
            limit,
            free: &crate::disk::available_space,
            keys,
        }
    }
}

/// What a restore did about the settings that are new in the installed
/// build: in PG's settings list for it, not in the one for the build the
/// backup was made on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewSettings {
    /// The backup was made on the installed build: put back exactly.
    SameBuild,
    /// Made on another build: the keys of the new settings its files lacked
    /// that got PG's value, one per setting, in the order of PG's list (none
    /// when nothing was missing or the files already were so).
    Added(Vec<String>),
    /// Made on another build, and PG's settings list for the installed
    /// build wasn't at hand: the backup's files were put back exactly and no
    /// setting got PG's value.
    NoList,
    /// Made on another build, and the backup holds no record of PG's
    /// settings for the build it was made on ([`Meta::pg_keys`]): which
    /// settings are new can't be told, so the backup's files were put back
    /// exactly and no setting got PG's value.
    NoRecord,
}

/// What [`restore`] put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// The backup taken first, of the files as they were; `None` without.
    pub backup: Option<String>,
    /// The files put back (replaced, or placed where the game had none).
    pub restored: Vec<String>,
    /// The files removed: the backup didn't have them.
    pub removed: Vec<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// The settings files already were as the backup holds them: nothing
    /// was taken or written, the backup is only marked as used.
    pub already: bool,
    /// The settings the backup's files lacked ([`NewSettings`]).
    pub new_settings: NewSettings,
}

/// Why a backup was not taken, listed or put back. Each message is the
/// sentence the tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BackupError {
    /// A read or write failed, or a folder is a link; the sentence says
    /// which.
    #[error("{0}")]
    Io(String),
    /// Too little free space for a backup: nothing was written.
    #[error("There isn't enough free disk space for a settings backup ({} needed, {} free), so nothing was changed.", size_text(*need), size_text(*free))]
    Space {
        /// Bytes needed.
        need: u64,
        /// Bytes free.
        free: u64,
    },
    /// No complete backup of that name.
    #[error("This backup isn't complete any more, so it can't be put back.")]
    NotABackup,
    /// A file changed while it was put back: it and the files after it are
    /// as they were.
    #[error("{}", part_way(&.0.file, &.0.restored, .0.error.as_deref()))]
    PartWay(Box<PartWay>),
    /// The files the restore would remove are not the ones the player was
    /// shown: nothing was written.
    #[error("Your settings files changed since the launcher asked, so nothing was restored. Click Restore again to see what it would delete now.")]
    RemovalsChanged {
        /// The files it would remove now, in [`ORDER`].
        now: Vec<String>,
    },
    /// The backup is gone or its deletion started: nothing was changed.
    #[error("That backup isn't there any more.")]
    Gone,
    /// A name that is too long or holds a control character or a line
    /// break: nothing was changed.
    #[error("A name can have up to 40 characters.")]
    BadName,
    /// Overwrite of a backup that is not locked (or has a newer copy) any
    /// more: nothing was changed.
    #[error("That backup isn't a profile any more, so nothing was overwritten.")]
    NotPinned,
    /// Lock or Unlock of a backup that has a newer copy: nothing was changed.
    #[error("That backup has a newer copy, so it can't be locked or unlocked.")]
    OlderCopy,
}

/// Where a restore stopped ([`BackupError::PartWay`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartWay {
    /// The file that changed.
    pub file: String,
    /// The backup taken first; `None` without.
    pub backup: Option<String>,
    /// The files already put back.
    pub restored: Vec<String>,
    /// The files not put back: the one that changed, and those after it
    /// that needed a change.
    pub left: Vec<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// Why it stopped when the file did not change: the failure, in the
    /// system's words; `None` when the file changed meanwhile.
    pub error: Option<String>,
}

impl From<io::Error> for BackupError {
    fn from(e: io::Error) -> Self {
        io_error(&e)
    }
}

/// Bytes for a sentence: whole KB below 1 MB, else MB with one decimal.
fn size_text(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes < MB {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    }
}

/// The sentence of [`BackupError::PartWay`].
fn part_way(file: &str, restored: &[String], error: Option<&str>) -> String {
    let first = match error {
        None => format!(
            "{file} changed while the launcher was putting your settings back, so it was left as it is."
        ),
        Some(error) => format!("{file} couldn't be put back ({error})."),
    };
    match restored {
        [] => format!("{first} Click Restore again."),
        [one] => format!("{first} {one} is back as it was. Click Restore again."),
        _ => format!(
            "{first} {} are back as they were. Click Restore again.",
            names(restored)
        ),
    }
}

/// "A", "A and B", "A, B and C".
fn names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn io_error(e: &io::Error) -> BackupError {
    BackupError::Io(e.to_string())
}

/// A name a backup folder may have: letters, digits, `-` and `_` only.
fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A step of [`capture_with`] or [`restore_with`] about to be made, named
/// for a test that stops there.
pub(crate) type Step<'a> = dyn FnMut(&str) -> io::Result<()> + 'a;

/// The settings files of the game in use, read now through the no-follow
/// reader: a link refuses.
///
/// # Errors
///
/// [`BackupError::Io`] for a link or a read that failed.
pub fn read_now(inside: &Closed<'_>) -> Result<Held, BackupError> {
    let system = inside
        .folder("System")
        .map_err(|e| io_error(&e))?
        .into_path();
    let mut files = Vec::with_capacity(ORDER.len());
    for file in ORDER {
        files.push(read_one(&system, file)?);
    }
    Ok(Held { files })
}

/// One settings file of `system`, as [`read_now`] reads it.
fn read_one(
    system: &Path,
    file: SettingsFile,
) -> Result<(SettingsFile, PathBuf, Option<Vec<u8>>), BackupError> {
    let found = find_in(system, file.name()).map_err(|e| io_error(&e))?;
    let path = found.unwrap_or_else(|| system.join(file.name()));
    let bytes = read_here(&path).map_err(|e| io_error(&e))?;
    Ok((file, path, bytes))
}

/// Take a backup of the settings files of the game in use (see the module
/// docs), for `reason`, as `plan` says; older backups beyond
/// [`Plan::limit`] are deleted after it, never one named in `keep`.
///
/// # Errors
///
/// [`BackupError::Space`] with too little free space, before anything is
/// written; [`BackupError::Io`]: a settings file or a folder on the way is
/// a link, or a read or write failed (the folder it made is taken away).
pub fn capture(
    inside: &Closed<'_>,
    reason: Reason,
    plan: &Plan<'_>,
    keep: &[&str],
) -> Result<Taken, BackupError> {
    capture_with(inside, reason, plan, keep, &mut |_| Ok(()))
}

/// [`capture`] with `step` asked right before each write.
pub(crate) fn capture_with(
    inside: &Closed<'_>,
    reason: Reason,
    plan: &Plan<'_>,
    keep: &[&str],
    step: &mut Step<'_>,
) -> Result<Taken, BackupError> {
    let held = read_now(inside)?;
    capture_held(inside, reason, plan, keep, &[], held, None, step)
}

/// [`capture_with`] of the files as `held` holds them, read by the caller:
/// what the backup holds is exactly what the caller's later steps compare
/// against. `profile`: the line, name and revision of a pinned backup: the
/// pinned backup it overwrites ([`overwrite`]) or a new named one
/// ([`capture_profile`]); the new one gets them and is locked, in its one
/// write of `backup.json`; `None`: a fresh line, revision 0, no name, not
/// locked. Its retention pass never deletes one of `keep` nor of
/// `uncounted`, and leaves those of `uncounted` out of the count.
#[allow(clippy::too_many_arguments)]
fn capture_held(
    inside: &Closed<'_>,
    reason: Reason,
    plan: &Plan<'_>,
    keep: &[&str],
    uncounted: &[&str],
    held: Held,
    profile: Option<(&str, Option<&str>, u32)>,
    step: &mut Step<'_>,
) -> Result<Taken, BackupError> {
    let record = match inside.record() {
        Some(record) => record.clone(),
        None => BuildRecord::load(&inside.game()).map_err(|e| io_error(&e))?,
    };
    let base = backups_dir(inside.root());
    let here = links::plain_folder(&base).map_err(|_| refused_base(&base))?;
    let copies: u64 = held
        .files
        .iter()
        .filter_map(|(_, _, b)| b.as_ref().map(|b| b.len() as u64))
        .sum();
    let need = copies + MARGIN;
    if let Some(free) = (plan.free)(inside.root()) {
        if free < need {
            return Err(BackupError::Space { need, free });
        }
    }
    let meta = Meta {
        schema: SCHEMA,
        at: plan.now,
        build: Build::of(&record),
        reason,
        restored_at: None,
        pg_keys: plan.keys.cloned(),
        locked: profile.is_some(),
        name: profile.and_then(|(_, name, _)| name.map(str::to_string)),
        line: Some(profile.map_or_else(fresh_line, |(line, _, _)| line.to_string())),
        rev: profile.map_or(0, |(_, _, rev)| rev),
        files: held
            .files
            .iter()
            .map(|(file, _, bytes)| FileEntry {
                name: file.name().to_string(),
                present: bytes.is_some(),
                size_bytes: bytes.as_ref().map_or(0, |b| b.len() as u64),
                sha256: bytes.as_deref().map(hex_digest),
            })
            .collect(),
    };
    let json = serde_json::to_vec_pretty(&meta).map_err(|e| BackupError::Io(e.to_string()))?;

    if !here {
        step("folder")?;
        fs::create_dir(&base).map_err(|e| io_error(&e))?;
    }
    let mut id = None;
    for n in 1u32..10_000 {
        let name = if n == 1 {
            plan.stamp.to_string()
        } else {
            format!("{}-{n}", plan.stamp)
        };
        let dir = inside
            .in_root(&format!("{BACKUPS}/{name}"))
            .map_err(|e| io_error(&e))?
            .into_path();
        step("folder")?;
        match fs::create_dir(&dir) {
            Ok(()) => {
                id = Some(name);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error(&e)),
        }
    }
    let id = id.ok_or_else(|| BackupError::Io("too many backups in one second".into()))?;
    // Everything this backup writes, for taking it away again on a failure.
    let mut made: Vec<PathBuf> = Vec::new();
    let written = fill(inside, &id, &held, &json, &mut made, step);
    if let Err(e) = written {
        take_away(&base.join(&id), &made);
        return Err(e);
    }
    // Only a backup that is complete as written, read back, lets a caller
    // change the files it holds.
    if load(inside.root(), &id).is_none_or(|done| done.meta != meta) {
        tracing::warn!(backup = %id, "a settings backup didn't match what was written");
        take_away(&base.join(&id), &made);
        return Err(BackupError::Io(
            "The settings backup wasn't complete when the launcher checked it, so nothing was changed. Try again."
                .into(),
        ));
    }
    let (pruned, notes) = prune(
        inside.root(),
        plan.limit,
        &[&[id.as_str()], keep].concat(),
        uncounted,
        step,
    );
    Ok(Taken {
        id,
        held,
        pruned,
        notes,
    })
}

/// The copies and then `backup.json` of the backup `id`, each written whole
/// and moved into place with a move that never replaces; every path made is
/// added to `made`.
fn fill(
    inside: &Closed<'_>,
    id: &str,
    held: &Held,
    json: &[u8],
    made: &mut Vec<PathBuf>,
    step: &mut Step<'_>,
) -> Result<(), BackupError> {
    let copies = inside
        .in_root(&format!("{BACKUPS}/{id}/{COPIES}"))
        .map_err(|e| io_error(&e))?
        .into_path();
    step("folder")?;
    fs::create_dir(&copies).map_err(|e| io_error(&e))?;
    made.push(copies);
    for (file, _, bytes) in &held.files {
        if let Some(bytes) = bytes {
            step(&format!("copy {}", file.name()))?;
            let at = place_in_root(
                inside,
                &format!("{BACKUPS}/{id}/{COPIES}/{}", file.name()),
                bytes,
            )?;
            made.push(at);
        }
    }
    step("record")?;
    let meta = place_in_root(inside, &format!("{BACKUPS}/{id}/{META_FILE}"), json)?;
    made.push(meta);
    Ok(())
}

/// Take away the incomplete backup folder `dir` this launcher made: the
/// files in `made` (last first), then the folders, never recursively, so
/// nothing else is deleted.
fn take_away(dir: &Path, made: &[PathBuf]) {
    for path in made.iter().rev() {
        let gone = if path.is_dir() {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        };
        if let Err(e) = gone {
            tracing::warn!(path = %path.display(), error = %e, "an incomplete backup couldn't be taken away");
        }
    }
    if let Err(e) = fs::remove_dir(dir) {
        tracing::warn!(path = %dir.display(), error = %e, "an incomplete backup folder couldn't be taken away");
    }
}

/// The refusal for a `backups` that is a link or not a folder.
fn refused_base(base: &Path) -> BackupError {
    BackupError::Io(format!(
        "{} is not a plain folder, so the launcher doesn't use it for your backups. Put a plain folder there.",
        base.display()
    ))
}

/// Put `bytes` at `relative` in the install root: written whole to a
/// temporary file beside it, flushed, and moved there with a move that never
/// replaces. Returns where.
fn place_in_root(
    inside: &Closed<'_>,
    relative: &str,
    bytes: &[u8],
) -> Result<PathBuf, BackupError> {
    let dest = inside.in_root(relative).map_err(|e| io_error(&e))?;
    let dir = dest.path().parent().unwrap_or(inside.root());
    let mut tmp = NamedTempFile::new_in(dir).map_err(|e| io_error(&e))?;
    tmp.write_all(bytes).map_err(|e| io_error(&e))?;
    let tmp = commit::finish(tmp).map_err(|e| io_error(&e))?;
    commit::persist_new(tmp, dest.path()).map_err(|e| io_error(&e))?;
    Ok(dest.into_path())
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The name a backup's folder gets once its deletion starts.
const REMOVING: &str = ".removing";

/// The launcher's record of the backups whose deletion started, directly
/// under `backups`: each one's id and the identity of its folder
/// ([`crate::ut99::switch::readable_identity`]), written before the folder
/// is renamed to `<id>.removing`. Only a folder of that name the record
/// names, with that identity, is ever emptied and deleted: a folder that
/// merely has the name, or another folder put in its place, is not. Its
/// name is not a backup's, so it is never listed or counted.
pub const RETIRING_FILE: &str = "removing.json";

/// One backup whose deletion started ([`RETIRING_FILE`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Retiring {
    /// Its id.
    id: String,
    /// The identity of its folder, kept by the rename.
    identity: String,
}

/// [`RETIRING_FILE`].
#[derive(Debug, Default, Serialize, Deserialize)]
struct RetiringRecord {
    /// The backups whose deletion started.
    entries: Vec<Retiring>,
}

/// The entries of [`RETIRING_FILE`] in `base`: none when there is no such
/// file.
///
/// # Errors
///
/// A link or anything but a file there, or a file that can't be read or
/// isn't the launcher's.
fn read_retiring(base: &Path) -> io::Result<Vec<Retiring>> {
    let path = base.join(RETIRING_FILE);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(io::Error::other("it is not a plain file"))
        }
        Ok(_) => {}
    }
    let bytes = read_here(&path)?.ok_or_else(|| io::Error::other("it went"))?;
    let record: RetiringRecord = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    Ok(record.entries)
}

/// Write `entries` as [`RETIRING_FILE`] in `base`: whole to a temporary
/// file beside it, synced, and moved over the old one in one step; with no
/// entry, the file is deleted.
fn write_retiring(base: &Path, entries: &[Retiring]) -> io::Result<()> {
    let path = base.join(RETIRING_FILE);
    if entries.is_empty() {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            done => done,
        };
    }
    let json = serde_json::to_vec_pretty(&RetiringRecord {
        entries: entries.to_vec(),
    })
    .map_err(io::Error::other)?;
    let mut tmp = NamedTempFile::new_in(base)?;
    tmp.write_all(&json)?;
    commit::persist_over(commit::finish(tmp)?, &path)
}

/// Delete the backups of `root` beyond the `limit()` most recently used,
/// oldest first, never one of `keep` or `uncounted` nor a pinned one;
/// pinned ones and those of `uncounted` are not counted. The newest copy of
/// a line ([`Backup::revision`]) is never deleted while
/// an older copy of it is there: its oldest copy goes in its place, however
/// recently used, so a line loses its newest copy only as its last one.
/// `limit()` is asked again before
/// every single deletion, so a number saved while this runs decides the
/// deletions that are still to come; deletions an earlier prune started
/// are finished first ([`finish_recorded`]). Returns the ones deleted and a
/// sentence for each one that couldn't be. `step` is asked before each
/// change.
fn prune(
    root: &Path,
    limit: &dyn Fn() -> usize,
    keep: &[&str],
    uncounted: &[&str],
    step: &mut Step<'_>,
) -> (Vec<String>, Vec<String>) {
    let base = backups_dir(root);
    let listed: Vec<Backup> = match list(root) {
        Ok(all) => all,
        Err(e) => {
            tracing::warn!(error = %e, "old backups not looked at");
            return (Vec::new(), Vec::new());
        }
    };
    let keep = [keep, uncounted].concat();
    let keep = keep.as_slice();
    let all: Vec<&Backup> = listed
        .iter()
        .filter(|b| !b.is_pinned && !uncounted.contains(&b.id.as_str()))
        .collect();
    if !base.exists() {
        return (Vec::new(), Vec::new());
    }
    let mut notes = Vec::new();
    let mut record = match read_retiring(&base) {
        Ok(record) => record,
        Err(e) => {
            tracing::warn!(error = %e, "the record of old backups being deleted can't be read");
            notes.push(format!(
                "The launcher's list of old backups it is deleting ({}) can't be read ({e}), so no old backup was deleted.",
                base.join(RETIRING_FILE).display()
            ));
            return (Vec::new(), notes);
        }
    };
    finish_recorded(root, &mut record, &mut notes, step);
    let mut pruned = Vec::new();
    // Gone (or tried) this pass, and each newest copy spared for an older
    // one, with the id of that older one: the slot of that id, when it comes,
    // takes that spared copy and no other.
    let mut done: Vec<&str> = Vec::new();
    let mut spared: Vec<(&str, &Backup)> = Vec::new();
    for (at, slot) in all.iter().enumerate().rev() {
        if at < limit() {
            break;
        }
        if keep.contains(&slot.id.as_str()) {
            continue;
        }
        let candidate = if done.contains(&slot.id.as_str()) {
            match spared.iter().position(|(gone, _)| *gone == slot.id) {
                Some(pair) => spared.swap_remove(pair).1,
                None => continue,
            }
        } else {
            *slot
        };
        let Some(old) = in_place_of(&listed, candidate, keep, &pruned) else {
            continue;
        };
        if old.id != candidate.id {
            spared.push((&old.id, candidate));
        }
        done.push(&old.id);
        match delete(root, &old.id, &mut record, step) {
            Ok(true) => pruned.push(old.id.clone()),
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(backup = %old.id, error = %e, "an old backup couldn't be deleted");
                notes.push(not_deleted(&old.id, &e));
            }
        }
    }
    (pruned, notes)
}

/// What a prune deletes for `candidate` among the backups `listed`, those
/// in `gone` deleted already: `candidate` itself, unless it is the newest copy of its
/// line ([`Backup::revision`]) with an older copy still there; then the oldest such
/// copy, or nothing when every one is in `keep`.
fn in_place_of<'a>(
    listed: &'a [Backup],
    candidate: &'a Backup,
    keep: &[&str],
    gone: &[String],
) -> Option<&'a Backup> {
    let older: Vec<&Backup> = listed
        .iter()
        .filter(|b| {
            b.line() == candidate.line()
                && !gone.contains(&b.id)
                && b.revision() < candidate.revision()
        })
        .collect();
    let newer = listed.iter().any(|b| {
        b.line() == candidate.line() && !gone.contains(&b.id) && b.revision() > candidate.revision()
    });
    if newer || older.is_empty() {
        return Some(candidate);
    }
    older
        .into_iter()
        .filter(|b| !keep.contains(&b.id.as_str()))
        .min_by_key(|b| b.revision())
}

/// What is at `dir` right now: `Ok(None)` when it is certainly gone, the
/// identity of the folder there, or an error when that can't be told.
fn look_up(dir: &Path) -> io::Result<Option<String>> {
    #[cfg(test)]
    if LOOKUP_FAILS.with(std::cell::Cell::get) {
        return Err(io::Error::other("it can't be looked at right now"));
    }
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    crate::ut99::switch::readable_identity(dir)
        .map(Some)
        .ok_or_else(|| io::Error::other("its folder can't be identified"))
}

#[cfg(test)]
thread_local! {
    /// Tests: every [`look_up`] fails.
    static LOOKUP_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Finish each deletion `record` names: its `<id>.removing` folder is
/// emptied and deleted only while its identity is the one recorded. An
/// entry whose folder is certainly gone, or was never renamed (stopped
/// between the record and the rename: the backup is still complete at its
/// own name, and a later prune retires it again if it is still beyond the
/// limit), is cleared. A folder of that name with another identity is left
/// as it is, with a note, and its entry cleared. An entry whose folder
/// can't be looked at stays, with a note: the next prune tries again.
fn finish_recorded(
    root: &Path,
    record: &mut Vec<Retiring>,
    notes: &mut Vec<String>,
    step: &mut Step<'_>,
) {
    let base = backups_dir(root);
    let before = record.clone();
    record.retain(|entry| {
        let dir = base.join(format!("{}{REMOVING}", entry.id));
        match look_up(&dir) {
            Ok(None) => return false,
            Ok(Some(found)) if found != entry.identity => {
                tracing::warn!(path = %dir.display(), "a folder named as an old backup being deleted is another one");
                notes.push(format!(
                    "{} isn't the folder the launcher started deleting, so it was left as it is.",
                    dir.display()
                ));
                return false;
            }
            Ok(Some(_)) => {}
            Err(e) => {
                tracing::warn!(backup = %entry.id, error = %e, "an old backup being deleted can't be looked at");
                notes.push(not_deleted(&entry.id, &e));
                return true;
            }
        }
        match finish_removal(root, &entry.id, &entry.identity, step) {
            Ok(()) => false,
            Err(e) => {
                tracing::warn!(backup = %entry.id, error = %e, "an old backup couldn't be deleted");
                notes.push(not_deleted(&entry.id, &e));
                true
            }
        }
    });
    if *record != before {
        if let Err(e) = step("unrecord").and_then(|()| write_retiring(&base, record)) {
            tracing::warn!(error = %e, "the record of old backups being deleted couldn't be written");
        }
    }
}

/// The note for a backup whose deletion failed: it stays listed, or its
/// rest is deleted by the next prune.
fn not_deleted(id: &str, e: &io::Error) -> String {
    format!("An old backup ({id}) couldn't be deleted: {e}. The launcher tries again after the next backup.")
}

/// What is left of the backup `id` whose deletion started: the copies still
/// there, each matching the `backup.json` still there, in a plain folder
/// with nothing else; an empty folder is what the last step leaves. `None`
/// for anything else, which is then never touched. Asked only for a folder
/// [`RETIRING_FILE`] names with its identity.
fn leftover(root: &Path, id: &str) -> Option<Vec<&'static str>> {
    let dir = backups_dir(root).join(format!("{id}{REMOVING}"));
    if !links::plain_folder(&dir).ok()? {
        return None;
    }
    let top = entries(&dir)?;
    if top.is_empty() {
        return Some(Vec::new());
    }
    if !top.iter().all(|n| n == COPIES || n == META_FILE) || !top.iter().any(|n| n == META_FILE) {
        return None;
    }
    let meta: Meta = serde_json::from_slice(&read_here(&dir.join(META_FILE)).ok()??).ok()?;
    if meta.schema != SCHEMA || meta.files.len() != ORDER.len() {
        return None;
    }
    if !top.iter().any(|n| n == COPIES) {
        return Some(Vec::new());
    }
    let copies = dir.join(COPIES);
    if !links::plain_folder(&copies).ok()? {
        return None;
    }
    let there = entries(&copies)?;
    let mut left = Vec::new();
    for (file, entry) in ORDER.into_iter().zip(&meta.files) {
        if entry.name != file.name() {
            return None;
        }
        if !there.iter().any(|n| n == file.name()) {
            continue;
        }
        let bytes = read_here(&copies.join(file.name())).ok()??;
        if !entry.present || entry.sha256.as_deref() != Some(hex_digest(&bytes).as_str()) {
            return None;
        }
        left.push(file.name());
    }
    (there.len() == left.len()).then_some(left)
}

/// Delete the backup `id` of `root`, looked at again right before: only a
/// complete backup ([`load`]) whose folder's identity can be read, and
/// that is not locked (read again right before the record is written), is
/// recorded in `record` ([`RETIRING_FILE`], written first), renamed to
/// `<id>.removing` (never over anything there) and emptied
/// ([`finish_removal`]); its entry is cleared once the folder is gone.
/// `Ok(false)`: locked, left as it is.
fn delete(
    root: &Path,
    id: &str,
    record: &mut Vec<Retiring>,
    step: &mut Step<'_>,
) -> io::Result<bool> {
    load(root, id).ok_or_else(|| io::Error::other("it changed"))?;
    let base = backups_dir(root);
    let from = base.join(id);
    let to = base.join(format!("{id}{REMOVING}"));
    if fs::symlink_metadata(&to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is in the way", to.display()),
        ));
    }
    let identity = crate::ut99::switch::readable_identity(&from)
        .ok_or_else(|| io::Error::other("its folder can't be identified"))?;
    step(&format!("record {id}"))?;
    // A lock taken since the candidates were chosen keeps the backup.
    if list(root)
        .map_err(|e| io::Error::other(e.to_string()))?
        .iter()
        .any(|b| b.id == id && b.is_pinned)
    {
        return Ok(false);
    }
    record.retain(|e| e.id != id);
    record.push(Retiring {
        id: id.to_string(),
        identity: identity.clone(),
    });
    write_retiring(&base, record)?;
    step(&format!("retire {id}"))?;
    if let Err(e) = retire(&from, &to, &identity) {
        match look_up(&to) {
            // Moved after all: finished below.
            Ok(Some(found)) if found == identity => {}
            // Certainly not moved: the entry goes, the folders stay as they are.
            Ok(_) => {
                record.retain(|e| e.id != id);
                if let Err(w) = write_retiring(&base, record) {
                    tracing::warn!(error = %w, "the record of old backups being deleted couldn't be written");
                }
                return Err(e);
            }
            // Can't be told: the entry stays for the next prune.
            Err(_) => return Err(e),
        }
    }
    finish_removal(root, id, &identity, step)?;
    record.retain(|e| e.id != id);
    step(&format!("unrecord {id}"))?;
    write_retiring(&base, record).map(|()| true)
}

/// Move the backup folder `from` to its retirement name `to` with a move
/// that never replaces or merges into anything there, its identity read
/// again right before each try: a folder put in its place since the record
/// was written is not moved.
fn retire(from: &Path, to: &Path, identity: &str) -> io::Result<()> {
    let moved = commit::retrying(|| {
        if crate::ut99::switch::readable_identity(from).as_deref() != Some(identity) {
            return Err(io::Error::other(format!(
                "{} isn't the folder the launcher started deleting",
                from.display()
            )));
        }
        crate::ut99::no_replace::move_to_free_name(from, to)
    })?;
    if moved {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is in the way", to.display()),
        ))
    }
}

/// Delete what is left of the backup `id` ([`leftover`]): its copies, then
/// `System`, then `backup.json`, then the folder. Right before, the folder
/// at its retirement name must have the recorded `identity` and still match
/// its `backup.json`; otherwise nothing in it is deleted.
fn finish_removal(root: &Path, id: &str, identity: &str, step: &mut Step<'_>) -> io::Result<()> {
    let dir = backups_dir(root).join(format!("{id}{REMOVING}"));
    step(&format!("check {id}"))?;
    if crate::ut99::switch::readable_identity(&dir).as_deref() != Some(identity) {
        return Err(io::Error::other(format!(
            "{} isn't the folder the launcher started deleting",
            dir.display()
        )));
    }
    let left = leftover(root, id).ok_or_else(|| io::Error::other("it changed"))?;
    for name in left {
        step(&format!("delete {id} {name}"))?;
        fs::remove_file(dir.join(COPIES).join(name))?;
    }
    if dir.join(COPIES).exists() {
        step(&format!("delete {id} {COPIES}"))?;
        fs::remove_dir(dir.join(COPIES))?;
    }
    if dir.join(META_FILE).exists() {
        step(&format!("delete {id} {META_FILE}"))?;
        fs::remove_file(dir.join(META_FILE))?;
    }
    step(&format!("delete {id}"))?;
    fs::remove_dir(&dir)
}
/// Every complete backup of the install at `root`, newest first. Reads
/// only; a folder that is not a complete backup is passed over.
///
/// # Errors
///
/// [`BackupError::Io`] when `backups` is a link, a file, or can't be read.
pub fn list(root: &Path) -> Result<Vec<Backup>, BackupError> {
    let base = backups_dir(root);
    let here = links::plain_folder(&base).map_err(|_| refused_base(&base))?;
    if !here {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(&base).map_err(|e| io_error(&e))? {
        let entry = entry.map_err(|e| io_error(&e))?;
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(backup) = load(root, &id) {
            found.push(backup);
        }
    }
    found.sort_by(|a, b| {
        (b.used(), b.meta.restored_at.is_some(), &b.id).cmp(&(
            a.used(),
            a.meta.restored_at.is_some(),
            &a.id,
        ))
    });
    // Per line, its newest copy (highest revision; creation time, then the
    // folder name break a tie), never by last use, is pinned when locked.
    let mut newest: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (at, b) in found.iter().enumerate() {
        let key = b.revision();
        newest
            .entry(b.line().to_string())
            .and_modify(|best| {
                if key > found[*best].revision() {
                    *best = at;
                }
            })
            .or_insert(at);
    }
    for at in newest.into_values() {
        let b = &mut found[at];
        b.is_newest = true;
        b.is_pinned = b.meta.locked;
    }
    Ok(found)
}

/// The names in the folder `dir`, or `None` when it can't be read.
fn entries(dir: &Path) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        names.push(entry.ok()?.file_name().to_str()?.to_string());
    }
    names.sort();
    Some(names)
}

/// The complete backup `id` of the install at `root`: a plain folder that
/// holds exactly `backup.json` (readable, of [`SCHEMA`], naming the three
/// files) and `System` with exactly the files it names, each matching it,
/// no link anywhere; `None` for anything else.
fn load(root: &Path, id: &str) -> Option<Backup> {
    if !plain_id(id) {
        return None;
    }
    let base = backups_dir(root);
    let dir = base.join(id);
    let copies = dir.join(COPIES);
    if !links::plain_folder(&base).ok()?
        || !links::plain_folder(&dir).ok()?
        || !links::plain_folder(&copies).ok()?
    {
        return None;
    }
    let mut expected_top = vec![COPIES.to_string(), META_FILE.to_string()];
    expected_top.sort();
    if entries(&dir)? != expected_top {
        return None;
    }
    let meta: Meta = serde_json::from_slice(&read_here(&dir.join(META_FILE)).ok()??).ok()?;
    if meta.schema != SCHEMA || meta.files.len() != ORDER.len() {
        return None;
    }
    let mut named = Vec::new();
    let mut copies_read = Vec::with_capacity(ORDER.len());
    for (file, entry) in ORDER.into_iter().zip(&meta.files) {
        if entry.name != file.name() {
            return None;
        }
        let bytes = read_here(&copies.join(file.name())).ok()?;
        let matches = match &bytes {
            Some(b) => {
                entry.present
                    && entry.size_bytes == b.len() as u64
                    && entry.sha256.as_deref() == Some(hex_digest(b).as_str())
            }
            // Absent says so in every field: no size, no digest.
            None => !entry.present && entry.size_bytes == 0 && entry.sha256.is_none(),
        };
        if !matches {
            return None;
        }
        if bytes.is_some() {
            named.push(file.name().to_string());
        }
        copies_read.push((file, bytes));
    }
    named.sort();
    if entries(&copies)? != named {
        return None;
    }
    Some(Backup {
        id: id.to_string(),
        meta,
        copies: copies_read,
        is_newest: false,
        is_pinned: false,
    })
}

/// The most characters a backup's name has, after trimming.
pub const NAME_CHARS: usize = 40;

/// The name `name` saves: trimmed; `None` (no name) when absent, empty or
/// only white space.
///
/// # Errors
///
/// [`BackupError::BadName`]: more than [`NAME_CHARS`] characters, or a
/// control character or line break in it.
pub fn valid_name(name: Option<&str>) -> Result<Option<String>, BackupError> {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if name.chars().count() > NAME_CHARS || name.chars().any(breaks) {
        return Err(BackupError::BadName);
    }
    Ok(Some(name.to_string()))
}

/// Lock (`locked`) or unlock the complete backup `id` of the install at
/// `root` ([`Meta::locked`]), as [`update_meta_with`] writes it; only the
/// newest copy of its line ([`Backup::line`], [`Backup::revision`]): a lock on an
/// older copy would pin nothing. Unlock also unlocks every older copy of
/// the line, oldest first, before the newest.
///
/// # Errors
///
/// [`BackupError::OlderCopy`] for an older copy; otherwise as
/// [`update_meta_with`].
pub fn set_locked(root: &Path, id: &str, locked: bool) -> Result<(), BackupError> {
    set_locked_with(root, id, locked, &mut |from, to| fs::rename(from, to))
}

/// [`set_locked`] with each try of the move made by `rename`. Tests fail a
/// try here.
pub(crate) fn set_locked_with(
    root: &Path,
    id: &str,
    locked: bool,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), BackupError> {
    let (one, all) = listed_one(root, id)?;
    let mut older: Vec<&Backup> = all
        .iter()
        .filter(|o| o.line() == one.line() && o.id != one.id)
        .collect();
    if older.iter().any(|o| o.revision() > one.revision()) {
        return Err(BackupError::OlderCopy);
    }
    let set = |locked: bool| {
        move |meta: &Meta| Meta {
            locked,
            ..meta.clone()
        }
    };
    // Unlock: every older copy first, the newest last, so no older copy is
    // left locked to be pinned once the newest is gone, and a stop part-way
    // leaves the newest still pinned.
    if !locked {
        older.retain(|o| o.meta.locked);
        older.sort_by(|a, b| a.revision().cmp(&b.revision()));
        for o in older {
            update_meta_with(root, &o.id, &set(false), rename)?;
        }
    }
    update_meta_with(root, id, &set(locked), rename)
}

/// Name the complete backup `id` of the install at `root` ([`Meta::name`],
/// checked by [`valid_name`] before anything is read); `None` or an empty
/// name takes the name away. A name doesn't lock. Written as
/// [`update_meta_with`] writes.
///
/// # Errors
///
/// [`BackupError::BadName`] before anything is read or written; otherwise
/// as [`update_meta_with`].
pub fn set_name(root: &Path, id: &str, name: Option<&str>) -> Result<(), BackupError> {
    let name = valid_name(name)?;
    update_meta_with(
        root,
        id,
        &|meta| Meta {
            name: name.clone(),
            ..meta.clone()
        },
        &mut |from, to| fs::rename(from, to),
    )
}

/// A fresh, random line id ([`Meta::line`]): hidden, never shown.
fn fresh_line() -> String {
    use std::hash::BuildHasher;
    let mut h = Sha256::new();
    for n in 0u8..4 {
        h.update(
            std::collections::hash_map::RandomState::new()
                .hash_one(n)
                .to_le_bytes(),
        );
    }
    h.update(Utc::now().to_rfc3339().as_bytes());
    h.update(std::process::id().to_le_bytes());
    h.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The backup `id` of `root` as listed, after [`lockable`] (gone or being
/// deleted: [`BackupError::Gone`]), with every backup listed.
fn listed_one(root: &Path, id: &str) -> Result<(Backup, Vec<Backup>), BackupError> {
    lockable(root, id)?;
    let all = list(root)?;
    let one = all
        .iter()
        .find(|b| b.id == id)
        .cloned()
        .ok_or(BackupError::Gone)?;
    Ok((one, all))
}

/// Save the settings files of the game in use as a new named, pinned
/// backup: a fresh line, revision 0, the name `name` (checked by
/// [`valid_name`]; a blank one is refused) and locked, all in the one
/// write of its `backup.json`, as [`capture`] writes it. Never an
/// unlocked or unnamed copy first; being pinned, it is not counted toward
/// the limit, so it makes the retention pass delete nothing it wouldn't
/// have deleted anyway.
///
/// # Errors
///
/// [`BackupError::BadName`] before anything is read or written; otherwise
/// as [`capture`].
pub fn capture_profile(
    inside: &Closed<'_>,
    plan: &Plan<'_>,
    name: &str,
) -> Result<Taken, BackupError> {
    capture_profile_with(inside, plan, name, &mut |_| Ok(()))
}

/// [`capture_profile`] with `step` asked right before each write.
pub(crate) fn capture_profile_with(
    inside: &Closed<'_>,
    plan: &Plan<'_>,
    name: &str,
    step: &mut Step<'_>,
) -> Result<Taken, BackupError> {
    let name = valid_name(Some(name))?.ok_or(BackupError::BadName)?;
    let held = read_now(inside)?;
    let line = fresh_line();
    capture_held(
        inside,
        Reason::Manual,
        plan,
        &[],
        &[],
        held,
        Some((&line, Some(&name), 0)),
        step,
    )
}

/// Overwrite the pinned backup `id` ([`Backup::is_pinned`]) with the
/// settings files of the game in use: a backup of its line with its name,
/// locked, all in the one write of its `backup.json`, so it is the pinned
/// copy from then on; until then `id` is. The copy replaced is an ordinary
/// backup from then on: kept by this backup's own retention pass and not
/// counted there, counted from the next one.
///
/// # Errors
///
/// [`BackupError::Gone`] or [`BackupError::NotPinned`] before anything is
/// written; otherwise as [`capture`].
pub fn overwrite(inside: &Closed<'_>, plan: &Plan<'_>, id: &str) -> Result<Taken, BackupError> {
    overwrite_with(inside, plan, id, &mut |_| Ok(()))
}

/// [`overwrite`] with `step` asked right before each write.
pub(crate) fn overwrite_with(
    inside: &Closed<'_>,
    plan: &Plan<'_>,
    id: &str,
    step: &mut Step<'_>,
) -> Result<Taken, BackupError> {
    let (old, _) = listed_one(inside.root(), id)?;
    if !old.is_pinned {
        return Err(BackupError::NotPinned);
    }
    let rev = old.meta.rev.checked_add(1).ok_or_else(|| {
        BackupError::Io(
            "This backup was overwritten too many times. Lock a new backup instead.".into(),
        )
    })?;
    let held = read_now(inside)?;
    let taken = capture_held(
        inside,
        Reason::Manual,
        plan,
        &[],
        &[id],
        held,
        Some((old.line(), old.meta.name.as_deref(), rev)),
        step,
    )?;
    // The copy replaced keeps no lock: once the new one is gone it must not
    // be pinned again. Best effort: the retention pass never deletes the
    // newest copy of a line before its older ones.
    let unlocked = step(&format!("unlock {id}"))
        .map_err(|e| io_error(&e))
        .and_then(|()| {
            update_meta_with(
                inside.root(),
                id,
                &|meta| Meta {
                    locked: false,
                    ..meta.clone()
                },
                &mut |from, to| fs::rename(from, to),
            )
        });
    if let Err(e) = unlocked {
        tracing::warn!(backup = %id, error = %e, "an overwritten backup couldn't be unlocked");
    }
    Ok(taken)
}

/// Rewrite `backup.json` of the complete backup `id` of `root` as `change`
/// makes it of the one read: written whole beside the folder
/// `backups/<id>` (never inside it, so the backup stays complete
/// throughout), synced, and moved over the old one in one step. Right
/// before every try of that move, the first and each one after a transient
/// lock ([`commit::retrying`]), the folder must still be the one read, a
/// complete backup with the `backup.json` bytes read, whose deletion has
/// not started. The copies are never changed. Nothing to change: nothing is
/// written.
///
/// # Errors
///
/// [`BackupError::Gone`] when its folder is gone, another one, or its
/// deletion started; [`BackupError::NotABackup`] for a folder that is not a
/// complete backup or whose `backup.json` changed; [`BackupError::Io`] when
/// `backups` is a link or not a folder, or a read or write failed. Nothing
/// is changed on any error.
fn update_meta_with(
    root: &Path,
    id: &str,
    change: &dyn Fn(&Meta) -> Meta,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), BackupError> {
    let base = backups_dir(root);
    let dir = base.join(id);
    let identity = crate::ut99::switch::readable_identity(&dir);
    let source = lockable(root, id)?;
    let identity = identity.ok_or(BackupError::Gone)?;
    let read = read_here(&dir.join(META_FILE))
        .map_err(|e| io_error(&e))?
        .ok_or(BackupError::Gone)?;
    let meta = change(&source.meta);
    if meta == source.meta {
        return Ok(());
    }
    let json = serde_json::to_vec_pretty(&meta).map_err(|e| BackupError::Io(e.to_string()))?;
    let mut tmp = NamedTempFile::new_in(&base).map_err(|e| io_error(&e))?;
    tmp.write_all(&json).map_err(|e| io_error(&e))?;
    let tmp = commit::finish(tmp).map_err(|e| io_error(&e))?;
    let target = dir.join(META_FILE);
    let mut refused = None;
    let moved = commit::retrying(|| {
        if let Err(e) = still_lockable(root, id, &identity, &source, &read) {
            refused = Some(e);
            return Err(io::Error::other("refused"));
        }
        rename(&tmp, &target)
    });
    if let Some(e) = refused {
        return Err(e);
    }
    // Once moved the temporary file is gone from its name; only a failed
    // one is deleted (on drop).
    moved.map(|()| {
        let _ = tmp.keep();
    })?;
    Ok(())
}

/// `Ok` while the backup `id` of `root` is still the folder of `identity`,
/// [`lockable`], the backup `source` with `backup.json` holding exactly
/// `read`.
fn still_lockable(
    root: &Path,
    id: &str,
    identity: &str,
    source: &Backup,
    read: &[u8],
) -> Result<(), BackupError> {
    if lockable(root, id)? != *source {
        return Err(BackupError::NotABackup);
    }
    let dir = backups_dir(root).join(id);
    if crate::ut99::switch::readable_identity(&dir).as_deref() != Some(identity) {
        return Err(BackupError::Gone);
    }
    if read_here(&dir.join(META_FILE)).ok().flatten().as_deref() != Some(read) {
        return Err(BackupError::NotABackup);
    }
    Ok(())
}

/// The complete backup `id` of `root` whose deletion has not started.
fn lockable(root: &Path, id: &str) -> Result<Backup, BackupError> {
    let base = backups_dir(root);
    if !links::plain_folder(&base).map_err(|_| refused_base(&base))? {
        return Err(BackupError::Gone);
    }
    if !plain_id(id) {
        return Err(BackupError::NotABackup);
    }
    let retiring = read_retiring(&base).map_err(|e| {
        BackupError::Io(format!(
            "The launcher's list of old backups it is deleting ({}) can't be read ({e}), so nothing was changed.",
            base.join(RETIRING_FILE).display()
        ))
    })?;
    if retiring.iter().any(|e| e.id == id) {
        return Err(BackupError::Gone);
    }
    match load(root, id) {
        Some(backup) => Ok(backup),
        None => match fs::symlink_metadata(base.join(id)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(BackupError::Gone),
            _ => Err(BackupError::NotABackup),
        },
    }
}

/// Put the settings files of the game in use back as the backup `id` holds
/// them, without PG's settings list ([`restore_onto`]).
///
/// # Errors
///
/// As [`restore_onto`].
pub fn restore(
    inside: &Closed<'_>,
    id: &str,
    now: DateTime<Utc>,
    limit: &dyn Fn() -> usize,
    plan: Option<&Plan<'_>>,
) -> Result<Restored, BackupError> {
    restore_with(inside, id, now, limit, plan, &mut |_| Ok(()))
}

/// [`restore`] with `step` asked right before each write.
pub(crate) fn restore_with(
    inside: &Closed<'_>,
    id: &str,
    now: DateTime<Utc>,
    limit: &dyn Fn() -> usize,
    plan: Option<&Plan<'_>>,
    step: &mut Step<'_>,
) -> Result<Restored, BackupError> {
    restore_onto_with(
        inside,
        id,
        now,
        limit,
        plan,
        None,
        None,
        &mut |_| Ok(()),
        step,
    )
}

/// Put the settings files of the game in use back as the backup `id` holds
/// them (see the module docs): with `plan`, a new backup of them as they
/// are is taken first (reason [`Reason::Restore`]); without, each file is
/// read right before its change. A backup made on another build gets PG's
/// value for each setting new in the installed build (in `pg`, PG's
/// settings list for it, and not in [`Meta::pg_keys`]) its files lack. Once a file is put back, the backup `id` is
/// marked as put back at `now`. When it took a backup first, older backups
/// beyond `limit()` are deleted after it (the plan's own limit is not
/// used); without, none is.
///
/// # Errors
///
/// [`BackupError::NotABackup`] and [`BackupError::Space`] before anything
/// is written; [`BackupError::Io`]; [`BackupError::PartWay`] when a file
/// changed meanwhile; [`BackupError::RemovalsChanged`] before anything is
/// taken or written when `agreed` (the files the player was shown as to be
/// removed; `None`: none shown) is not, as a set, what it would remove from
/// the files as read. `writing` is asked exactly once, after the backup
/// taken first (its id; `None` without), right before the first settings
/// file is written or removed, and never when nothing is: its `Err` stops
/// the restore there, nothing written, as [`BackupError::Io`] with its text.
#[allow(clippy::too_many_arguments)]
pub fn restore_onto(
    inside: &Closed<'_>,
    id: &str,
    now: DateTime<Utc>,
    limit: &dyn Fn() -> usize,
    plan: Option<&Plan<'_>>,
    pg: Option<&Index>,
    agreed: Option<&[&str]>,
    writing: &mut Writing<'_>,
) -> Result<Restored, BackupError> {
    restore_onto_with(
        inside,
        id,
        now,
        limit,
        plan,
        pg,
        agreed,
        writing,
        &mut |_| Ok(()),
    )
}

/// The files `wants` removes from the game whose files are `held`, in
/// [`ORDER`].
fn removals(wants: &[(SettingsFile, Want)], held: &Held) -> Vec<&'static str> {
    wants
        .iter()
        .filter(|(file, want)| *want == Want::Absent && held.bytes(*file).is_some())
        .map(|(file, _)| file.name())
        .collect()
}

/// Whether the removals of `wants` from `held` are, as a set, the ones
/// `agreed` (`None`: nothing was shown, so anything is).
fn removals_agreed(
    wants: &[(SettingsFile, Want)],
    held: &Held,
    agreed: Option<&[&str]>,
) -> Result<(), BackupError> {
    let Some(agreed) = agreed else {
        return Ok(());
    };
    let now = removals(wants, held);
    let set = std::collections::BTreeSet::<&str>::from_iter;
    if set(now.iter().copied()) == set(agreed.iter().copied()) {
        Ok(())
    } else {
        Err(BackupError::RemovalsChanged {
            now: now.into_iter().map(str::to_string).collect(),
        })
    }
}

/// What [`restore_onto`] asks right before its first write.
pub type Writing<'a> = dyn FnMut(Option<&str>) -> Result<(), String> + 'a;

/// [`restore_onto`] with `step` asked right before each write.
#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_onto_with(
    inside: &Closed<'_>,
    id: &str,
    now: DateTime<Utc>,
    limit: &dyn Fn() -> usize,
    plan: Option<&Plan<'_>>,
    pg: Option<&Index>,
    agreed: Option<&[&str]>,
    writing: &mut Writing<'_>,
    step: &mut Step<'_>,
) -> Result<Restored, BackupError> {
    let source = load(inside.root(), id).ok_or(BackupError::NotABackup)?;
    let installed = match inside.record() {
        Some(record) => record.clone(),
        None => BuildRecord::load(&inside.game()).map_err(|e| io_error(&e))?,
    };
    let (wants, new_settings) = wanted(&source, source.same_build(&installed), pg);
    // Already as the backup holds them: no new backup, nothing written; the
    // backup is still marked as used.
    let now_held = read_now(inside)?;
    // What the player was shown is checked before anything is taken.
    removals_agreed(&wants, &now_held, agreed)?;
    if wants
        .iter()
        .all(|(file, want)| !want.differs(now_held.bytes(*file)))
    {
        let notes = match mark(inside, &source, now, step) {
            Ok(()) => Vec::new(),
            Err(e) => vec![not_marked(id, &e)],
        };
        return Ok(Restored {
            backup: None,
            restored: Vec::new(),
            removed: Vec::new(),
            pruned: Vec::new(),
            notes,
            already: true,
            new_settings: match new_settings {
                NewSettings::Added(_) => NewSettings::Added(Vec::new()),
                other => other,
            },
        });
    }
    // One read decides it all: the removals agreed, the backup's copies and
    // the bytes every write is conditional on.
    let taken = match plan {
        Some(plan) => Some({
            step("capture")?;
            capture_held(
                inside,
                Reason::Restore {
                    from: source.meta.at,
                },
                &Plan { limit, ..*plan },
                &[id],
                &[],
                now_held.clone(),
                None,
                step,
            )?
        }),
        None => None,
    };
    let mut result =
        put_back(inside, &wants, &now_held, taken.as_ref(), writing, step).map(|done| Restored {
            new_settings,
            ..done
        });
    let changed = match &result {
        Ok(done) => !done.restored.is_empty() || !done.removed.is_empty(),
        Err(BackupError::PartWay(stop)) => !stop.restored.is_empty(),
        Err(_) => false,
    };
    // Nothing put back: nothing is marked, a backup taken first stays as
    // the capture's own retention pass left it. A file back: the source is
    // marked as used (the most recently used, so a prune keeps it). Old
    // backups are deleted only when this restore took a new one.
    if !changed {
        return result;
    }
    let (pruned, mut notes) = match (mark(inside, &source, now, step), &taken) {
        (Ok(()), Some(taken)) => prune(inside.root(), limit, &[taken.id.as_str(), id], &[], step),
        (Ok(()), None) => (Vec::new(), Vec::new()),
        (Err(e), _) => (Vec::new(), vec![not_marked(id, &e)]),
    };
    match &mut result {
        Ok(done) => {
            done.pruned.extend(pruned);
            done.notes.append(&mut notes);
        }
        Err(BackupError::PartWay(stop)) => {
            stop.pruned.extend(pruned);
            stop.notes.append(&mut notes);
        }
        Err(_) => {}
    }
    result
}

/// The note for a backup that couldn't be marked as used.
fn not_marked(id: &str, e: &BackupError) -> String {
    tracing::warn!(backup = %id, error = %e, "a restored backup couldn't be marked");
    format!(
        "The backup you put back couldn't be marked as used ({e}), so it may be deleted when the launcher removes old backups."
    )
}

/// Rewrite `backup.json` of `source` with `restored_at` set to `now`: the
/// new file is written whole beside the folder `backups/<id>` (never inside
/// it, so the backup stays complete throughout), synced, and moved over the
/// old one in one step. The copies are never touched.
fn mark(
    inside: &Closed<'_>,
    source: &Backup,
    now: DateTime<Utc>,
    step: &mut Step<'_>,
) -> Result<(), BackupError> {
    let meta = Meta {
        restored_at: Some(now),
        ..source.meta.clone()
    };
    let json = serde_json::to_vec_pretty(&meta).map_err(|e| BackupError::Io(e.to_string()))?;
    let base = backups_dir(inside.root());
    if !links::plain_folder(&base).map_err(|_| refused_base(&base))? {
        return Err(BackupError::NotABackup);
    }
    let dest = inside
        .in_root(&format!("{BACKUPS}/{}/{META_FILE}", source.id))
        .map_err(|e| io_error(&e))?;
    step("mark")?;
    let mut tmp = NamedTempFile::new_in(&base).map_err(|e| io_error(&e))?;
    tmp.write_all(&json).map_err(|e| io_error(&e))?;
    let tmp = commit::finish(tmp).map_err(|e| io_error(&e))?;
    if load(inside.root(), &source.id).as_ref() != Some(source) {
        return Err(BackupError::NotABackup);
    }
    commit::persist_over(tmp, dest.path()).map_err(|e| io_error(&e))
}

/// What a restore makes of one settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    /// These bytes.
    Bytes(Vec<u8>),
    /// No such file.
    Absent,
    /// As it is, whatever it holds.
    Keep,
}

impl Want {
    /// A file holding `have` (`None`: no file) needs a change.
    fn differs(&self, have: Option<&[u8]>) -> bool {
        match self {
            Self::Bytes(bytes) => have != Some(bytes.as_slice()),
            Self::Absent => have.is_some(),
            Self::Keep => false,
        }
    }
}

/// What a restore of `source` makes of each settings file, in [`ORDER`]:
/// made on the installed build (`same`), exactly its copies; otherwise each
/// copy with the settings that are new in the installed build added (in
/// `pg`, PG's list for it, and not in the record of the backup's own
/// build), and a file it doesn't hold kept. Without either list, the copies
/// exactly.
fn wanted(
    source: &Backup,
    same: bool,
    pg: Option<&Index>,
) -> (Vec<(SettingsFile, Want)>, NewSettings) {
    if same {
        let wants = source
            .copies
            .iter()
            .map(|(file, bytes)| (*file, bytes.clone().map_or(Want::Absent, Want::Bytes)))
            .collect();
        return (wants, NewSettings::SameBuild);
    }
    let lists = match (pg, &source.meta.pg_keys) {
        (_, None) => Err(NewSettings::NoRecord),
        (None, Some(_)) => Err(NewSettings::NoList),
        (Some(index), Some(old)) => Ok((index, old)),
    };
    let mut added = Vec::new();
    let wants = source
        .copies
        .iter()
        .map(|(file, bytes)| {
            let want = match (bytes, &lists) {
                (None, _) => Want::Keep,
                (Some(bytes), Err(_)) => Want::Bytes(bytes.clone()),
                (Some(bytes), Ok((index, old))) => {
                    Want::Bytes(with_pg(*file, bytes, (index, old), &mut added))
                }
            };
            (*file, want)
        })
        .collect();
    (
        wants,
        lists.map_or_else(|why| why, |_| NewSettings::Added(added)),
    )
}

/// `bytes` of `file` with each setting that is new in `index` (PG's list
/// for the installed build) and not named by `old` (PG's settings for the
/// backup's build) added with PG's value when they lack it (every line of a
/// repeated key); the key of each one added is pushed to `added`. A key the
/// file has, under any value, is never touched, and neither is one both
/// builds have that the file lacks; one the file can't take as written (its
/// encoding can't hold it) is not added. Nothing added: `bytes` as they are.
fn with_pg(
    file: SettingsFile,
    bytes: &[u8],
    (index, old): (&Index, &Keys),
    added: &mut Vec<String>,
) -> Vec<u8> {
    let mut settings: Vec<(&str, &str, Vec<&str>)> = Vec::new();
    let mut seen: std::collections::HashMap<(String, String), usize> =
        std::collections::HashMap::new();
    let new = index
        .known
        .iter()
        .filter(|k| k.file == file && !old.has(file, &k.section, &k.key));
    for known in new {
        let name = (
            known.section.to_ascii_lowercase(),
            known.key.to_ascii_lowercase(),
        );
        match seen.get(&name) {
            Some(&at) => settings[at].2.push(&known.value),
            None => {
                seen.insert(name, settings.len());
                settings.push((&known.section, &known.key, vec![&known.value]));
            }
        }
    }
    let mut doc = IniDoc::parse(bytes);
    let before = added.len();
    for (section, key, values) in settings {
        if doc.get_all(section, key).is_empty() && doc.set_all(section, key, &values).is_ok() {
            added.push(key.to_string());
        }
    }
    if added.len() == before {
        bytes.to_vec()
    } else {
        doc.to_bytes()
    }
}

/// A fill that stopped part-way: the keys added before it stopped, and
/// why it stopped.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{error}")]
pub struct FillStopped {
    /// The keys added to the files written before it stopped.
    pub added: Vec<String>,
    /// Why it stopped.
    pub error: BackupError,
}

/// Add PG's value for each setting new in the installed build to the
/// settings files of the game in use named in `only` ([`SettingsFile::name`]):
/// in `pg`, PG's verified list for it, and not in `old`, the setting names
/// recorded for the build the files came from, and absent from the file
/// ([`with_pg`]). Each file is read, composed in memory and committed
/// once, only while it still holds the bytes read ([`commit::replace_if`]);
/// a value it has is never changed. A second run adds nothing. Returns the
/// keys added, one per setting.
///
/// # Errors
///
/// [`FillStopped`] with [`BackupError::Io`]: a file is a link, changed
/// meanwhile, or a read or write failed; the files before it keep what was
/// added to them, and its keys are in [`FillStopped::added`].
pub fn fill_new(
    inside: &Closed<'_>,
    pg: &Index,
    old: &Keys,
    only: &std::collections::BTreeSet<String>,
) -> Result<Vec<String>, FillStopped> {
    fill_new_with(inside, pg, old, only, &mut |_| Ok(()))
}

/// [`fill_new`] with `step` asked right before each write.
pub(crate) fn fill_new_with(
    inside: &Closed<'_>,
    pg: &Index,
    old: &Keys,
    only: &std::collections::BTreeSet<String>,
    step: &mut Step<'_>,
) -> Result<Vec<String>, FillStopped> {
    let mut added = Vec::new();
    let mut fill = || -> Result<(), BackupError> {
        inside
            .recheck()
            .map_err(|e| BackupError::Io(e.to_string()))?;
        let system = inside
            .folder("System")
            .map_err(|e| io_error(&e))?
            .into_path();
        let held = read_now(inside)?;
        for (file, path, bytes) in &held.files {
            let Some(bytes) = bytes.as_ref().filter(|_| only.contains(file.name())) else {
                continue;
            };
            let mut keys = Vec::new();
            let filled = with_pg(*file, bytes, (pg, old), &mut keys);
            if keys.is_empty() {
                continue;
            }
            step(&format!("fill {}", file.name()))?;
            let dest = inside.file_at(path)?;
            let mut tmp = NamedTempFile::new_in(&system)?;
            tmp.write_all(&filled)?;
            let tmp = commit::finish(tmp)?;
            commit::replace_if(inside, tmp, &dest, Some(bytes))?;
            added.extend(keys);
        }
        Ok(())
    };
    match fill() {
        Ok(()) => Ok(added),
        Err(error) => Err(FillStopped { added, error }),
    }
}

/// The writes of [`restore_onto_with`]: each file changed to what `wants`
/// says, conditional on the bytes `held` holds (read once, first, so a link
/// refuses before anything is written; `taken`, the backup of them).
fn put_back(
    inside: &Closed<'_>,
    wants: &[(SettingsFile, Want)],
    held: &Held,
    taken: Option<&Taken>,
    writing: &mut Writing<'_>,
    step: &mut Step<'_>,
) -> Result<Restored, BackupError> {
    let taken = taken.cloned();
    inside
        .recheck()
        .map_err(|e| BackupError::Io(e.to_string()))?;
    let system = inside
        .folder("System")
        .map_err(|e| io_error(&e))?
        .into_path();
    let mut done = Restored {
        backup: taken.as_ref().map(|t| t.id.clone()),
        restored: Vec::new(),
        removed: Vec::new(),
        pruned: taken.as_ref().map(|t| t.pruned.clone()).unwrap_or_default(),
        notes: taken.as_ref().map(|t| t.notes.clone()).unwrap_or_default(),
        already: false,
        new_settings: NewSettings::SameBuild,
    };
    let mut back: Vec<String> = Vec::new();
    for (i, (file, want)) in wants.iter().enumerate() {
        let name = file.name();
        // The bytes this change is conditional on: as backed up, or as read
        // just now without a backup.
        let path = held
            .path(*file)
            .map_or_else(|| system.join(name), Path::to_path_buf);
        let have = held.bytes(*file).map(<[u8]>::to_vec);
        // Changed meanwhile (`None`), or any failure once an earlier file is
        // back: where it stopped. A failure before any write changes nothing.
        let stopped = |e: Option<io::Error>| {
            let changed = e
                .as_ref()
                .is_none_or(|e| commit::is_changed(e) || e.kind() == io::ErrorKind::AlreadyExists);
            match e {
                Some(e) if !changed && back.is_empty() => io_error(&e),
                e => {
                    let mut left = vec![name.to_string()];
                    left.extend(
                        wants[i + 1..]
                            .iter()
                            .filter(|(f, w)| w.differs(held.bytes(*f)))
                            .map(|(f, _)| f.name().to_string()),
                    );
                    BackupError::PartWay(Box::new(PartWay {
                        file: name.to_string(),
                        backup: done.backup.clone(),
                        restored: back.clone(),
                        left,
                        pruned: done.pruned.clone(),
                        notes: done.notes.clone(),
                        error: e.filter(|_| !changed).map(|e| e.to_string()),
                    }))
                }
            }
        };
        let want = match want {
            Want::Keep => continue,
            _ if !want.differs(have.as_deref()) => {
                // Needed no change when read: passed over only while it is
                // still so right now, there or absent as it was.
                let now = find_in(&system, name)
                    .and_then(|found| read_here(&found.unwrap_or_else(|| system.join(name))));
                match now {
                    Ok(now) if now == have => continue,
                    Ok(_) => return Err(stopped(None)),
                    Err(e) => return Err(stopped(Some(e))),
                }
            }
            Want::Bytes(bytes) => Some(bytes),
            Want::Absent => None,
        };
        // The first write: the caller is told right before it, and may stop
        // it with nothing written.
        if back.is_empty() {
            writing(done.backup.as_deref()).map_err(BackupError::Io)?;
        }
        // The place is looked at right before each change: a System swapped
        // for a link after an earlier file stops the restore there.
        let written = (|| -> io::Result<bool> {
            match want {
                Some(bytes) => {
                    step(&format!("put back {name}"))?;
                    let dest = inside.file_at(&path)?;
                    let mut tmp = NamedTempFile::new_in(&system)?;
                    tmp.write_all(bytes)?;
                    let tmp = commit::finish(tmp)?;
                    commit::replace_if(inside, tmp, &dest, have.as_deref())?;
                    Ok(true)
                }
                None => {
                    step(&format!("remove {name}"))?;
                    let dest = inside.file_at(&path)?;
                    commit::remove_if(inside, &dest, have.as_deref().unwrap_or_default())?;
                    Ok(false)
                }
            }
        })()
        .map_err(|e| stopped(Some(e)))?;
        if written {
            done.restored.push(name.to_string());
        } else {
            done.removed.push(name.to_string());
        }
        back.push(name.to_string());
    }
    Ok(done)
}

#[cfg(test)]
mod tests;
