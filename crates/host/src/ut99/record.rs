//! The record a built game tree carries about itself.
//!
//! Every tree the launcher builds has a [`RECORD_FILE`] at its root naming the
//! patch build it was made from and every file the launcher put there. That
//! list is what tells the launcher's files from the player's: when a tree is
//! replaced by a newer build, anything in the old tree that is not on its list
//! (settings, downloaded maps, the player's own mods) is the player's and is
//! carried over, and everything on it is dropped with the old build.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};

use super::state::BuildOptions;
use crate::fs_util::annotate;

/// Name of the record file at the root of a built tree.
pub const RECORD_FILE: &str = "launcher-build.json";

/// Name of the file at the root of the game in use in which the launcher
/// notes what it placed there after the build ([`BuildRecord::note_placed`]).
/// Apart from [`RECORD_FILE`] so that a note never changes the record,
/// whose file stands for the tree on disk.
pub const PLACED_FILE: &str = "launcher-placed.json";

/// The files the launcher itself writes at the root of a tree it builds,
/// which are about the tree and not part of the game: the record, the
/// staging sentinel ([`super::switch::SENTINEL`], a random nonce written
/// before the build starts, so it differs on every build) and the notes of
/// what it placed ([`PLACED_FILE`]). A tree's [`BuildRecord::files`] may
/// list the sentinel (the switch reads `files` for what the build owns),
/// but no marker is ever in [`BuildRecord::hashes`], in PG's published file
/// list, or in what Verify reports, and none is ever the player's. Compared
/// without regard to ASCII case. The temporary file a record is written to
/// first ([`BuildRecord::save`]) counts as one too ([`is_launcher_marker`]).
pub const LAUNCHER_MARKERS: [&str; 3] = [RECORD_FILE, super::switch::SENTINEL, PLACED_FILE];

/// Start of the name of the temporary file a record is written to before
/// it is moved over [`RECORD_FILE`]; [`RECORD_TEMP_RANDOM`] letters or
/// digits and [`RECORD_TEMP_SUFFIX`] follow.
const RECORD_TEMP_PREFIX: &str = "launcher-build.json.";

/// End of the name of a record's temporary file.
const RECORD_TEMP_SUFFIX: &str = ".tmp";

/// How many random letters or digits are in the name of a record's
/// temporary file.
const RECORD_TEMP_RANDOM: usize = 6;

/// Whether `relative` (a `/`-separated path from a tree's root) is one of
/// [`LAUNCHER_MARKERS`], or a temporary file of [`BuildRecord::save`] at
/// the root that a stop left behind.
#[must_use]
pub fn is_launcher_marker(relative: &str) -> bool {
    LAUNCHER_MARKERS
        .iter()
        .any(|marker| relative.eq_ignore_ascii_case(marker))
        || is_record_temp(relative)
}

/// Whether `relative` is named as [`BuildRecord::save`] names its
/// temporary file, at the root of a tree. Compared without regard to ASCII
/// case.
fn is_record_temp(relative: &str) -> bool {
    let random = RECORD_TEMP_PREFIX.len()..RECORD_TEMP_PREFIX.len() + RECORD_TEMP_RANDOM;
    relative.len() == random.end + RECORD_TEMP_SUFFIX.len()
        && relative
            .get(..random.start)
            .is_some_and(|p| p.eq_ignore_ascii_case(RECORD_TEMP_PREFIX))
        && relative
            .get(random.end..)
            .is_some_and(|s| s.eq_ignore_ascii_case(RECORD_TEMP_SUFFIX))
        && relative.as_bytes()[random]
            .iter()
            .all(u8::is_ascii_alphanumeric)
}

/// Recorded files the game or the player rewrites: `UnrealEd.ini`, which the
/// game rewrites on exit and a map maker edits, and `mplaynow.ini`, the
/// settings of an online service long gone. Once its bytes differ from the
/// record's, such a file is the player's: Verify does not compare it, and a
/// switch carries it like the player's other settings ([`BuildRecord::owns_as_built`]).
/// Compared without regard to ASCII case.
pub const REWRITTEN_FILES: [&str; 2] = ["System/UnrealEd.ini", "System/mplaynow.ini"];

