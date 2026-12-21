//! The UT99 tab's "Settings backups" box ([`ncp_host::ut99::backup`]).
//!
//! - [`ut99_backups_list`]: every backup of the install, newest first, and
//!   the one the latest settings step took ([`Ut99Backups::step`]). Reads
//!   only, no network, works while the game runs.
//! - [`ut99_backup_now`]: take one, with the install slot held and the game
//!   closed.
//! - [`ut99_backup_profile`]: save one now under a name, pinned, under the
//!   same rules.
//! - [`ut99_backup_restore`]: put one back, under the same rules, after a
//!   new backup when the tab asks for one. One made on another build gets
//!   PG's value for each setting the installed build's settings list has
//!   and its files lack, from the list this session already verified; when
//!   that is no longer what its question said, nothing is touched.
//! - [`ut99_backup_dismiss_step`]: forget the latest step the tab showed, so
//!   it offers no Undo until the next one; a newer step stays.
//! - [`ut99_backup_set_locked`]: lock or unlock one, with the install slot
//!   held; works while the game runs (the backups are outside the game
//!   folder). A locked backup is never deleted by the launcher.
//!
//! The log gets one line per backup and restore: ids and file names, never
//! a value.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{Local, SecondsFormat, Utc};
use ncp_host::ut99::backup::{
    self, Backup, BackupError, Build, Held, Keys, NewSettings, Plan, Reason, Restored,
};
use ncp_host::ut99::boundary::{Door, GameProbe, Ownership, Refused, SlotHeld};
use ncp_host::ut99::check::Index;
use ncp_host::ut99::owner;
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::state::{PendingStep, StepKind};
use ncp_host::ut99::switch::{Operation, Recovery};
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use super::check::session_index;
use super::install::{game_running_at, installed_root, CallerHolds, InstallSlot, NOT_INSTALLED};
use super::process::game_running_in;
use super::state;

/// What Back up now says while the game runs.
pub(super) const NOW_GAME_RUNNING: &str = "Close Unreal Tournament first. It saves its settings when it closes, so the backup would miss your latest changes.";

/// What Restore says while the game runs.
pub(super) const RESTORE_GAME_RUNNING: &str =
    "Close Unreal Tournament first. It saves its settings when it closes and would undo the restore.";

/// One backup as the tab lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99Backup {
    /// Its folder's name, sent back with Restore.
    pub id: String,
    /// When it was made, RFC 3339 in UTC.
    pub at: String,
    /// When it was last put back, RFC 3339 in UTC; `None` when never.
    pub restored_at: Option<String>,
    /// What made it.
    pub reason: Reason,
    /// The build it was made on.
    pub build: Build,
    /// It was made on the installed build. One made on another build is put
    /// back too, the tab shows its build.
    pub same_build: bool,
    /// It recorded which settings PG's list had for its build, so a restore
    /// on another build can tell which settings are new there.
    pub keys_recorded: bool,
    /// The settings files it holds.
    pub files: Vec<String>,
    /// The settings files its restore would delete now: those the install
    /// has and this backup of the installed build doesn't. None for another
    /// build, and none while the files can't be read (the game runs, or
    /// another command holds the install).
    pub removes: Vec<String>,
    /// A backup of another build: whether its restore now gives the
    /// settings new in the installed build PG's values, or why not. `None`
    /// for a backup of the installed build.
    pub pg_values: Option<PgValues>,
    /// The player locked it: never deleted by the launcher, not counted
    /// toward the number kept. Left out unless locked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// The name the player gave it, shown as text only. Left out unless
    /// named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Pinned: the newest copy of its line and locked; never deleted, not
    /// counted, offered for Overwrite. Left out unless pinned.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// An older copy of a backup that was overwritten: Lock and Unlock are
    /// not offered on it. Left out unless so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub older: bool,
}

/// What a restore of a backup of another build does about the settings new
/// in the installed build ([`NewSettings`]). The tab sends back the one its
/// question showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgValues {
    /// They get PG's values.
    Added,
    /// No PG settings list for the installed build at hand.
    NoList,
    /// The backup recorded no PG settings for its own build.
    NoRecord,
}

/// The backups of the install, and the one the latest settings step took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99Backups {
    /// Every complete backup, the most recently made or put back first.
    pub backups: Vec<Ut99Backup>,
    /// The backup the latest import, Restore PG settings or restore took,
    /// while it is listed; `None` otherwise ([`step_of`]).
    pub step: Option<String>,
}

/// What Back up now did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99BackedUp {
    /// The new backup.
    pub id: String,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// The list afterwards.
    pub list: Ut99Backups,
}

/// What Restore did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99Restored {
    /// The backup taken first; `None` when the tab asked for none.
    pub backup: Option<String>,
    /// The files put back.
    pub restored: Vec<String>,
    /// The files removed: the backup didn't have them.
    pub removed: Vec<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// The settings already were as the backup holds them: nothing was
    /// taken or written (the tab says "Your settings already are as they
    /// were on {date}.").
    pub already: bool,
    /// The keys of the settings new in the installed build that a backup
    /// of another build lacked and that got PG's value, one per setting.
    pub pg_added: Vec<String>,
    /// Why a backup of another build was put back exactly, with no PG
    /// value for settings new in the installed build; `None` when that
    /// didn't happen.
    pub pg_not_added: Option<NotAdded>,
    /// The list afterwards; `None` when it couldn't be read (the tab asks
    /// for it again).
    pub list: Option<Ut99Backups>,
}

