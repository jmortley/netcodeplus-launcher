//! Whether an install root is one the launcher made.
//!
//! The launcher only works in a UT99 folder it made itself: it installs into
//! a root, plays from it and writes to it only once [`check`] (or, for the
//! game in use, [`installed`]) has proved that. The proof is one of:
//!
//! - a game in use: a valid build record ([`RECORD_FILE`]) in `game`;
//! - a switch or going back that was interrupted: the launcher's own journal
//!   ([`switch::journal_path`]), a valid plan, and a valid record in every
//!   tree it names that is there (at least one); `game.new` may instead be
//!   a build the launcher started and has not finished, which its note in
//!   the root vouches for ([`switch::staging_mark`]);
//! - a root prepared for a fresh install that has no game yet: the marker
//!   file [`MARKER`] in [`DOWNLOADS`], written before anything is
//!   downloaded.
//!
//! The root and its `game`, `game.new` and `game.old` must each be a folder
//! itself, not a link or junction to one. A tree being deleted
//! ([`switch::retired_dir`]) is not looked at, so a deletion that stopped
//! part-way never makes a root look like someone else's.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use super::links::Kind;
use super::record::{BuildRecord, RECORD_FILE};
use super::switch::{self, game_dir, old_dir, staging_dir};

/// Folder of the install root holding the launcher's downloads.
pub const DOWNLOADS: &str = "downloads";

/// File the launcher writes into [`DOWNLOADS`] when it prepares an install
/// root, as proof that it made the root.
pub const MARKER: &str = "made-by-the-launcher.txt";

/// Where [`MARKER`] is in the install root at `root`.
#[must_use]
pub fn marker_path(root: &Path) -> PathBuf {
    root.join(DOWNLOADS).join(MARKER)
}

/// What [`check`] found at an install root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owned {
    /// Nothing is there: no one's files can be in the way.
    Absent,
    /// The game in use is one the launcher built; its record.
    Installed(BuildRecord),
    /// A switch or going back of the launcher's own was interrupted;
    /// recovery may run.
    Switching,
    /// The launcher prepared the root for a fresh install, and it has no
    /// game yet.
    Prepared,
}

/// An install root the launcher can't prove it made. Nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{} is not a UT99 folder the launcher made: {reason}", .path.display())]
pub struct NotOurs {
    /// The folder that was refused: the root, or the tree in it.
    pub path: PathBuf,
    /// Why.
    pub reason: String,
}