/// Whether `relative` (a `/`-separated path from a tree's root) is one of
/// [`REWRITTEN_FILES`].
#[must_use]
pub fn is_rewritten(relative: &str) -> bool {
    REWRITTEN_FILES
        .iter()
        .any(|file| relative.eq_ignore_ascii_case(file))
}

/// What the launcher knows about a tree it built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildRecord {
    /// OldUnreal's release tag of the patch (e.g. `"v469f-rc7"`).
    pub tag: String,
    /// Architecture of the patch archive.
    pub arch: Arch,
    /// SHA-256 of the patch archive.
    pub sha256: Sha256Digest,
    /// Every file the launcher wrote into the tree, as a path relative to the
    /// tree's root with `/` separators (`System/Core.dll`). Sorted, so the
    /// file is stable from one build to the next. [`RECORD_FILE`] itself is
    /// not listed.
    pub files: BTreeSet<String>,
    /// The size and SHA-256 of every file of [`Self::files`] but the
    /// launcher's own markers ([`LAUNCHER_MARKERS`]), by the same path,
    /// taken from the tree's final bytes when it was built: after the patch
    /// went over the image and the maps were decompressed, before any
    /// settings preset was written and before any file of the player's was
    /// carried in. What Verify compares the installed tree with. Empty for a
    /// tree recorded before this was; a marker in it is dropped on loading.
    #[serde(default)]
    pub hashes: BTreeMap<String, FileHash>,
    /// The testing and 32-bit boxes as they stood when this tree was built.
    /// `None` for a tree built before this was recorded.
    #[serde(default)]
    pub options: Option<BuildOptions>,
    /// SHA-256 of the settings preset written into this tree when it was
    /// built (see [`super::preset`]). `None` for a tree built without one,
    /// which is every tree but a first install's: an update carries the
    /// player's settings over instead. The preset's files are not in
    /// [`Self::files`]; they are the player's from the start.
    #[serde(default)]
    pub preset: Option<Sha256Digest>,
    /// This tree was switched in by a reinstall: a clean tree into which
    /// nothing of the player's was carried. Going back from it carries
    /// nothing out of it either, so the tree gone back to is exactly as it
    /// was (see [`super::switch::switch`]). `false` for every other tree, and
    /// for a record written before this was recorded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clean_install: bool,
    /// Where the settings in this tree came from, carried from tree to tree
    /// with the settings themselves: PG's preset written into a first
    /// install or a reinstall, or, for an update, whatever the tree it
    /// carried them from had. `None` for a tree recorded before this was
    /// (see [`Self::settings_origin`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_from: Option<SettingsFrom>,
    /// The files the settings preset ([`Self::preset`]) placed in this tree
    /// when it was built, by `/`-separated path, with the size and SHA-256
    /// of their bytes as placed (the preset's, then this PC's edits). What
    /// the launcher places into the game in use later (PG's content, the
    /// runtime files) is noted the same way in [`PLACED_FILE`] beside the
    /// record ([`Self::note_placed`]), never here, so the record stays as
    /// built. Not the build's: they are the player's to change. Going back
    /// from a clean tree leaves one still exactly so in that tree instead
    /// of setting it aside ([`Self::placed_as_is`]). Empty for a tree
    /// without a preset and for one recorded before this was.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub placed: BTreeMap<String, FileHash>,
}

/// The size and digest of one file of a built tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHash {
    /// Its length in bytes.
    pub size_bytes: u64,
    /// SHA-256 of its bytes, written as 64 lower-case hex digits.
    pub sha256: Sha256Digest,
}

/// Where the settings of a tree came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsFrom {
    /// SHA-256 of PG's preset they were first written from; `None` when no
    /// preset was written (the game's own settings, or the player's).
    #[serde(default)]
    pub preset: Option<Sha256Digest>,
}

impl BuildRecord {
    /// Where the settings of this tree came from, when that is known: as
    /// recorded ([`Self::settings_from`]), or, for a tree recorded before,
    /// the preset written into it when it names one. `None` otherwise.
    #[must_use]
    pub fn settings_origin(&self) -> Option<SettingsFrom> {
        self.settings_from
            .or_else(|| self.preset.map(|p| SettingsFrom { preset: Some(p) }))
    }

    /// Whether the launcher wrote the file at `relative` (a `/`-separated
    /// path from the tree's root). Compared without regard to ASCII case,
    /// because the game's file names are case-insensitive on Windows and a
    /// patch may respell one.
    #[must_use]
    pub fn owns(&self, relative: &str) -> bool {
        self.files.iter().any(|f| f.eq_ignore_ascii_case(relative))
    }

