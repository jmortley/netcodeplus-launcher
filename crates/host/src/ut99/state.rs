//! Persisted state of the UT99 tab.
//!
//! Kept in a file of its own, [`STATE_FILE`], next to the launcher's
//! `state.json`, so the UT4 code never reads or writes it and a UT4 save can
//! never undo a UT99 one. Written whole and atomically, like `state.json`,
//! and every field defaults, so a file written by an older build loads.

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::backup::{Build, Keys};
use crate::error::{Result, StateError};

/// File name of the UT99 state, next to the launcher's `state.json`.
pub const STATE_FILE: &str = "ut99-state.json";

/// The OldUnreal patch build an install was last built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledBuild {
    /// OldUnreal's release tag (e.g. `"v469f-rc7"`).
    pub tag: String,
    /// Which architecture's archive was installed.
    pub arch: Arch,
    /// SHA-256 of that archive. An update is due when the build the manifest
    /// selects for this player has a different digest, which also covers a
    /// switch of channel or architecture.
    pub sha256: Sha256Digest,
}

/// The two boxes as they stood when a build was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildOptions {
    /// [`Ut99State::testing_channel`] at that time.
    pub testing_channel: bool,
    /// [`Ut99State::prefer_32bit`] at that time.
    pub prefer_32bit: bool,
}

/// What the UT99 tab remembers between runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ut99State {
    /// Root of the install the launcher created. `None` until the player
    /// installs the game from the tab; the launcher only ever manages an
    /// install it made itself.
    #[serde(default)]
    pub install_path: Option<PathBuf>,

    /// The testing box: follow the build being tried before it is approved
    /// for everyone, when there is one. Off by default.
    #[serde(default)]
    pub testing_channel: bool,

    /// Use the 32-bit build even on a machine that can run the 64-bit one, for
    /// the rare setup where the 64-bit build will not start. Off by default.
    #[serde(default)]
    pub prefer_32bit: bool,

    /// The patch build the install is on. `None` before the first install.
    #[serde(default)]
    pub installed_build: Option<InstalledBuild>,

    /// SHA-256 of the settings preset written into this install when it was
    /// first built. `None` when no preset was written (no install yet, or the
    /// manifest named none then). Kept through updates, which carry the
    /// preset's files over as the player's.
    #[serde(default)]
    pub preset_applied: Option<Sha256Digest>,

    /// Replay floor of the UT99 manifest: the highest sequence accepted from
    /// it. Kept apart from the UT4 manifest's floor because the two manifests
    /// are published independently, each with its own counter.
    #[serde(default)]
    pub highest_manifest_sequence: u64,

    /// The mouse DPI the player last used in the tab's mouse row. `None`
    /// until they set one; a state file from before the row loads as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse_dpi: Option<u32>,

    /// Ask Windows to run the game at high priority when the tab starts it.
    /// On by default, and a state file from before the box loads as on.
    #[serde(default = "on")]
    pub high_priority: bool,

    /// The latest step that changed the settings files (an import, Restore
    /// PG settings, a restore, a clean reinstall) with the backup it took
    /// first. `None` when that step took none, after Dismiss, and before
    /// any; a state file from before backups loads as `None`. While
    /// [`Ut99State::pending_step`] names the same install, that one is the
    /// latest step instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_settings_step: Option<SettingsStep>,

    /// A settings step under way: recorded before its first change to a
    /// settings file, settled into [`Ut99State::last_settings_step`] once it
    /// is known whether it changed any. One still here after a restart
    /// stopped before that was known. Boxed: the state stays small while
    /// none is under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_step: Option<Box<PendingStep>>,

    /// Lines of the tab's top note the player dismissed. A state file from
    /// before the button loads as nothing dismissed. Boxed: the state is
    /// moved by value and stays small while nothing is dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed: Option<Box<Dismissed>>,

    /// How many settings backups are kept; 0: no backup without asking.
    /// Read only through [`Ut99State::backs_up_automatically`] and
    /// [`Ut99State::backups_limit`]. A state file without it loads as
    /// [`DEFAULT_BACKUPS_KEPT`].
    #[serde(
        default = "default_backups_kept",
        deserialize_with = "capped_backups_kept"
    )]
    pub backups_kept: u32,

    /// PG's values owed to the settings files carried into another build by
    /// an update or Restore previous build: written right before the switch,
    /// cleared once added, or when they can never be (see [`OwedFill`]).
    /// Boxed: the state stays small while none is owed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owed_fill: Option<Box<OwedFill>>,
}