/// Why settings new in the installed build got no PG value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "snake_case")]
pub enum NotAdded {
    /// The session holds no PG settings list for the installed build (Check
    /// for updates reads it, then Restore adds them).
    NoList,
    /// The backup recorded no PG settings for its own build, so which
    /// settings are new can't be told: they keep the game's own defaults.
    NoRecord,
}

/// Why Restore did nothing or stopped part-way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99RestoreRefusal {
    /// The sentence for the tab.
    pub message: String,
    /// The backup taken first, when one was.
    pub backup: Option<String>,
    /// The files already put back.
    pub restored: Vec<String>,
    /// The files not put back.
    pub left: Vec<String>,
    /// Undo was refused because the latest settings step is no longer the
    /// one it was shown for: the list as it is now. Nothing was touched.
    /// Left out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_changed: Option<Box<Ut99Backups>>,
    /// The files the restore would delete are no longer the ones the
    /// question named: nothing was touched. Left out otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removals_changed: bool,
    /// What the restore would do about the settings new in the installed
    /// build ([`PgValues`]) is no longer what the question said: nothing was
    /// touched. Left out otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pg_values_changed: bool,
    /// With [`Self::removals_changed`] or [`Self::pg_values_changed`], the
    /// list as it is now; left out when it couldn't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<Box<Ut99Backups>>,
}

/// Why Lock, Unlock or Rename changed nothing, with the list as it is now (left
/// out when it couldn't be read, or when another command held the install).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99LockRefusal {
    /// The sentence for the tab.
    pub message: String,
    /// The list as it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<Ut99Backups>,
}

impl From<String> for Ut99LockRefusal {
    fn from(message: String) -> Self {
        Self {
            message,
            list: None,
        }
    }
}

impl From<String> for Ut99RestoreRefusal {
    fn from(message: String) -> Self {
        Self {
            message,
            backup: None,
            restored: Vec::new(),
            left: Vec::new(),
            step_changed: None,
            removals_changed: false,
            pg_values_changed: false,
            list: None,
        }
    }
}

impl From<BackupError> for Ut99RestoreRefusal {
    fn from(e: BackupError) -> Self {
        let message = e.to_string();
        match e {
            BackupError::PartWay(stop) => Self {
                message,
                backup: stop.backup,
                restored: stop.restored,
                left: stop.left,
                step_changed: None,
                removals_changed: false,
                pg_values_changed: false,
                list: None,
            },
            BackupError::Io(_)
            | BackupError::Space { .. }
            | BackupError::NotABackup
            | BackupError::Gone
            | BackupError::BadName
            | BackupError::NotPinned
            | BackupError::OlderCopy
            | BackupError::RemovalsChanged { .. } => Self::from(message),
        }
    }
}

/// `backup` as the tab lists it, with whether it was made on the installed
/// build, the files its restore deletes from `held` (`None`: not read, so
/// none named) and what it does about new settings with `pg`.
fn listed(
    backup: &Backup,
    installed: &BuildRecord,
    held: Option<&Held>,
    pg: Option<&Index>,
) -> Ut99Backup {
    Ut99Backup {
        id: backup.id.clone(),
        at: backup.meta.at.to_rfc3339_opts(SecondsFormat::Secs, true),
        restored_at: backup
            .meta
            .restored_at
            .map(|r| r.to_rfc3339_opts(SecondsFormat::Secs, true)),
        reason: backup.meta.reason.clone(),
        build: backup.meta.build.clone(),
        same_build: backup.same_build(installed),
        keys_recorded: backup.meta.pg_keys.is_some(),
        files: backup.files().into_iter().map(str::to_string).collect(),
        removes: held.map_or_else(Vec::new, |held| {
            backup
                .would_remove(installed, held)
                .into_iter()
                .map(str::to_string)
                .collect()
        }),
        pg_values: pg_values(&backup.new_settings(installed, pg)),
        locked: backup.meta.locked,
        name: backup.meta.name.clone(),
        pinned: backup.is_pinned,
        older: !backup.is_newest,
    }
}

/// What a restore does about the settings new in the installed build, as
/// the tab is told ([`Ut99Backup::pg_values`]).
fn pg_values(new: &NewSettings) -> Option<PgValues> {
    match new {
        NewSettings::SameBuild => None,
        NewSettings::Added(_) => Some(PgValues::Added),
        NewSettings::NoList => Some(PgValues::NoList),
        NewSettings::NoRecord => Some(PgValues::NoRecord),
    }
}

/// The latest step's backup `noted` (the UT99 state's, for this install),
/// only while it is in `backups`; never another one.
fn step_of(noted: Option<&str>, backups: &[Ut99Backup]) -> Option<String> {
    let noted = noted?;
    backups.iter().find(|b| b.id == noted).map(|b| b.id.clone())
}

/// The list for the install at `root` with the state file `state_file`;
/// with `slot` (the install slot, held) the settings files are read for
/// what each restore deletes, and `index_for` gives the session's settings
/// list for the installed build.
fn list_at(
    state_file: &Path,
    root: &Path,
    slot: Option<&dyn SlotHeld>,
    index_for: ListFor,
) -> Result<Ut99Backups, String> {
    list_with(state_file, root, slot, index_for, &game_running_in)
}