    /// Whether the file at `relative` in the tree at `tree` (whose record
    /// this is) is still its build's: [`Self::owns`] it, and, for one of
    /// [`REWRITTEN_FILES`], its bytes are still the recorded ones. A rewritten
    /// file without a recorded hash (an older record) counts as the build's.
    ///
    /// # Errors
    ///
    /// A rewritten file that can't be read.
    pub fn owns_as_built(&self, tree: &Path, relative: &str) -> io::Result<bool> {
        if !self.owns(relative) {
            return Ok(false);
        }
        if !is_rewritten(relative) {
            return Ok(true);
        }
        let Some(recorded) = self
            .hashes
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(relative))
            .map(|(_, h)| *h)
        else {
            return Ok(true);
        };
        let path = tree.join(relative);
        Self::as_recorded(&path, recorded)
    }

    /// Whether the file at `relative` in the tree at `tree` (whose record
    /// this is) is one the launcher placed besides the build and its bytes
    /// are still exactly as placed: as noted after the build
    /// ([`PLACED_FILE`], the newer note) or, for the settings preset, as
    /// recorded when the tree was built ([`Self::placed`]). `false` for any
    /// other file, and for every file of a tree with neither.
    ///
    /// # Errors
    ///
    /// A placed file that can't be read.
    pub fn placed_as_is(&self, tree: &Path, relative: &str) -> io::Result<bool> {
        self.placed_as_noted(&noted_in(tree), tree, relative)
    }

    /// [`Self::placed_as_is`] with the tree's notes already read
    /// ([`noted_in`]), for a caller that asks about many files.
    ///
    /// # Errors
    ///
    /// A placed file that can't be read.
    pub fn placed_as_noted(
        &self,
        noted: &BTreeMap<String, FileHash>,
        tree: &Path,
        relative: &str,
    ) -> io::Result<bool> {
        let find = |placed: &BTreeMap<String, FileHash>| {
            placed
                .iter()
                .find(|(p, _)| p.eq_ignore_ascii_case(relative))
                .map(|(_, h)| *h)
        };
        let Some(recorded) = find(noted).or_else(|| find(&self.placed)) else {
            return Ok(false);
        };
        Self::as_recorded(&tree.join(relative), recorded)
    }

    /// Whether the file at `path` has the size and digest `recorded`.
    fn as_recorded(path: &Path, recorded: FileHash) -> io::Result<bool> {
        let len = fs::symlink_metadata(path)
            .map_err(|e| annotate(e, "read", path))?
            .len();
        if len != recorded.size_bytes {
            return Ok(false);
        }
        let mut buffer = vec![0u8; 64 * 1024];
        let hash = super::tree::hash_file(path, &mut buffer, &mut |_| {})
            .map_err(|e| annotate(e, "read", path))?;
        Ok(hash == recorded)
    }

    /// Read the record of the tree at `tree`.
    ///
    /// # Errors
    ///
    /// Any I/O error reading the file (kind [`io::ErrorKind::NotFound`] when
    /// the tree has no record, which means the launcher did not build it), or
    /// [`io::ErrorKind::InvalidData`] when it is not a valid record.
    pub fn load(tree: &Path) -> io::Result<Self> {
        let path = tree.join(RECORD_FILE);
        let bytes = std::fs::read(&path).map_err(|e| annotate(e, "read build record", &path))?;
        let mut record: Self = serde_json::from_slice(&bytes).map_err(|e| {
            annotate(
                io::Error::new(io::ErrorKind::InvalidData, e),
                "parse build record",
                &path,
            )
        })?;
        // A record written before markers were left out of the hashes still
        // names the sentinel there: not a game file, so it is dropped.
        record.hashes.retain(|path, _| !is_launcher_marker(path));
        Ok(record)
    }

    /// Write the record into the tree at `tree`, a tree not in use (the
    /// game in use gets its record with its tree, by the switch). Called
    /// last when a tree is built, so a tree with a record is a complete
    /// one. The record is written whole to a temporary file beside it,
    /// flushed to disk and moved over the old one in one step: a stop at
    /// any point leaves the old record or the new one, never a part of one.
    /// Temporary files an earlier stop left there are removed first.
    ///
    /// # Errors
    ///
    /// Any I/O error writing the file, annotated with its path.
    pub fn save(&self, tree: &Path) -> io::Result<()> {
        self.save_with(tree, &mut |tmp, path| {
            super::commit::persist_over(tmp, path)
        })
    }

    /// [`Self::save`] with `place` moving the written temporary file over
    /// the record.
    fn save_with(
        &self,
        tree: &Path,
        place: &mut dyn FnMut(tempfile::TempPath, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let path = tree.join(RECORD_FILE);
        let failed = |e: io::Error| annotate(e, "write build record", &path);
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        remove_record_temps(tree);
        let mut tmp = tempfile::Builder::new()
            .prefix(RECORD_TEMP_PREFIX)
            .suffix(RECORD_TEMP_SUFFIX)
            .rand_bytes(RECORD_TEMP_RANDOM)
            .tempfile_in(tree)
            .map_err(failed)?;
        io::Write::write_all(&mut tmp, &json).map_err(failed)?;
        let tmp = super::commit::finish(tmp).map_err(failed)?;
        place(tmp, &path).map_err(failed)
    }

    /// Note that the launcher just put the files `placed` (`/`-separated
    /// paths, with the size and digest of the bytes it put there) into the
    /// game in use: PG's content and the runtime files. Kept in
    /// [`PLACED_FILE`] beside the record, not in it, so the record (whose
    /// file stands for the tree) never changes. A note for a path noted
    /// before replaces it. The notes are written whole to a temporary file
    /// in the install folder and moved over the old ones in one step,
    /// inside the boundary. A failure is logged, not returned: the files
    /// are in either way, and one the launcher could not note is only the
    /// player's to a later switch, which sets it aside, never loses it.
    pub fn note_placed(inside: &super::boundary::Closed<'_>, placed: &[(String, FileHash)]) {
        if placed.is_empty() {
            return;
        }
        if let Err(e) = Self::write_placed(inside, placed) {
            tracing::warn!(error = %e, "couldn't note the files the launcher placed");
        }
    }

    /// [`Self::note_placed`] for files just put in, hashed now, right after
    /// they went in.
    pub fn note_placed_now(inside: &super::boundary::Closed<'_>, relatives: &[String]) {
        let game = inside.game();
        let mut buffer = vec![0u8; 64 * 1024];
        let hashed: io::Result<Vec<(String, FileHash)>> = relatives
            .iter()
            .map(|relative| {
                let path = relative.split('/').fold(game.clone(), |p, c| p.join(c));
                super::tree::hash_file(&path, &mut buffer, &mut |_| {})
                    .map(|hash| (relative.clone(), hash))
                    .map_err(|e| annotate(e, "read", &path))
            })
            .collect();
        match hashed {
            Ok(hashed) => Self::note_placed(inside, &hashed),
            Err(e) => tracing::warn!(error = %e, "couldn't note the files the launcher placed"),
        }
    }

    fn write_placed(
        inside: &super::boundary::Closed<'_>,
        placed: &[(String, FileHash)],
    ) -> io::Result<()> {
        count_note_write();
        let game = inside.game();
        // Only into a tree the launcher built: one without its record has
        // nothing for the notes to be about.
        Self::load(&game)?;
        let mut noted = noted_in(&game);
        for (path, hash) in placed {
            noted.retain(|p, _| !p.eq_ignore_ascii_case(path));
            noted.insert(path.clone(), *hash);
        }
        let json = serde_json::to_vec_pretty(&noted).map_err(io::Error::other)?;
        let dest = inside.file(PLACED_FILE)?;
        let at = dest.path().to_path_buf();
        let mut tmp = tempfile::NamedTempFile::new_in(inside.root())
            .map_err(|e| annotate(e, "write notes", &at))?;
        io::Write::write_all(&mut tmp, &json).map_err(|e| annotate(e, "write notes", &at))?;
        let tmp = super::commit::finish(tmp).map_err(|e| annotate(e, "write notes", &at))?;
        super::commit::replace_atomic(inside, tmp, &dest)
            .map_err(|e| annotate(e, "write notes", &at))
    }
}