/// The step that carried the settings files into another build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillStep {
    /// An update, to another tag or architecture.
    Update,
    /// Restore previous build.
    RestorePrevious,
}

/// PG's values owed to the settings files carried from the build `from`
/// into the build `to` at `root`: each setting in PG's list for `to`, not
/// among `from_keys` and absent from a file gets PG's value. Applied once
/// `to` is the build in use; a root that went back to another build owes
/// nothing. Without `from_keys` nothing can be added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedFill {
    /// The install root.
    pub root: PathBuf,
    /// What carried the files.
    pub step: FillStep,
    /// The build the files came from.
    pub from: Build,
    /// The build they were carried into.
    pub to: Build,
    /// The setting names recorded for `from` ([`KEY_SETS_FILE`]); `None`
    /// when none were.
    pub from_keys: Option<Keys>,
    /// The settings files (`User.ini`, …) still owed the fill: the ones
    /// carried into `to` and not replaced since. `None`: all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<BTreeSet<String>>,
    /// The fill owed before the switch to `to` began: owed again when that
    /// switch does not happen (it fails or is undone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior: Option<Box<OwedFill>>,
}

/// The latest settings step ([`Ut99State::last_settings_step`]): the install
/// it ran on and the backup it took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsStep {
    /// The install root the step ran on.
    pub root: PathBuf,
    /// The backup's folder name.
    pub backup: String,
}

/// A settings step under way ([`Ut99State::pending_step`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingStep {
    /// The install root the step runs on.
    pub root: PathBuf,
    /// The backup taken before its first change; `None`: it took none.
    pub backup: Option<String>,
    /// The latest step before it, in effect again when it changes nothing.
    pub before: Option<SettingsStep>,
    /// The settings files it may change, by name: once it stopped without
    /// saying which it changed, each of them may have.
    #[serde(default)]
    pub files: BTreeSet<String>,
    /// It swaps the game folder (a clean reinstall): the recovery of an
    /// interrupted switch settles it by which tree ends up in use.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub switch: bool,
    /// For a step that swaps the game folder, the mark of the tree it puts
    /// in use: the nonce in that tree's sentinel ([`super::switch::sentinel`]),
    /// read once it is built. With no switch journal left, the step happened
    /// exactly when the tree in use holds it. `None`: none could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// Dismiss hid it: nothing is offered to undo it, and once settled it
    /// stays hidden. The record itself stays for its settling.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
    /// It edits some settings in its files and keeps every other line
    /// (an import, Use PG's value for all): PG's values still owed to
    /// settings new in the build stay owed to those files. `false`: it puts
    /// whole files in place or removes them, and what is owed to them is
    /// dropped; a record written before this field reads so, which never
    /// adds a value to a file a restore put back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edit: bool,
}

/// How a settings step changes the files it names ([`Ut99State::begin_step`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// It puts whole files in place or removes them.
    Replaces,
    /// It edits some settings and keeps every other line.
    Edits,
    /// It swaps the game folder ([`PendingStep::switch`]).
    Swaps,
}

impl PendingStep {
    /// `other` records the same step, whether or not either was dismissed.
    fn same(&self, other: &Self) -> bool {
        self.root == other.root
            && self.backup == other.backup
            && self.before == other.before
            && self.files == other.files
            && self.switch == other.switch
            && self.tree == other.tree
            && self.edit == other.edit
    }