/// [`list_at`] with `running` asked whether the game runs before the
/// settings files are read (they are not read while it does).
fn list_with(
    state_file: &Path,
    root: &Path,
    slot: Option<&dyn SlotHeld>,
    index_for: ListFor,
    running: &dyn GameProbe,
) -> Result<Ut99Backups, String> {
    let installed = owner::installed(root).map_err(|e| e.to_string())?;
    let held = slot.and_then(|slot| {
        Door::new(root, slot, running, Ownership::Installed)
            .enter(backup::read_now)
            .ok()?
            .ok()
    });
    let pg = index_for(&installed.tag).map(|(_, index)| index);
    let backups: Vec<Ut99Backup> = backup::list(root)
        .map_err(|e| e.to_string())?
        .iter()
        .map(|b| listed(b, &installed, held.as_ref(), pg.as_deref()))
        .collect();
    let state = state::read(state_file)?;
    let step = step_of(state.settings_step(root), &backups);
    Ok(Ut99Backups { backups, step })
}

/// Tests: for each step recorded as under way, whether the install slot
/// was held then.
#[cfg(test)]
pub(super) static NOTED_WHILE_HELD: std::sync::Mutex<Vec<(std::path::PathBuf, bool)>> =
    std::sync::Mutex::new(Vec::new());

/// A settings step recorded as under way ([`begin_step`]): until it is
/// settled, the tab offers its backup as the one to undo it with, or none
/// when it took none, never an older one.
#[must_use = "a step under way is settled once it is known whether it changed a file"]
#[derive(Debug)]
pub(super) struct StepUnderWay {
    state_file: PathBuf,
    pending: PendingStep,
}

/// Record that a settings step is about to put whole settings files in
/// place or remove them (`files`, by name) in the install at `root`, with
/// the backup `backup` it took first (`None`: none). Called with the install
/// slot held, right before the first change, after the install was put in
/// order ([`installed_root`]). Once it changed a file, PG's values still
/// owed to that file are dropped: it holds what the step put there.
///
/// # Errors
///
/// The record couldn't be written: the step must stop with nothing changed.
pub(super) fn begin_step(
    state_file: &Path,
    root: &Path,
    backup: Option<&str>,
    files: &[&str],
) -> Result<StepUnderWay, String> {
    begin(state_file, root, backup, files, StepKind::Replaces, None).map_err(NotBegun::text)
}

/// [`begin_step`] for a step that edits some settings in `files` and keeps
/// every other line: PG's values still owed to settings new in the build
/// stay owed to those files.
///
/// # Errors
///
/// As [`begin_step`].
pub(super) fn begin_edit_step(
    state_file: &Path,
    root: &Path,
    backup: Option<&str>,
    files: &[&str],
) -> Result<StepUnderWay, String> {
    begin(state_file, root, backup, files, StepKind::Edits, None).map_err(NotBegun::text)
}

/// [`begin_step`] for a step that swaps the game folder, with `tree` the
/// mark of the tree it puts in use ([`tree_mark`]): the recovery of an
/// interrupted switch settles it ([`settle_left_step`]).
pub(super) fn begin_switch_step(
    state_file: &Path,
    root: &Path,
    backup: Option<&str>,
    tree: Option<&str>,
) -> Result<StepUnderWay, String> {
    #[cfg(test)]
    NOTED_WHILE_HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((state_file.to_path_buf(), super::install::slot_held()));
    let files = all_files().into_iter().map(str::to_string).collect();
    let (pending, _) = state::try_update(state_file, |s| {
        Ok(s.begin_step(
            root,
            backup.map(str::to_string),
            files,
            StepKind::Swaps,
            tree.map(str::to_string),
        ))
    })?;
    tracing::info!(backup = ?pending.backup, tree = ?pending.tree, "settings step under way: the game folder is swapped");
    Ok(StepUnderWay {
        state_file: state_file.to_path_buf(),
        pending,
    })
}

/// The mark of the launcher's tree at `tree`: the nonce in its sentinel
/// (a file, not a link), which stays with the tree when it is switched in.
/// `None` when there is none or it can't be read.
pub(super) fn tree_mark(tree: &Path) -> Option<String> {
    let path = ncp_host::ut99::switch::sentinel(tree);
    std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.file_type().is_file())?;
    let text = std::fs::read_to_string(&path).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Every settings file, by name.
fn all_files() -> Vec<&'static str> {
    SettingsFile::ALL.iter().map(|f| f.name()).collect()
}

/// Why a settings step wasn't recorded ([`begin`]).
#[derive(Debug)]
enum NotBegun {
    /// The state file couldn't be written.
    Failed(String),
    /// The latest step is no longer the one expected.
    StepChanged,
}

impl NotBegun {
    fn text(self) -> String {
        match self {
            Self::Failed(e) => e,
            Self::StepChanged => UNDO_STEP_CHANGED.to_string(),
        }
    }
}

/// What Undo says when the latest settings change is no longer the one it
/// was shown for.
pub(super) const UNDO_STEP_CHANGED: &str =
    "Your latest settings change isn't the one this Undo was for any more, so nothing was put back.";

/// Record the step as [`begin_step`] says; with `expect`, only while the
/// latest step on the install is still the one that took the backup
/// `expect`, checked in the same write.
fn begin(
    state_file: &Path,
    root: &Path,
    backup: Option<&str>,
    files: &[&str],
    kind: StepKind,
    expect: Option<&str>,
) -> Result<StepUnderWay, NotBegun> {
    #[cfg(test)]
    NOTED_WHILE_HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((state_file.to_path_buf(), super::install::slot_held()));
    let files = files.iter().map(|f| (*f).to_string()).collect();
    let (pending, _) = state::try_update(state_file, |s| {
        if expect.is_some_and(|id| s.settings_step(root) != Some(id)) {
            return Ok(None);
        }
        Ok(Some(s.begin_step(
            root,
            backup.map(str::to_string),
            files,
            kind,
            None,
        )))
    })
    .map_err(NotBegun::Failed)?;
    let pending = pending.ok_or(NotBegun::StepChanged)?;
    tracing::info!(backup = ?pending.backup, files = ?pending.files, "settings step under way");
    Ok(StepUnderWay {
        state_file: state_file.to_path_buf(),
        pending,
    })
}