/// The notes of what one operation places, held in memory and written to
/// [`PLACED_FILE`] a batch at a time ([`BuildRecord::note_placed`]): the
/// notes and the record are read and the notes written once per batch, not
/// once per file. Each batch is written inside the boundary of a commit;
/// what is still held when the operation ends is written by the caller
/// ([`Self::write`]) inside the boundary once more. Notes that are never
/// written (the game started, the launcher stopped) only make their files
/// the player's to a later switch, which sets them aside, never loses them.
#[derive(Debug, Default)]
pub struct PlacedBatch {
    pending: Vec<(String, FileHash)>,
}

impl PlacedBatch {
    /// How many notes are held before they are written.
    pub const SIZE: usize = 64;

    /// Hold the note of a file just committed (`/`-separated path, size and
    /// digest of the bytes put there); written with the batch once
    /// [`Self::SIZE`] are held.
    pub fn add(&mut self, inside: &super::boundary::Closed<'_>, placed: (String, FileHash)) {
        self.pending.push(placed);
        if self.pending.len() >= Self::SIZE {
            self.write(inside);
        }
    }

    /// Write every note held, in one write.
    pub fn write(&mut self, inside: &super::boundary::Closed<'_>) {
        let pending = std::mem::take(&mut self.pending);
        BuildRecord::note_placed(inside, &pending);
    }