    /// The step as the latest one, unless it took no backup or was
    /// dismissed.
    fn shown(&self) -> Option<SettingsStep> {
        let backup = self.backup.clone().filter(|_| !self.dismissed)?;
        Some(SettingsStep {
            root: self.root.clone(),
            backup,
        })
    }
}

/// The top note's line about old INI files.
pub const LINE_OLD_INI: &str = "old-ini";
/// The top note's line about capping the frame rate in the graphics driver.
pub const LINE_FRAME_DRIVER: &str = "frame-driver";

/// Dismissed lines of the top note, for the install root they were
/// dismissed for: another root shows them all again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dismissed {
    /// [`Ut99State::install_path`] when they were dismissed.
    pub install_path: Option<PathBuf>,
    /// The line ids: [`LINE_OLD_INI`], [`LINE_FRAME_DRIVER`].
    pub lines: BTreeSet<String>,
}

/// `line` is an id of a line the top note can hide through
/// [`Ut99State::dismiss`].
pub fn dismissable(line: &str) -> bool {
    line == LINE_OLD_INI || line == LINE_FRAME_DRIVER
}

/// How many settings backups are kept unless the player sets another number.
pub const DEFAULT_BACKUPS_KEPT: u32 = 20;

/// The most settings backups the player can ask to keep.
pub const MOST_BACKUPS_KEPT: u32 = 100;

fn default_backups_kept() -> u32 {
    DEFAULT_BACKUPS_KEPT
}

/// A stored number above [`MOST_BACKUPS_KEPT`] reads as it.
fn capped_backups_kept<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<u32, D::Error> {
    u32::deserialize(d).map(|n| n.min(MOST_BACKUPS_KEPT))
}

/// Serde default of the boxes that start ticked.
fn on() -> bool {
    true
}

impl Default for Ut99State {
    fn default() -> Self {
        Self {
            install_path: None,
            testing_channel: false,
            prefer_32bit: false,
            installed_build: None,
            preset_applied: None,
            highest_manifest_sequence: 0,
            mouse_dpi: None,
            high_priority: true,
            last_settings_step: None,
            pending_step: None,
            dismissed: None,
            backups_kept: DEFAULT_BACKUPS_KEPT,
            owed_fill: None,
        }
    }
}

impl Ut99State {
    /// The launcher backs the settings files up before it changes them,
    /// without asking.
    #[must_use]
    pub fn backs_up_automatically(&self) -> bool {
        self.backups_kept > 0
    }

    /// How many backups are kept: the player's number, or with 0 (no
    /// automatic backup, but one the player asks for is still made) the
    /// default.
    #[must_use]
    pub fn backups_limit(&self) -> usize {
        let kept = if self.backups_kept > 0 {
            self.backups_kept
        } else {
            DEFAULT_BACKUPS_KEPT
        };
        kept as usize
    }

    /// The backup of the latest settings step on the install at `root`, the
    /// one Undo puts back: a step under way there counts as done (none when
    /// it took no backup or was dismissed), so no older step is ever
    /// offered while it is not known whether its files changed. `None` when
    /// the latest step took none, or ran on another install.
    #[must_use]
    pub fn settings_step(&self, root: &Path) -> Option<&str> {
        match self.pending_step.as_deref().filter(|p| p.root == root) {
            Some(pending) => pending.backup.as_deref().filter(|_| !pending.dismissed),
            None => self
                .last_settings_step
                .as_ref()
                .filter(|s| s.root == root)
                .map(|s| s.backup.as_str()),
        }
    }

    /// The latest step as it stands, a step under way counting as done.
    fn step_in_effect(&self) -> Option<SettingsStep> {
        match self.pending_step.as_deref() {
            Some(pending) => pending.shown(),
            None => self.last_settings_step.clone(),
        }
    }