impl StepUnderWay {
    /// Settle the step: `changed` names the settings files it changed
    /// (none: it changed nothing, and the step before it is the latest
    /// again). With any changed it is the latest step. A step that put whole
    /// files in place drops PG's values still owed to those it changed; an
    /// edit leaves them owed.
    ///
    /// # Errors
    ///
    /// The record couldn't be written: the sentence to add to what the
    /// step did ([`unrecorded`]). The step stays recorded as under way, so
    /// no older step is offered.
    pub(super) fn settle(self, changed: &[&str]) -> Result<(), String> {
        if !changed.is_empty() && !self.pending.switch && !self.pending.edit {
            retire_owed(&self.state_file, &self.pending.root, changed);
        }
        self.settle_as(!changed.is_empty())
    }

    /// Settle a step that swaps the game folder: `switched` when the tree
    /// it built is in use.
    ///
    /// # Errors
    ///
    /// As [`StepUnderWay::settle`].
    pub(super) fn settle_switch(self, switched: bool) -> Result<(), String> {
        self.settle_as(switched)
    }

    fn settle_as(self, changed: bool) -> Result<(), String> {
        let backup = self.pending.backup.clone();
        state::update(&self.state_file, |s| {
            s.settle_step(&self.pending, changed);
        })
        .map(drop)
        .map_err(|e| {
            tracing::warn!(error = %e, backup = ?backup, changed, "the settings step couldn't be recorded");
            unrecorded(&e, changed.then_some(backup.as_deref()).flatten())
        })
    }
}

/// The sentence for a settings step whose files changed (with the backup
/// `backup` taken first) but whose record couldn't be saved (`e`).
pub(super) fn unrecorded(e: &str, backup: Option<&str>) -> String {
    let e = e.trim_end_matches('.');
    match backup {
        Some(_) => format!(
            "The launcher couldn't note this change ({e}). The backup taken before it is still in Show backups."
        ),
        None => format!("The launcher couldn't note this change ({e})."),
    }
}

/// Tests: each call of [`retire_owed`], by state file, with its files.
#[cfg(test)]
pub(super) static RETIRED: std::sync::Mutex<Vec<(PathBuf, Vec<String>)>> =
    std::sync::Mutex::new(Vec::new());

/// PG's values still owed to the settings files `files` of the install at
/// `root` are dropped: a step put them as it wanted them.
fn retire_owed(state_file: &Path, root: &Path, files: &[&str]) {
    #[cfg(test)]
    RETIRED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((
            state_file.to_path_buf(),
            files.iter().map(|f| (*f).to_string()).collect(),
        ));
    super::fill::retire(state_file, root, files);
}

/// Settle a settings step left under way on the install at `root` by a
/// launcher that stopped, once the install was put in order (`recovery`,
/// with the slot held). One that swaps the game folder is settled by which
/// tree is in use now: a switch the recovery finished or rolled back says
/// so; with no journal (stopped before the switch began, or after it was
/// done) it happened exactly when the game in use holds the mark of the
/// tree it built, and otherwise, or when either can't be read, it didn't.
/// Any other step counts as having changed every file it may have
/// changed; PG's values owed to those files are dropped unless it was an
/// edit. Never fails: what stops it is only logged, and the step then
/// stays under way.
pub(super) fn settle_left_step(state_file: &Path, root: &Path, recovery: Recovery) {
    let Some(pending) = state::read(state_file)
        .ok()
        .and_then(|s| s.step_under_way(root).cloned())
    else {
        return;
    };
    let changed = match (pending.switch, recovery) {
        (true, Recovery::Finished(Operation::Switch)) => true,
        (true, Recovery::RolledBack(Operation::Switch)) => false,
        (true, _) => {
            let live = tree_mark(&ncp_host::ut99::switch::game_dir(root));
            pending.tree.is_some() && live == pending.tree
        }
        (false, _) => {
            if !pending.edit {
                let files: Vec<&str> = pending.files.iter().map(String::as_str).collect();
                retire_owed(state_file, root, &files);
            }
            true
        }
    };
    tracing::info!(backup = ?pending.backup, changed, "a settings step left under way is settled");
    if let Err(e) = state::update(state_file, |s| {
        s.settle_step(&pending, changed);
    }) {
        tracing::warn!(error = %e, "a settings step left under way couldn't be settled");
    }
}

/// The install root the state file names, for the commands that only read.
fn recorded_root(state_file: &Path) -> Result<std::path::PathBuf, String> {
    Ok(state::read(state_file)?.install_path.ok_or(NOT_INSTALLED)?)
}

/// The setting names of PG's list recorded for the build the state file
/// names as installed, for a backup to record ([`Plan::keys`]); `None` when
/// none was recorded. No network.
pub(super) fn session_keys(state_file: &Path) -> Option<Keys> {
    let tag = state::read(state_file).ok()?.installed_build?.tag;
    state::recorded_keys(state_file, &tag)
}