    /// Whether no note is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: how often the notes file was written on this thread.
    static NOTE_WRITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_note_write() {
    NOTE_WRITES.with(|n| n.set(n.get() + 1));
}

/// Nothing happens outside tests.
#[cfg(not(test))]
#[inline]
fn count_note_write() {}

/// Tests: how often the notes file was written on this thread.
#[cfg(test)]
pub(crate) fn note_writes() -> usize {
    NOTE_WRITES.with(std::cell::Cell::get)
}

/// The notes of what the launcher placed in the tree at `tree` after it was
/// built ([`PLACED_FILE`]); none when there are none. Notes that can't be
/// read, or that are not a plain file ([`super::verified::read_here`]: a
/// link there is refused, on Windows also one put there after the look),
/// count as none: their files are then the player's, set aside, never lost.
pub(crate) fn noted_in(tree: &Path) -> BTreeMap<String, FileHash> {
    let path = tree.join(PLACED_FILE);
    let unread = |why: &dyn std::fmt::Display| {
        tracing::warn!(path = %path.display(), error = %why, "the launcher's notes can't be read");
        BTreeMap::new()
    };
    match super::verified::read_here(&path) {
        Ok(None) => BTreeMap::new(),
        Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|e| unread(&e)),
        Err(e) => unread(&e),
    }
}