fn not_ours(path: &Path, reason: impl Into<String>) -> NotOurs {
    NotOurs {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// Whether anything is at `path`, refusing a link or a file where a folder
/// of the launcher's belongs. A link is not followed.
fn plain_dir(path: &Path) -> Result<bool, NotOurs> {
    match super::links::kind(path) {
        Ok(Kind::Folder) => Ok(true),
        Ok(Kind::Missing) => Ok(false),
        Ok(Kind::Link | Kind::File) => Err(not_ours(path, "it is a link or a file, not a folder")),
        Err(e) => Err(not_ours(path, format!("it can't be looked at ({e})"))),
    }
}

/// The root at `root`, refused when it is not a full path, is the top of a
/// drive, or is a link; and its three trees, each refused when it is a link
/// or a file. `false` when nothing is at `root`.
fn layout(root: &Path) -> Result<bool, NotOurs> {
    if !root.is_absolute() || root.parent().is_none() {
        return Err(not_ours(
            root,
            "it is not a full folder path, or it is the top of a drive",
        ));
    }
    if !plain_dir(root)? {
        return Ok(false);
    }
    for tree in [game_dir(root), staging_dir(root), old_dir(root)] {
        plain_dir(&tree)?;
    }
    Ok(true)
}

/// The record of the tree at `tree`, as proof the launcher built it.
fn record_of(tree: &Path) -> Result<BuildRecord, NotOurs> {
    BuildRecord::load(tree).map_err(|e| {
        not_ours(
            tree,
            format!("it has no valid {RECORD_FILE} of the launcher ({e})"),
        )
    })
}

/// Prove that the install root at `root` is the launcher's (see the module
/// docs), before anything under it is read for use, moved or written.
///
/// # Errors
///
/// [`NotOurs`] when it can't be proved, with the reason.
pub fn check(root: &Path) -> Result<Owned, NotOurs> {
    if !layout(root)? {
        return Ok(Owned::Absent);
    }
    match switch::journal_trees(root) {
        Ok(Some(trees)) => {
            let mut named = 0;
            for tree in trees.iter().filter(|t| t.exists()) {
                // Going back retires a build staged since, which may have
                // stopped part-way, before it had its record.
                if *tree == staging_dir(root) && switch::unfinished_build(root) {
                    continue;
                }
                record_of(tree)?;
                named += 1;
            }
            return if named > 0 {
                Ok(Owned::Switching)
            } else {
                Err(not_ours(
                    root,
                    "its switch journal names no game the launcher built",
                ))
            };
        }
        Ok(None) => {}
        // Not a plan of the launcher's: the game's record decides, and
        // recovery then refuses the journal without touching anything.
        Err(_) => {}
    }
    let game = game_dir(root);
    if game.exists() {
        return record_of(&game).map(Owned::Installed);
    }
    match fs::symlink_metadata(marker_path(root)) {
        Ok(meta) if meta.file_type().is_file() => Ok(Owned::Prepared),
        _ => Err(not_ours(
            root,
            "it holds no game, switch journal or marker of the launcher",
        )),
    }
}

/// Prove that the game in use under `root` is one the launcher built: the
/// root and its trees as [`check`] wants them, and a valid record in `game`.
/// For every read or write of the installed game. Returns its record.
///
/// # Errors
///
/// [`NotOurs`] when it can't be proved, with the reason.
pub fn installed(root: &Path) -> Result<BuildRecord, NotOurs> {
    if !layout(root)? {
        return Err(not_ours(root, "it isn't there"));
    }
    record_of(&game_dir(root))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    use super::*;
    use crate::ut99::switch::{journal_path, retired_dir};

    fn record() -> BuildRecord {
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([3; 32]),
            files: BTreeSet::from(["System/Core.dll".to_string()]),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
    }

    fn built(tree: &Path) {
        fs::create_dir_all(tree.join("System")).unwrap();
        fs::write(tree.join("System").join("Core.dll"), b"core").unwrap();
        record().save(tree).unwrap();
    }

    fn root(dir: &tempfile::TempDir) -> PathBuf {
        let root = dir.path().join("UnrealTournament99");
        fs::create_dir_all(&root).unwrap();
        root
    }

    /// A journal of an interrupted switch that moved nothing yet.
    const JOURNAL: &str =
        r#"{"operation":"switch","incoming":"game.new","outgoing":"game.old","moves":[]}"#;

    /// A journal of an interrupted going back that moved nothing yet.
    const REVERT_JOURNAL: &str = r#"{"operation":"revert","incoming":"game.old","outgoing":"game.new","retired":true,"moves":[]}"#;

    #[test]
    fn a_root_that_is_not_there_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(check(&dir.path().join("new")), Ok(Owned::Absent));
        assert!(installed(&dir.path().join("new")).is_err());
    }

    #[test]
    fn a_game_with_a_valid_record_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        built(&game_dir(&root));
        assert_eq!(check(&root), Ok(Owned::Installed(record())));
        assert_eq!(installed(&root), Ok(record()));
    }

    #[test]
    fn a_foreign_game_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        let game = game_dir(&root);
        fs::create_dir_all(game.join("System")).unwrap();
        fs::write(game.join("System").join("UnrealTournament.exe"), b"MZ").unwrap();
        assert!(check(&root).is_err());
        assert!(installed(&root).is_err());
        // A record that is not one is no proof either.
        fs::write(game.join(RECORD_FILE), b"{\"tag\":1}").unwrap();
        assert!(check(&root).is_err());
        assert!(installed(&root).is_err());
    }

    #[test]
    fn an_empty_or_foreign_root_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        assert!(check(&root).is_err());
        fs::create_dir_all(root.join("System")).unwrap();
        fs::create_dir_all(root.join(DOWNLOADS)).unwrap();
        assert!(check(&root).is_err());
    }

    #[test]
    fn a_marker_without_a_game_is_a_prepared_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        fs::create_dir_all(root.join(DOWNLOADS)).unwrap();
        fs::write(marker_path(&root), b"made").unwrap();
        assert_eq!(check(&root), Ok(Owned::Prepared));
        // A marker proves the root, not a game in it.
        assert!(installed(&root).is_err());
    }

    #[test]
    fn a_file_named_like_the_journal_is_no_proof() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        fs::create_dir_all(root.join("System")).unwrap();
        fs::write(journal_path(&root), b"not a journal").unwrap();
        assert!(check(&root).is_err());
        // A valid plan that names no tree of the launcher's is none either.
        fs::write(journal_path(&root), JOURNAL).unwrap();
        assert!(check(&root).is_err());
        fs::create_dir_all(game_dir(&root)).unwrap();
        assert!(check(&root).is_err());
    }

    #[test]
    fn a_journal_with_recorded_trees_is_a_switch_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        built(&game_dir(&root));
        built(&staging_dir(&root));
        fs::write(journal_path(&root), JOURNAL).unwrap();
        assert_eq!(check(&root), Ok(Owned::Switching));
        // One tree it names without a record: not proved.
        fs::remove_file(staging_dir(&root).join(RECORD_FILE)).unwrap();
        assert!(check(&root).is_err());
    }

    #[test]
    fn going_back_with_the_launchers_unfinished_build_is_a_switch_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        built(&game_dir(&root));
        built(&old_dir(&root));
        // A build that stopped part-way: the launcher's note and the folder,
        // some files, no record yet.
        switch::begin_staging(&root).unwrap();
        fs::create_dir_all(staging_dir(&root).join("System")).unwrap();
        fs::write(staging_dir(&root).join("System").join("Core.dll"), b"half").unwrap();
        fs::write(journal_path(&root), REVERT_JOURNAL).unwrap();
        assert_eq!(check(&root), Ok(Owned::Switching));

        // Without the note, or with a note for another folder, it is not
        // the launcher's.
        fs::write(switch::staging_mark(&root), b"another nonce").unwrap();
        assert!(check(&root).is_err());
        fs::remove_file(switch::staging_mark(&root)).unwrap();
        assert!(check(&root).is_err());
    }

    #[test]
    fn an_unfinished_build_alone_proves_no_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        switch::begin_staging(&root).unwrap();
        fs::write(staging_dir(&root).join("Core.dll"), b"half").unwrap();
        fs::write(journal_path(&root), REVERT_JOURNAL).unwrap();
        assert!(check(&root).is_err());
    }

    #[test]
    fn a_tree_left_half_deleted_does_not_make_the_root_foreign() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(&dir);
        // Deleting it removed its record first and stopped.
        fs::create_dir_all(retired_dir(&root).join("Maps")).unwrap();
        fs::create_dir_all(root.join(DOWNLOADS)).unwrap();
        fs::write(marker_path(&root), b"made").unwrap();
        assert_eq!(check(&root), Ok(Owned::Prepared));
        built(&game_dir(&root));
        assert_eq!(check(&root), Ok(Owned::Installed(record())));
    }

    #[test]
    fn a_root_that_is_not_a_full_path_is_refused() {
        assert!(check(Path::new("UnrealTournament99")).is_err());
        assert!(installed(Path::new("UnrealTournament99")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_root_or_tree_is_refused() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real = root(&dir);
        built(&game_dir(&real));
        let link = dir.path().join("linked");
        symlink(&real, &link).unwrap();
        assert!(check(&link).is_err());
        assert!(installed(&link).is_err());

        let other = dir.path().join("other");
        fs::create_dir_all(&other).unwrap();
        built(&other.join("tree"));
        for name in ["game", "game.new", "game.old"] {
            let root = dir.path().join(format!("root-{name}"));
            fs::create_dir_all(&root).unwrap();
            built(&game_dir(&root));
            let tree = root.join(name);
            if tree.exists() {
                fs::remove_dir_all(&tree).unwrap();
            }
            symlink(other.join("tree"), &tree).unwrap();
            assert!(check(&root).is_err(), "{name}");
            assert!(installed(&root).is_err(), "{name}");
        }
    }
}