/// Every backup of the install, newest first, and the latest step's.
#[tauri::command]
pub fn ut99_backups_list(app: AppHandle) -> Result<Ut99Backups, String> {
    let state_file = state::path(&app)?;
    let root = recorded_root(&state_file)?;
    let slot = InstallSlot::claim().ok();
    list_at(
        &state_file,
        &root,
        slot.as_ref().map(|s| s as &dyn SlotHeld),
        session_index,
    )
}

/// Forget the latest settings step the tab showed, the one that took the
/// backup `id`: nothing is offered to undo until the next one. When the
/// record names another step by now, nothing changes and the list shows
/// that one. Every backup stays.
#[tauri::command]
pub fn ut99_backup_dismiss_step(app: AppHandle, id: String) -> Result<Ut99Backups, String> {
    let state_file = state::path(&app)?;
    let root = recorded_root(&state_file)?;
    let slot = InstallSlot::claim().ok();
    dismiss_at(
        &state_file,
        &root,
        &id,
        slot.as_ref().map(|s| s as &dyn SlotHeld),
        session_index,
    )
}

/// [`ut99_backup_dismiss_step`] for the install at `root`, listed as
/// [`list_at`] says.
fn dismiss_at(
    state_file: &Path,
    root: &Path,
    id: &str,
    slot: Option<&dyn SlotHeld>,
    index_for: ListFor,
) -> Result<Ut99Backups, String> {
    state::update(state_file, |s| {
        s.forget_step(root, id);
    })?;
    list_at(state_file, root, slot, index_for)
}

/// Lock (`locked`) or unlock the backup `id`: the launcher never deletes a
/// locked backup and doesn't count it toward the number kept. Works while
/// the game runs. Answers the list afterwards; a refusal carries it too
/// (a backup gone meanwhile is then no longer listed).
#[tauri::command]
pub async fn ut99_backup_set_locked(
    app: AppHandle,
    id: String,
    locked: bool,
) -> Result<Ut99Backups, Ut99LockRefusal> {
    let state_file = state::path(&app)?;
    change_claimed(
        state_file,
        id,
        Change::Lock(locked),
        session_index,
        &game_running_in,
    )
    .await
}

/// Name the backup `id` `name` (empty: take the name away); a name doesn't
/// lock. Works while the game runs. Answers as [`ut99_backup_set_locked`]
/// does.
#[tauri::command]
pub async fn ut99_backup_rename(
    app: AppHandle,
    id: String,
    name: String,
) -> Result<Ut99Backups, Ut99LockRefusal> {
    let state_file = state::path(&app)?;
    change_claimed(
        state_file,
        id,
        Change::Name(name),
        session_index,
        &game_running_in,
    )
    .await
}

/// What Lock, Unlock or Rename changes in a backup's description.
#[derive(Debug, Clone)]
pub(super) enum Change {
    /// Lock (`true`) or Unlock.
    Lock(bool),
    /// Rename to this name; empty takes the name away.
    Name(String),
}

/// [`ut99_backup_set_locked`] and [`ut99_backup_rename`] with the state
/// file `state_file`, the session's settings lists from `index_for` and
/// `running` asked whether the game runs (only for reading the settings
/// files into the list). The install slot is held until the list is read;
/// the game is never asked to be closed. The log names the backup, never
/// the name.
pub(super) async fn change_claimed(
    state_file: PathBuf,
    id: String,
    change: Change,
    index_for: ListFor,
    running: &(dyn GameProbe + Sync),
) -> Result<Ut99Backups, Ut99LockRefusal> {
    let slot = InstallSlot::claim()?;
    let file = state_file.clone();
    let done = tauri::async_runtime::spawn_blocking(move || {
        let root = recorded_root(&file)?;
        let result = match &change {
            Change::Lock(locked) => backup::set_locked(&root, &id, *locked),
            Change::Name(name) => backup::set_name(&root, &id, Some(name)),
        };
        match (&change, &result) {
            (Change::Lock(locked), Ok(())) => {
                tracing::info!(backup = %id, locked, "settings backup lock set");
            }
            (Change::Lock(locked), Err(e)) => {
                tracing::info!(backup = %id, locked, error = %e, "settings backup lock refused");
            }
            (Change::Name(_), Ok(())) => tracing::info!(backup = %id, "settings backup renamed"),
            (Change::Name(_), Err(e)) => {
                tracing::info!(backup = %id, error = %e, "settings backup rename refused");
            }
        }
        Ok::<_, String>((root, result))
    })
    .await
    .map_err(|e| format!("the change failed to run: {e}"))?;
    let (root, result) = done?;
    let list = list_with(&state_file, &root, Some(&slot), index_for, running);
    drop(slot);
    match result {
        Ok(()) => Ok(list?),
        Err(e) => Err(Ut99LockRefusal {
            message: e.to_string(),
            list: list.ok(),
        }),
    }
}

/// Overwrite the pinned backup `id` with the settings files as they are now
/// ([`backup::overwrite`]): the new copy is pinned with its name, the copy
/// replaced moves to the other backups. Needs the game closed, like Back up
/// now. A backup that is no longer pinned is refused with the list as it is.
#[tauri::command]
pub async fn ut99_backup_overwrite(
    app: AppHandle,
    id: String,
) -> Result<Ut99BackedUp, Ut99LockRefusal> {
    let state_file = state::path(&app)?;
    overwrite_claimed(state_file, id, session_index, game_running_in).await
}