    /// Record a settings step about to change the settings files `files`
    /// of the install at `root`, with the backup `backup` it took first
    /// (`None`: none), before it changes any, changing them as `kind`
    /// says; [`StepKind::Swaps`] with `tree` for one that swaps the game
    /// folder ([`PendingStep::tree`]). A step still recorded as under way
    /// counts as done. Returns the record, for [`Ut99State::settle_step`].
    pub fn begin_step(
        &mut self,
        root: &Path,
        backup: Option<String>,
        files: BTreeSet<String>,
        kind: StepKind,
        tree: Option<String>,
    ) -> PendingStep {
        let pending = PendingStep {
            root: root.to_path_buf(),
            backup,
            before: self.step_in_effect(),
            files,
            switch: kind == StepKind::Swaps,
            tree,
            dismissed: false,
            edit: kind == StepKind::Edits,
        };
        self.pending_step = Some(Box::new(pending.clone()));
        pending
    }

    /// Settle the step `pending` began: with `changed` (it changed a
    /// settings file, or may have) it is the latest step, its backup the
    /// one Undo offers unless it was dismissed meanwhile; otherwise the
    /// step before it is in effect again. Returns `false`, changing
    /// nothing, when the record names another step by now (a newer one
    /// began).
    pub fn settle_step(&mut self, pending: &PendingStep, changed: bool) -> bool {
        let Some(now) = self.pending_step.take_if(|now| now.same(pending)) else {
            return false;
        };
        self.last_settings_step = if changed {
            now.shown()
        } else {
            now.before.clone()
        };
        true
    }

    /// The step under way on the install at `root`, if any.
    #[must_use]
    pub fn step_under_way(&self, root: &Path) -> Option<&PendingStep> {
        self.pending_step.as_deref().filter(|p| p.root == root)
    }

    /// Hide the latest settings step on the install at `root` when it is
    /// the one that took the backup `id`: nothing is offered to undo until
    /// the next one. A step under way stays recorded, marked as dismissed,
    /// so it is still settled. Returns whether it was the latest.
    pub fn forget_step(&mut self, root: &Path, id: &str) -> bool {
        if self.settings_step(root) != Some(id) {
            return false;
        }
        match self.pending_step.as_deref_mut().filter(|p| p.root == root) {
            Some(pending) => pending.dismissed = true,
            None => self.last_settings_step = None,
        }
        true
    }

    /// Note that a settings step that is already over ran on the install at
    /// `root`, with the backup `backup` it took first, or none.
    pub fn set_settings_step(&mut self, root: &Path, backup: Option<String>) {
        self.pending_step = None;
        self.last_settings_step = backup.map(|backup| SettingsStep {
            root: root.to_path_buf(),
            backup,
        });
    }

    /// The lines dismissed for the install recorded now.
    pub fn dismissed_lines(&self) -> BTreeSet<String> {
        self.dismissed
            .as_ref()
            .filter(|d| d.install_path == self.install_path)
            .map(|d| d.lines.clone())
            .unwrap_or_default()
    }

    /// Dismiss `line` for the install recorded now. Returns `false`,
    /// changing nothing, for an id the note has no such line for.
    pub fn dismiss(&mut self, line: &str) -> bool {
        if !dismissable(line) {
            return false;
        }
        let mut lines = self.dismissed_lines();
        lines.insert(line.to_string());
        self.dismissed = Some(Box::new(Dismissed {
            install_path: self.install_path.clone(),
            lines,
        }));
        true
    }

    /// Advance the UT99 manifest replay floor to `sequence` when it exceeds
    /// the highest previously accepted, returning `true` if the floor moved.
    pub fn record_manifest_sequence(&mut self, sequence: u64) -> bool {
        if sequence > self.highest_manifest_sequence {
            self.highest_manifest_sequence = sequence;
            true
        } else {
            false
        }
    }
}