/// Remove the temporary files of [`BuildRecord::save`] that a stop left at
/// the root of the tree at `tree`: plain files only (a link or a folder of
/// that name is left alone) with a name only that save gives a file. One
/// that can't be removed now is logged and stays; it is a marker
/// ([`is_launcher_marker`]), never a game file or the player's.
fn remove_record_temps(tree: &Path) {
    let entries = match fs::read_dir(tree) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(path = %tree.display(), error = %e, "couldn't look for an old temporary record");
            return;
        }
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_str().is_some_and(is_record_temp)
            && entry.file_type().is_ok_and(|t| t.is_file());
        if ours {
            if let Err(e) = fs::remove_file(entry.path()) {
                tracing::warn!(path = %entry.path().display(), error = %e, "couldn't remove an old temporary record");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> BuildRecord {
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([3; 32]),
            files: ["System/Core.dll", "Maps/CTF-Face.unr"]
                .map(String::from)
                .into(),
            hashes: [("System/Core.dll", 4), ("Maps/CTF-Face.unr", 6)]
                .map(|(path, fill)| {
                    (
                        path.to_string(),
                        FileHash {
                            size_bytes: u64::from(fill) * 100,
                            sha256: Sha256Digest::from_bytes([fill; 32]),
                        },
                    )
                })
                .into(),
            options: Some(BuildOptions {
                testing_channel: true,
                prefer_32bit: false,
            }),
            preset: Some(Sha256Digest::from_bytes([5; 32])),
            clean_install: false,
            settings_from: Some(SettingsFrom {
                preset: Some(Sha256Digest::from_bytes([5; 32])),
            }),
            placed: Default::default(),
        }
    }

    #[test]
    fn the_hashes_are_written_as_the_contract_names_them() {
        let json = serde_json::to_value(record()).unwrap();
        assert_eq!(
            json["hashes"]["System/Core.dll"],
            serde_json::json!({
                "size_bytes": 400,
                "sha256": "04".repeat(32),
            })
        );
    }

    #[test]
    fn the_settings_origin_is_the_recorded_one_else_the_trees_own_preset() {
        let mut r = record();
        r.settings_from = Some(SettingsFrom { preset: None });
        assert_eq!(r.settings_origin(), Some(SettingsFrom { preset: None }));
        r.settings_from = None;
        assert_eq!(
            r.settings_origin(),
            Some(SettingsFrom {
                preset: Some(Sha256Digest::from_bytes([5; 32]))
            })
        );
        r.preset = None;
        assert_eq!(r.settings_origin(), None);
    }

    #[test]
    fn saved_record_loads_back_equal() {
        let dir = tempfile::tempdir().unwrap();
        record().save(dir.path()).unwrap();
        assert_eq!(BuildRecord::load(dir.path()).unwrap(), record());
        let mut other = record();
        other.tag = "v469f".to_string();
        other.save(dir.path()).unwrap();
        assert_eq!(BuildRecord::load(dir.path()).unwrap(), other);
        assert_eq!(names(dir.path()), [RECORD_FILE]);
    }

    /// Every name in the folder `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A save that stops after the new record is written, before it is in
    /// place, leaves the old record exactly as it was and no other file.
    #[test]
    fn a_save_that_fails_leaves_the_old_record_whole() {
        let dir = tempfile::tempdir().unwrap();
        record().save(dir.path()).unwrap();
        let before = fs::read(dir.path().join(RECORD_FILE)).unwrap();
        let mut other = record();
        other.tag = "v469f".to_string();
        let mut written = None;
        let err = other
            .save_with(dir.path(), &mut |tmp, _| {
                written = Some(fs::read(&tmp).unwrap());
                Err(io::Error::other("stopped"))
            })
            .unwrap_err();
        assert!(err.to_string().contains("stopped"), "{err}");
        assert_eq!(written, Some(serde_json::to_vec_pretty(&other).unwrap()));
        assert_eq!(fs::read(dir.path().join(RECORD_FILE)).unwrap(), before);
        assert_eq!(BuildRecord::load(dir.path()).unwrap(), record());
        assert_eq!(names(dir.path()), [RECORD_FILE]);
    }

    /// A temporary record a stop left behind is no file of the game: not
    /// hashed, not compared with PG's list, not checked by Verify, and the
    /// next save removes it. Only a plain file at the root with exactly
    /// that kind of name counts.
    #[test]
    fn a_temporary_record_left_behind_is_ignored_and_removed_by_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path();
        fs::create_dir_all(tree.join("System")).unwrap();
        fs::write(tree.join("System/Core.dll"), b"core").unwrap();
        let mut buffer = vec![0u8; 1024];
        let core =
            crate::ut99::tree::hash_file(&tree.join("System/Core.dll"), &mut buffer, &mut |_| {})
                .unwrap();
        let mut built = record();
        built.files = ["System/Core.dll".to_string()].into();
        built.hashes = [("System/Core.dll".to_string(), core)].into();
        built.save(tree).unwrap();

        let left = "launcher-build.json.aB3dE9.tmp";
        fs::write(tree.join(left), b"{\"tag\":").unwrap();
        assert!(is_launcher_marker(left));
        assert!(is_launcher_marker(&left.to_ascii_uppercase()));
        for not_ours in [
            "launcher-build.json.bak",
            "launcher-build.json.aB3dE9.tmp.txt",
            "launcher-build.json.aB3-E9.tmp",
            "launcher-build.json.aB3dE.tmp",
            "System/launcher-build.json.aB3dE9.tmp",
        ] {
            assert!(!is_launcher_marker(not_ours), "{not_ours}");
        }

        // Verify: the record's files only, all as built.
        let check = crate::ut99::tree::check_installed(tree, &built, None, |_, _| {}).unwrap();
        assert!(check.intact(), "{check:?}");
        // A record naming it, as one listing every file would, loads
        // without it, and the comparison with PG's list never names it.
        let mut named = serde_json::to_value(&built).unwrap();
        named["hashes"][left] = serde_json::json!({ "size_bytes": 7, "sha256": "07".repeat(32) });
        fs::write(tree.join(RECORD_FILE), named.to_string()).unwrap();
        assert_eq!(BuildRecord::load(tree).unwrap().hashes, built.hashes);
        let mut hashes = built.hashes.clone();
        hashes.insert(left.to_string(), core);
        let list = crate::ut99::tree::TreeList {
            files: built.hashes.clone(),
        };
        assert!(crate::ut99::tree::compare(&hashes, &list).is_empty());

        // A folder and a link of that kind of name are not removed.
        let folder = "launcher-build.json.Folder.tmp";
        fs::create_dir(tree.join(folder)).unwrap();
        #[cfg(unix)]
        let link = {
            let link = "launcher-build.json.LinkTo.tmp";
            std::os::unix::fs::symlink(tree.join("System/Core.dll"), tree.join(link)).unwrap();
            link
        };

        built.save(tree).unwrap();
        assert!(!tree.join(left).exists());
        assert!(tree.join(folder).is_dir());
        #[cfg(unix)]
        assert!(fs::symlink_metadata(tree.join(link)).is_ok());
        assert_eq!(fs::read(tree.join("System/Core.dll")).unwrap(), b"core");
        assert_eq!(BuildRecord::load(tree).unwrap(), built);
    }

    #[test]
    fn ownership_ignores_ascii_case_but_not_path() {
        let record = record();
        assert!(record.owns("system/core.dll"));
        assert!(!record.owns("System/User.ini"));
        assert!(!record.owns("Core.dll"));
    }

    #[test]
    fn tree_without_a_record_reports_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let err = BuildRecord::load(dir.path()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_record_naming_the_staging_sentinel_in_its_hashes_loads_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = serde_json::to_value(record()).unwrap();
        old["files"]
            .as_array_mut()
            .unwrap()
            .push(".made-by-the-launcher".into());
        old["hashes"][".made-by-the-launcher"] =
            serde_json::json!({ "size_bytes": 32, "sha256": "07".repeat(32) });
        std::fs::write(dir.path().join(RECORD_FILE), old.to_string()).unwrap();
        let loaded = BuildRecord::load(dir.path()).unwrap();
        assert_eq!(loaded.hashes, record().hashes);
        // Still the build's own: the switch leaves it with the tree.
        assert!(loaded.owns(".made-by-the-launcher"));
    }

    #[test]
    fn record_written_before_the_boxes_were_kept_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = serde_json::to_value(record()).unwrap();
        let object = old.as_object_mut().unwrap();
        object.remove("options");
        object.remove("preset");
        object.remove("settings_from");
        object.remove("hashes");
        std::fs::write(dir.path().join(RECORD_FILE), old.to_string()).unwrap();
        let loaded = BuildRecord::load(dir.path()).unwrap();
        assert_eq!(loaded.options, None);
        assert_eq!(loaded.preset, None);
        assert_eq!(loaded.settings_from, None);
        assert_eq!(loaded.files, record().files);
        assert!(loaded.hashes.is_empty());
    }

    #[test]
    fn corrupt_record_is_invalid_data() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(RECORD_FILE), b"{").unwrap();
        let err = BuildRecord::load(dir.path()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    /// Notes that are a link are never followed: they say nothing, so the
    /// file they name counts as the player's.
    #[cfg(unix)]
    #[test]
    fn notes_that_are_a_link_say_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("game");
        std::fs::create_dir_all(tree.join("System")).unwrap();
        std::fs::write(tree.join("System/User.ini"), b"[binds] mine").unwrap();
        let mut buffer = vec![0u8; 1024];
        let hash =
            crate::ut99::tree::hash_file(&tree.join("System/User.ini"), &mut buffer, &mut |_| {})
                .unwrap();
        let notes: BTreeMap<String, FileHash> = [("System/User.ini".to_string(), hash)].into();
        let outside = dir.path().join("notes.json");
        std::fs::write(&outside, serde_json::to_vec(&notes).unwrap()).unwrap();

        // As a plain file the notes count.
        std::fs::copy(&outside, tree.join(PLACED_FILE)).unwrap();
        assert_eq!(noted_in(&tree), notes);

        // As a link to the same bytes they don't.
        std::fs::remove_file(tree.join(PLACED_FILE)).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join(PLACED_FILE)).unwrap();
        assert!(noted_in(&tree).is_empty());
    }
}