/// [`ut99_backup_overwrite`] with the state file `state_file`, the
/// session's settings lists from `index_for` and `running` asked whether the
/// game runs in the install.
pub(super) async fn overwrite_claimed(
    state_file: PathBuf,
    id: String,
    index_for: ListFor,
    running: fn(&Path) -> bool,
) -> Result<Ut99BackedUp, Ut99LockRefusal> {
    let slot = claim(
        || recorded_root(&state_file).is_ok_and(|root| running(&root)),
        NOW_GAME_RUNNING,
    )?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let held = slot.share();
    let done = tauri::async_runtime::spawn_blocking(move || {
        let (root, record) = installed_root(&file)?;
        let keys = state::recorded_keys(&file, &record.tag);
        let door = Door::new(&root, &held, &running, Ownership::Installed);
        let limit = || state::backups_limit(&file);
        let plan = Plan::new(Utc::now(), &stamp, &limit, keys.as_ref());
        let taken = door
            .enter(|inside| backup::overwrite(inside, &plan, &id))
            .map_err(|e| refused(&e, NOW_GAME_RUNNING))?;
        match &taken {
            Ok(t) => tracing::info!(backup = %id, new = %t.id, pruned = ?t.pruned, "settings backup overwritten"),
            Err(e) => tracing::info!(backup = %id, error = %e, "settings backup overwrite refused"),
        }
        Ok::<_, String>((root, taken))
    })
    .await
    .map_err(|e| format!("the overwrite failed to run: {e}"))?;
    let (root, taken) = done?;
    let list = list_with(&state_file, &root, Some(&slot), index_for, &running);
    drop(slot);
    match taken {
        Ok(taken) => Ok(Ut99BackedUp {
            id: taken.id,
            pruned: taken.pruned,
            notes: taken.notes,
            list: list?,
        }),
        Err(e) => Err(Ut99LockRefusal {
            message: e.to_string(),
            list: list.ok(),
        }),
    }
}

/// Claim the install slot, then make sure the game is closed.
fn claim(game_running: impl FnOnce() -> bool, running: &str) -> Result<InstallSlot, String> {
    let slot = InstallSlot::claim()?;
    if game_running() {
        return Err(running.into());
    }
    Ok(slot)
}

/// The sentence for a boundary that refused.
fn refused(e: &Refused, running: &str) -> String {
    match e {
        Refused::GameRunning => running.to_string(),
        Refused::NotOurs(e) => e.to_string(),
    }
}

/// Take a backup of the settings files now.
#[tauri::command]
pub async fn ut99_backup_now(app: AppHandle) -> Result<Ut99BackedUp, String> {
    let state_file = state::path(&app)?;
    back_up_claimed(state_file, None, session_index, game_running_in).await
}

/// Save the settings files now as a new backup named `name`, pinned: never
/// deleted by the launcher and not counted toward the number kept. Checked
/// as a rename is, and refused when blank. Needs the game closed, like Back
/// up now, and leaves the latest settings step as it is.
#[tauri::command]
pub async fn ut99_backup_profile(app: AppHandle, name: String) -> Result<Ut99BackedUp, String> {
    let state_file = state::path(&app)?;
    back_up_claimed(state_file, Some(name), session_index, game_running_in).await
}

/// [`ut99_backup_now`] (`name`: `None`) and [`ut99_backup_profile`] with the
/// state file `state_file`, the session's settings lists from `index_for`
/// and `running` asked whether the game runs in the install. The log never
/// carries the name.
pub(super) async fn back_up_claimed(
    state_file: PathBuf,
    name: Option<String>,
    index_for: ListFor,
    running: fn(&Path) -> bool,
) -> Result<Ut99BackedUp, String> {
    let slot = claim(
        || recorded_root(&state_file).is_ok_and(|root| running(&root)),
        NOW_GAME_RUNNING,
    )?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let held = slot.share();
    let taken = tauri::async_runtime::spawn_blocking(move || {
        let (root, record) = installed_root(&file)?;
        let keys = state::recorded_keys(&file, &record.tag);
        let door = Door::new(&root, &held, &running, Ownership::Installed);
        let limit = || state::backups_limit(&file);
        let plan = Plan::new(Utc::now(), &stamp, &limit, keys.as_ref());
        let taken = door
            .enter(|inside| match &name {
                None => backup::capture(inside, Reason::Manual, &plan, &[]),
                Some(name) => backup::capture_profile(inside, &plan, name),
            })
            .map_err(|e| refused(&e, NOW_GAME_RUNNING))?
            .map_err(|e| e.to_string())?;
        let profile = name.is_some();
        tracing::info!(backup = %taken.id, profile, pruned = ?taken.pruned, "settings backed up");
        Ok::<_, String>((root, taken))
    })
    .await
    .map_err(|e| format!("the backup failed to run: {e}"))?;
    let (root, taken) = taken?;
    let list = list_with(&state_file, &root, Some(&slot), index_for, &running);
    drop(slot);
    Ok(Ut99BackedUp {
        id: taken.id,
        pruned: taken.pruned,
        notes: taken.notes,
        list: list?,
    })
}