/// Read the UT99 state from `path` ([`STATE_FILE`]). No file is a fresh
/// state.
///
/// # Errors
///
/// [`StateError::Io`] when the file can't be read for another reason than
/// not being there, [`StateError::Json`] when it is not a UT99 state.
pub fn read(path: &Path) -> Result<Ut99State> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Ut99State::default()),
        Err(e) => Err(StateError::Io(e)),
    }
}

/// Write `state` to `path` ([`STATE_FILE`]) atomically: a temp file in the same
/// folder, flushed, then renamed over the old file, so a crash leaves either
/// the old state or the new one.
///
/// # Errors
///
/// [`StateError::NoParentDir`] for a path without a folder, [`StateError::Io`]
/// for any I/O error.
pub fn write(path: &Path, state: &Ut99State) -> Result<()> {
    write_json(path, &serde_json::to_vec_pretty(state)?)
}

/// Write `json` to `path` atomically, as [`write`] does.
fn write_json(path: &Path, json: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| StateError::NoParentDir(path.to_path_buf()))?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(json)?;
    super::commit::finish(tmp)?
        .persist(path)
        .map_err(|e| StateError::Io(e.error))?;
    Ok(())
}

/// File name of the setting names of PG's settings lists the launcher
/// verified, next to [`STATE_FILE`]: the source of what is new in a build
/// when the build switched from is no longer named by the manifest.
pub const KEY_SETS_FILE: &str = "ut99-pg-keys.json";

/// How many builds' setting names [`KeySets`] keeps, the most recently
/// verified first: the build in use, the previous one and the next ones
/// tried.
pub const KEY_SETS_KEPT: usize = 4;

/// The setting names of PG's verified settings list per build tag, the most
/// recently verified first ([`KEY_SETS_FILE`]). Names only, no values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeySets {
    /// (tag, names), at most [`KEY_SETS_KEPT`].
    #[serde(default)]
    pub builds: Vec<(String, Keys)>,
}

impl KeySets {
    /// The names recorded for the build `tag`.
    #[must_use]
    pub fn of(&self, tag: &str) -> Option<&Keys> {
        self.builds.iter().find(|(t, _)| t == tag).map(|(_, k)| k)
    }

    /// Record `keys` as the names of the build `tag`, first; the oldest
    /// beyond [`KEY_SETS_KEPT`] go. Whether anything changed.
    pub fn remember(&mut self, tag: &str, keys: Keys) -> bool {
        if self
            .builds
            .first()
            .is_some_and(|(t, k)| t == tag && *k == keys)
        {
            return false;
        }
        self.builds.retain(|(t, _)| t != tag);
        self.builds.insert(0, (tag.to_string(), keys));
        self.builds.truncate(KEY_SETS_KEPT);
        true
    }
}

/// Read [`KeySets`] from `path` ([`KEY_SETS_FILE`]). No file: none.
///
/// # Errors
///
/// As [`read`].
pub fn read_key_sets(path: &Path) -> Result<KeySets> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(KeySets::default()),
        Err(e) => Err(StateError::Io(e)),
    }
}

/// Write `sets` to `path` ([`KEY_SETS_FILE`]) atomically, compact.
///
/// # Errors
///
/// As [`write`].
pub fn write_key_sets(path: &Path, sets: &KeySets) -> Result<()> {
    write_json(path, &serde_json::to_vec(sets)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        (dir, path)
    }

    fn sample() -> Ut99State {
        Ut99State {
            install_path: Some("D:/Games/PG-UT99".into()),
            testing_channel: true,
            prefer_32bit: true,
            installed_build: Some(InstalledBuild {
                tag: "v469f-rc7".to_string(),
                arch: Arch::WindowsX86,
                sha256: Sha256Digest::from_bytes([7; 32]),
            }),
            preset_applied: Some(Sha256Digest::from_bytes([8; 32])),
            highest_manifest_sequence: 41,
            mouse_dpi: Some(1600),
            high_priority: false,
            last_settings_step: None,
            pending_step: None,
            dismissed: Some(Box::new(Dismissed {
                install_path: Some("D:/Games/PG-UT99".into()),
                lines: [LINE_OLD_INI.to_string()].into(),
            })),
            backups_kept: 3,
            owed_fill: None,
        }
    }

    #[test]
    fn replay_floor_only_moves_up() {
        let mut state = Ut99State::default();
        assert!(state.record_manifest_sequence(2));
        assert!(!state.record_manifest_sequence(2));
        assert!(!state.record_manifest_sequence(1));
        assert_eq!(state.highest_manifest_sequence, 2);
    }

    fn files(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    /// While a step is under way, Undo offers its backup or none, never the
    /// step before; it settles into the latest step, or back to the one
    /// before when it changed nothing.
    #[test]
    fn a_step_under_way_hides_the_older_one_until_it_settles() {
        let root = Path::new("D:/Games/PG-UT99");
        let mut s = Ut99State::default();
        s.set_settings_step(root, Some("A".into()));

        let b = s.begin_step(
            root,
            Some("B".into()),
            files(&["User.ini"]),
            StepKind::Replaces,
            None,
        );
        assert_eq!(s.settings_step(root), Some("B"));
        let unchanged = s.clone();
        assert!(s.settle_step(&b, false));
        assert_eq!(s.settings_step(root), Some("A"), "nothing changed: A again");
        assert!(s.pending_step.is_none());
        assert!(!s.settle_step(&b, true), "settled once");

        let mut s = unchanged;
        assert!(s.settle_step(&b, true));
        assert_eq!(s.settings_step(root), Some("B"));

        // Without a backup: nothing is offered while under way, nor after.
        let none = s.begin_step(root, None, files(&["User.ini"]), StepKind::Replaces, None);
        assert_eq!(s.settings_step(root), None);
        let mut kept = s.clone();
        assert!(kept.settle_step(&none, false));
        assert_eq!(kept.settings_step(root), Some("B"));
        assert!(s.settle_step(&none, true));
        assert_eq!(s.settings_step(root), None);
    }

    /// A step left under way counts as done for the next one: its "before"
    /// is that step, never the older one.
    #[test]
    fn a_step_left_under_way_counts_as_done_for_the_next() {
        let root = Path::new("D:/Games/PG-UT99");
        let mut s = Ut99State::default();
        s.set_settings_step(root, Some("A".into()));
        let _left = s.begin_step(
            root,
            Some("B".into()),
            files(&["User.ini"]),
            StepKind::Replaces,
            None,
        );
        let c = s.begin_step(
            root,
            Some("C".into()),
            files(&["User.ini"]),
            StepKind::Replaces,
            None,
        );
        assert!(s.settle_step(&c, false));
        assert_eq!(s.settings_step(root), Some("B"));

        let mut s = Ut99State::default();
        s.set_settings_step(root, Some("A".into()));
        let _left = s.begin_step(root, None, BTreeSet::new(), StepKind::Swaps, None);
        let c = s.begin_step(
            root,
            Some("C".into()),
            files(&["User.ini"]),
            StepKind::Replaces,
            None,
        );
        assert!(s.settle_step(&c, false));
        assert_eq!(s.settings_step(root), None, "never A");
    }

    /// Dismiss only hides a step under way: the record stays, is still
    /// settled, and stays hidden once settled; the dismissal of one step
    /// never hides a later one.
    #[test]
    fn dismiss_hides_a_step_under_way_without_dropping_it() {
        let root = Path::new("D:/Games/PG-UT99");
        let mut s = Ut99State::default();
        s.set_settings_step(root, Some("A".into()));
        let b = s.begin_step(
            root,
            Some("B".into()),
            files(&["User.ini"]),
            StepKind::Replaces,
            None,
        );
        assert!(!s.forget_step(root, "A"), "not the latest");
        assert!(s.forget_step(root, "B"));
        assert_eq!(s.settings_step(root), None);
        assert!(s.step_under_way(root).is_some_and(|p| p.dismissed));
        let mut unchanged = s.clone();
        assert!(s.settle_step(&b, true));
        assert_eq!(s.settings_step(root), None, "still hidden once settled");
        assert!(s.pending_step.is_none());
        // It changed nothing: the step before it is back.
        assert!(unchanged.settle_step(&b, false));
        assert_eq!(unchanged.settings_step(root), Some("A"));

        // A dismissed, then B: B's line shows.
        let mut s = Ut99State::default();
        s.set_settings_step(root, Some("A".into()));
        assert!(s.forget_step(root, "A"));
        let b = s.begin_step(
            root,
            Some("B".into()),
            files(&["User.ini"]),
            StepKind::Replaces,
            None,
        );
        assert_eq!(s.settings_step(root), Some("B"));
        assert!(s.settle_step(&b, true));
        assert_eq!(s.settings_step(root), Some("B"));
        // Another install sees none of it.
        assert_eq!(s.settings_step(Path::new("E:/other")), None);
    }

    #[test]
    fn a_step_under_way_reads_back() {
        let (_dir, path) = file();
        let mut s = sample();
        s.begin_step(
            Path::new("D:/Games/PG-UT99"),
            Some("B".into()),
            files(&["User.ini"]),
            StepKind::Swaps,
            Some("0123456789abcdef0123456789abcdef".into()),
        );
        write(&path, &s).unwrap();
        assert_eq!(read(&path).unwrap(), s);
        // An edit step reads back as one.
        let mut s = sample();
        let edit = s.begin_step(
            Path::new("D:/Games/PG-UT99"),
            None,
            files(&["User.ini"]),
            StepKind::Edits,
            None,
        );
        assert!(edit.edit && !edit.switch);
        write(&path, &s).unwrap();
        assert_eq!(read(&path).unwrap(), s);
    }

    /// A record written before steps said how they change their files
    /// reads as one that puts whole files in place.
    #[test]
    fn a_step_recorded_without_its_kind_reads_as_whole_files() {
        let old = r#"{"root":"D:/Games/PG-UT99","backup":"B","before":null,"files":["User.ini"]}"#;
        let step: PendingStep = serde_json::from_str(old).unwrap();
        assert!(!step.edit && !step.switch);
        let mut s = Ut99State::default();
        let replaced = s.begin_step(
            Path::new("D:/Games/PG-UT99"),
            Some("B".into()),
            files(&["User.ini"]),
            StepKind::Replaces,
            None,
        );
        assert_eq!(replaced, step);
        assert!(!serde_json::to_string(&replaced).unwrap().contains("edit"));
    }

    #[test]
    fn written_state_reads_back_equal() {
        let (_dir, path) = file();
        write(&path, &sample()).unwrap();
        assert_eq!(read(&path).unwrap(), sample());
    }

    #[test]
    fn no_file_is_the_default_state() {
        let (_dir, path) = file();
        assert_eq!(read(&path).unwrap(), Ut99State::default());
        assert!(!path.exists(), "reading creates nothing");
    }

    #[test]
    fn unknown_fields_from_a_newer_launcher_are_ignored() {
        let (_dir, path) = file();
        fs::write(
            &path,
            r#"{"install_path":"D:/Games/PG-UT99","added_later":1}"#,
        )
        .unwrap();
        assert_eq!(
            read(&path).unwrap().install_path,
            Some("D:/Games/PG-UT99".into())
        );
    }

    #[test]
    fn mouse_dpi_is_optional_both_ways() {
        let (_dir, path) = file();
        fs::write(&path, r#"{"testing_channel":true}"#).unwrap();
        let state = read(&path).unwrap();
        assert_eq!(state.mouse_dpi, None);
        write(&path, &state).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(json.get("mouse_dpi").is_none());
    }

    #[test]
    fn high_priority_is_on_by_default_and_in_a_file_from_before_the_box() {
        assert!(Ut99State::default().high_priority);
        let (_dir, path) = file();
        fs::write(
            &path,
            r#"{"install_path":"D:/Games/PG-UT99","mouse_dpi":800}"#,
        )
        .unwrap();
        assert!(read(&path).unwrap().high_priority);
    }

    #[test]
    fn twenty_backups_are_kept_by_default_and_in_a_file_from_before_the_number() {
        assert_eq!(Ut99State::default().backups_kept, DEFAULT_BACKUPS_KEPT);
        let (_dir, path) = file();
        fs::write(&path, r#"{"install_path":"D:/Games/PG-UT99"}"#).unwrap();
        assert_eq!(read(&path).unwrap().backups_kept, 20);
        // The old box's field, ticked or not, is ignored.
        fs::write(&path, r#"{"auto_backup":false}"#).unwrap();
        let old = read(&path).unwrap();
        assert_eq!(old.backups_kept, 20);
        assert!(old.backs_up_automatically());
    }

    #[test]
    fn a_stored_number_above_the_most_reads_as_the_most() {
        let (_dir, path) = file();
        fs::write(&path, r#"{"backups_kept":5000}"#).unwrap();
        assert_eq!(read(&path).unwrap().backups_kept, 100);
        fs::write(&path, r#"{"backups_kept":100}"#).unwrap();
        assert_eq!(read(&path).unwrap().backups_limit(), 100);
    }

    #[test]
    fn zero_backs_nothing_up_by_itself_and_keeps_the_default() {
        let none = Ut99State {
            backups_kept: 0,
            ..Ut99State::default()
        };
        assert!(!none.backs_up_automatically());
        assert_eq!(none.backups_limit(), 20);
        let three = Ut99State {
            backups_kept: 3,
            ..Ut99State::default()
        };
        assert!(three.backs_up_automatically());
        assert_eq!(three.backups_limit(), 3);
    }

    #[test]
    fn high_priority_off_reads_back_off() {
        let (_dir, path) = file();
        let state = Ut99State {
            high_priority: false,
            ..Ut99State::default()
        };
        write(&path, &state).unwrap();
        assert!(!read(&path).unwrap().high_priority);
        write(&path, &Ut99State::default()).unwrap();
        assert!(read(&path).unwrap().high_priority);
    }

    #[test]
    fn a_file_from_before_the_dismiss_button_has_nothing_dismissed() {
        let (_dir, path) = file();
        fs::write(&path, r#"{"install_path":"D:/Games/PG-UT99"}"#).unwrap();
        let state = read(&path).unwrap();
        assert_eq!(state.dismissed, None);
        assert!(state.dismissed_lines().is_empty());
    }

    #[test]
    fn dismissed_lines_count_only_for_the_install_they_were_dismissed_for() {
        let mut state = Ut99State {
            install_path: Some("D:/Games/PG-UT99".into()),
            ..Ut99State::default()
        };
        assert!(state.dismiss(LINE_OLD_INI));
        assert!(state.dismiss(LINE_FRAME_DRIVER));
        assert_eq!(state.dismissed_lines().len(), 2);
        state.install_path = Some("E:/UT99".into());
        assert!(state.dismissed_lines().is_empty());
        // A dismiss for the new root starts afresh.
        assert!(state.dismiss(LINE_OLD_INI));
        assert_eq!(state.dismissed_lines(), [LINE_OLD_INI.to_string()].into());
    }

    #[test]
    fn only_known_lines_can_be_dismissed() {
        let mut state = Ut99State::default();
        for bad in ["", "frame", "Old-ini", "step:20261220-191600"] {
            assert!(!state.dismiss(bad), "{bad}");
        }
        assert_eq!(state, Ut99State::default());
    }

    #[test]
    fn a_damaged_file_is_an_error_not_a_fresh_start() {
        let (_dir, path) = file();
        fs::write(&path, b"{").unwrap();
        assert!(matches!(read(&path), Err(StateError::Json(_))));
    }
}