/// Put the backup `id` back, after a new backup when `backup`. With `undo`
/// (the Undo of the latest settings step), only while that step is still
/// the one that took `id`; otherwise nothing is touched and the refusal
/// carries the list as it is now. A Restore from the list has no such
/// condition. `removes`: the settings files the question named as deleted;
/// `pg_values`: what the question said the restore does about the settings
/// new in the installed build (`None`: nothing, a backup of this build).
/// When the restore would delete other files or do otherwise about those
/// settings, nothing is touched and the refusal carries the list as it is
/// now.
#[tauri::command]
pub async fn ut99_backup_restore(
    app: AppHandle,
    id: String,
    backup: bool,
    undo: bool,
    removes: Vec<String>,
    pg_values: Option<PgValues>,
) -> Result<Ut99Restored, Ut99RestoreRefusal> {
    let state_file = state::path(&app)?;
    let asked = Asked {
        backup,
        undo,
        removes,
        pg_values,
    };
    restore_claimed(state_file, id, asked, session_index).await
}

/// What a restore request asks: a backup first, whether it is an Undo, and
/// what its question said: the files deleted and what is done about the
/// settings new in the installed build.
#[derive(Debug, Clone)]
pub(super) struct Asked {
    pub(super) backup: bool,
    pub(super) undo: bool,
    pub(super) removes: Vec<String>,
    pub(super) pg_values: Option<PgValues>,
}

/// What the player agreed to in a restore's question: the files it deletes
/// and what it does about the settings new in the installed build.
#[derive(Debug, Clone, Copy)]
pub(super) struct Agreed<'a> {
    pub(super) removes: &'a [&'a str],
    pub(super) pg_values: Option<PgValues>,
}

/// What Restore says when what it would do about the settings new in the
/// installed build is no longer what its question said.
pub(super) const PG_VALUES_CHANGED: &str = "What this restore does with settings that are new in this build changed since the launcher asked, so nothing was restored. Click Restore again to see what it does now.";

/// PG's settings list this session holds for a build tag, with its digest.
type ListFor = fn(&str) -> Option<(Sha256Digest, Arc<Index>)>;

/// [`ut99_backup_restore`] with the state file `state_file` and the
/// session's settings list for a build from `index_for` (no download). The
/// install slot is held until the step is settled: no later settings step
/// can run before this one is recorded.
async fn restore_claimed(
    state_file: PathBuf,
    id: String,
    asked: Asked,
    index_for: ListFor,
) -> Result<Ut99Restored, Ut99RestoreRefusal> {
    let slot = claim(|| game_running_at(&state_file), RESTORE_GAME_RUNNING)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let held = slot.share();
    let done = tauri::async_runtime::spawn_blocking(move || {
        let (root, record) = installed_root(&file)?;
        let pg = index_for(&record.tag).map(|(_, index)| index);
        let door = Door::new(&root, &held, &game_running_in, Ownership::Installed);
        let limit = || state::backups_limit(&file);
        let keys = state::recorded_keys(&file, &record.tag);
        let plan = Plan::new(Utc::now(), &stamp, &limit, keys.as_ref());
        // Undo: refused before anything is taken when its step is gone, and
        // checked again where the step is recorded, before the first write.
        let expect = asked.undo.then_some(id.as_str());
        let removes: Vec<&str> = asked.removes.iter().map(String::as_str).collect();
        let agreed = Agreed {
            removes: &removes,
            pg_values: asked.pg_values,
        };
        if expect.is_some_and(|id| {
            state::read(&file).map_or(true, |s| s.settings_step(&root) != Some(id))
        }) {
            return Ok((root, id, Restoring::StepChanged));
        }
        let restoring = door
            .enter(|inside| {
                restore_inside(
                    &file,
                    inside,
                    &id,
                    (plan.now, &limit),
                    asked.backup.then_some(&plan),
                    (pg.as_deref(), Some(&agreed)),
                    expect,
                )
            })
            .map_err(|e| Ut99RestoreRefusal::from(refused(&e, RESTORE_GAME_RUNNING)))?;
        Ok::<_, Ut99RestoreRefusal>((root, id, restoring))
    })
    .await
    .map_err(|e| Ut99RestoreRefusal::from(format!("the restore failed to run: {e}")))?;
    let (root, id, restoring) = done?;
    let answer = finish_restore(&state_file, &root, &id, restoring, index_for);
    drop(slot);
    answer
}

/// How a restore ended ([`restore_inside`]): what the host did and the
/// settings step it recorded right before its first write, if it got
/// there; an Undo whose step is gone, or a restore that would do otherwise
/// about the settings new in the installed build than its question said,
/// with nothing touched.
#[derive(Debug)]
pub(super) enum Restoring {
    Done(Box<(Result<Restored, BackupError>, Option<StepUnderWay>)>),
    StepChanged,
    PgValuesChanged,
}

impl Restoring {
    /// [`Restoring::Done`] with what the host did and the step recorded.
    pub(super) fn done(done: Result<Restored, BackupError>, step: Option<StepUnderWay>) -> Self {
        Self::Done(Box::new((done, step)))
    }
}

/// Put the backup `id` back inside the boundary (`inside`), at `now` with
/// `limit` old backups kept, after a backup as `plan` says: the settings
/// step is recorded right before the first write (with `expect`, only while
/// the latest step is still the one that took `expect`); a record that
/// fails writes nothing. With `agreed`, what the player was shown: the files
/// to be deleted (any other set refuses before anything is taken) and what
/// is done about the settings new in the installed build with `pg` (when it
/// would be otherwise, nothing is taken or written).
pub(super) fn restore_inside(
    state_file: &Path,
    inside: &ncp_host::ut99::boundary::Closed<'_>,
    id: &str,
    (now, limit): (chrono::DateTime<Utc>, &dyn Fn() -> usize),
    plan: Option<&Plan<'_>>,
    (pg, agreed): (Option<&Index>, Option<&Agreed<'_>>),
    expect: Option<&str>,
) -> Restoring {
    if agreed.is_some_and(|a| pg_values_now(inside, id, pg).is_some_and(|now| now != a.pg_values)) {
        return Restoring::PgValuesChanged;
    }
    let root = inside.root();
    let mut under_way = None;
    let mut gone = false;
    let mut writing = |taken: Option<&str>| {
        match begin(
            state_file,
            root,
            taken,
            &all_files(),
            StepKind::Replaces,
            expect,
        ) {
            Ok(step) => under_way = Some(step),
            Err(NotBegun::StepChanged) => {
                gone = true;
                return Err(UNDO_STEP_CHANGED.to_string());
            }
            Err(NotBegun::Failed(e)) => return Err(super::install::not_noted(&e)),
        }
        Ok(())
    };
    let removes = agreed.map(|a| a.removes);
    let done = backup::restore_onto(inside, id, now, limit, plan, pg, removes, &mut writing);
    if gone {
        return Restoring::StepChanged;
    }
    Restoring::done(done, under_way)
}

/// What a restore of the backup `id` would do now about the settings new in
/// the installed build with `pg` ([`pg_values`]); `None` when the backup or
/// the installed build can't be read (the restore itself then says why).
fn pg_values_now(
    inside: &ncp_host::ut99::boundary::Closed<'_>,
    id: &str,
    pg: Option<&Index>,
) -> Option<Option<PgValues>> {
    let installed = match inside.record() {
        Some(record) => record.clone(),
        None => BuildRecord::load(&inside.game()).ok()?,
    };
    let source = backup::list(inside.root())
        .ok()?
        .into_iter()
        .find(|b| b.id == id)?;
    Some(pg_values(&source.new_settings(&installed, pg)))
}

/// Settle the step with what the restore changed and answer the tab: a
/// restore that put anything back, all of it or part, is the latest step;
/// one that changed nothing leaves the step before it. Once a file
/// changed, the answer keeps what was done whatever the bookkeeping says.
fn finish_restore(
    state_file: &Path,
    root: &Path,
    id: &str,
    restoring: Restoring,
    index_for: ListFor,
) -> Result<Ut99Restored, Ut99RestoreRefusal> {
    // The caller holds the install slot.
    let list = || list_at(state_file, root, Some(&CallerHolds), index_for);
    let (done, under_way) = match restoring {
        Restoring::Done(done) => *done,
        Restoring::StepChanged => {
            tracing::info!(from = %id, "undo refused: the latest settings step is another one");
            return Err(Ut99RestoreRefusal {
                step_changed: Some(Box::new(list()?)),
                ..Ut99RestoreRefusal::from(UNDO_STEP_CHANGED.to_string())
            });
        }
        Restoring::PgValuesChanged => {
            tracing::info!(from = %id, "restore refused: what it does about new settings changed since it was asked");
            return Err(Ut99RestoreRefusal {
                pg_values_changed: true,
                list: list()
                    .inspect_err(|e| tracing::warn!(error = %e, "the backups couldn't be listed after a refused restore"))
                    .ok()
                    .map(Box::new),
                ..Ut99RestoreRefusal::from(PG_VALUES_CHANGED.to_string())
            });
        }
    };
    let changed: Vec<&str> = match &done {
        Ok(done) => done
            .restored
            .iter()
            .chain(&done.removed)
            .map(String::as_str)
            .collect(),
        Err(BackupError::PartWay(stop)) => stop.restored.iter().map(String::as_str).collect(),
        Err(_) => Vec::new(),
    };
    let unrecorded = under_way.and_then(|step| step.settle(&changed).err());
    match done {
        Ok(done) => {
            let (pg_added, pg_not_added) = match done.new_settings {
                NewSettings::SameBuild => (Vec::new(), None),
                NewSettings::Added(keys) => (keys, None),
                NewSettings::NoList => (Vec::new(), Some(NotAdded::NoList)),
                NewSettings::NoRecord => (Vec::new(), Some(NotAdded::NoRecord)),
            };
            tracing::info!(
                from = %id,
                backup = ?done.backup,
                restored = ?done.restored,
                removed = ?done.removed,
                pruned = ?done.pruned,
                already = done.already,
                pg_added = pg_added.len(),
                pg_not_added = ?pg_not_added,
                "settings backup restored"
            );
            let mut notes = done.notes;
            notes.extend(unrecorded);
            let list = list()
                .inspect_err(|e| tracing::warn!(error = %e, "the backups couldn't be listed after the restore"))
                .ok();
            Ok(Ut99Restored {
                backup: done.backup,
                restored: done.restored,
                removed: done.removed,
                pruned: done.pruned,
                notes,
                already: done.already,
                pg_added,
                pg_not_added,
                list,
            })
        }
        Err(e) => {
            tracing::warn!(from = %id, error = %e, "settings backup restore refused or stopped");
            if matches!(e, BackupError::RemovalsChanged { .. }) {
                return Err(Ut99RestoreRefusal {
                    removals_changed: true,
                    list: list()
                        .inspect_err(|e| tracing::warn!(error = %e, "the backups couldn't be listed after a refused restore"))
                        .ok()
                        .map(Box::new),
                    ..Ut99RestoreRefusal::from(e)
                });
            }
            let mut refusal = Ut99RestoreRefusal::from(e);
            if let Some(note) = unrecorded {
                refusal.message = format!("{} {note}", refusal.message);
            }
            Err(refusal)
        }
    }
}

#[cfg(test)]
mod tests;
