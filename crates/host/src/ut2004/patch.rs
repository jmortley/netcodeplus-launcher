//! Laying a game patch over an install, and undoing it.
//!
//! A patch is a zip with the install's own folder layout. Applying one:
//! unpack everything beside the game first, write a journal of what will be
//! replaced and added, then move each old file out and its new one in. The
//! old files stay in `LauncherBackup/<id>/old`, so undoing is the same walk
//! backwards, and one interrupted half way is undone from the journal the
//! same way ([`recover`]). Callers run all of this only while the game is
//! closed.
//!
//! The player's two settings files are never part of a patch, whatever the
//! zip holds.

use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use ncp_manifest::ut2004::{IniFile, Patch};
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use super::state::write_json;
use super::KEPT_FOLDER;
use crate::fs_util::{annotate, rename_with_retry};
use crate::zip_safety::{is_safe_entry, joined_is_within};

const JOURNAL: &str = "patch.json";
/// The library every patch replaces, whose digest tells which is in place.
const CORE: &str = "System/Core.dll";
/// Most a patch may unpack to.
const MAX_UNPACKED: u64 = 2 * 1024 * 1024 * 1024;

/// What a patch did to an install; also its journal while it is applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    /// Its folder in [`KEPT_FOLDER`].
    pub id: String,
    /// The patch's release tag.
    pub tag: String,
    /// Digest of the zip it came from.
    pub sha256: Sha256Digest,
    /// When it was applied.
    pub applied_at: DateTime<Local>,
    /// Digest of `Core.dll` once it was in place.
    pub core_sha256: Option<Sha256Digest>,
    /// Files it replaced, from the install folder.
    pub replaced: Vec<String>,
    /// Files it added.
    pub added: Vec<String>,
    /// `false` while it is being applied or undone.
    pub complete: bool,
}

/// Apply the verified zip `archive` of `patch` to the install at `root`.
///
/// # Errors
///
/// A zip that is not the patch or holds a name that leaves the install, or
/// any I/O error. The install is as it was then.
pub fn apply(root: &Path, archive: File, patch: &Patch) -> io::Result<Applied> {
    let kept = root.join(KEPT_FOLDER);
    fs::create_dir_all(&kept).map_err(|e| annotate(e, "create", &kept))?;
    let applied_at = Local::now();
    let stamp = format!("patch-{}", applied_at.format("%Y%m%d-%H%M%S"));
    let (id, dir) = super::backup::free_folder(&kept, &stamp)?;
    let mut journal = Applied {
        id,
        tag: patch.tag.clone(),
        sha256: patch.windows.sha256,
        applied_at,
        core_sha256: None,
        replaced: Vec::new(),
        added: Vec::new(),
        complete: false,
    };
    // Nothing in the game changes before the journal is on disk.
    let staged = unpack(archive, &dir.join("new")).and_then(|files| {
        for file in files {
            match fs::symlink_metadata(root.join(&file)) {
                Ok(meta) if meta.is_dir() => {
                    return Err(io::Error::other(format!(
                        "{file} is a folder in this install"
                    )))
                }
                Ok(_) => journal.replaced.push(file),
                Err(e) if e.kind() == io::ErrorKind::NotFound => journal.added.push(file),
                Err(e) => return Err(annotate(e, "look at", &root.join(&file))),
            }
        }
        save(&dir, &journal)
    });
    if let Err(e) = staged {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    if let Err(e) = move_in(root, &dir, &journal) {
        return Err(match roll_back(root, &dir, &journal) {
            Ok(()) => e,
            Err(back) => io::Error::other(format!(
                "{e}. Putting the old files back also failed ({back}); they are safe in {} and the launcher will try again.",
                dir.display()
            )),
        });
    }
    journal.core_sha256 = digest(&root.join(CORE));
    journal.complete = true;
    save(&dir, &journal)?;
    let _ = fs::remove_dir_all(dir.join("new"));
    Ok(journal)
}

/// The patches applied to the install at `root`, newest first.
#[must_use]
pub fn applied(root: &Path) -> Vec<Applied> {
    let mut all = journals(root);
    all.retain(|a| a.complete);
    all
}

/// The patch in place now: the newest applied, while `Core.dll` is still the
/// one it put there (Steam's file check, for one, puts the old one back).
#[must_use]
pub fn in_place(root: &Path) -> Option<Applied> {
    let newest = applied(root).into_iter().next()?;
    (newest.core_sha256.is_some() && newest.core_sha256 == digest(&root.join(CORE)))
        .then_some(newest)
}

/// Whether the install at `root` already is at `patch`, by whatever means.
#[must_use]
pub fn is_at(root: &Path, patch: &Patch) -> bool {
    match patch.core_sha256 {
        Some(core) => digest(&root.join(CORE)) == Some(core),
        None => in_place(root).is_some_and(|a| a.sha256 == patch.windows.sha256),
    }
}

/// Undo the newest patch, which must be `id`: older ones are underneath it.
///
/// # Errors
///
/// Another patch is newer, or any I/O error; [`recover`] finishes an undo
/// that stopped half way.
pub fn undo(root: &Path, id: &str) -> io::Result<()> {
    let mut newest = applied(root)
        .into_iter()
        .next()
        .filter(|a| a.id == id)
        .ok_or_else(|| io::Error::other("that patch is not the one applied last"))?;
    let dir = root.join(KEPT_FOLDER).join(&newest.id);
    newest.complete = false;
    save(&dir, &newest)?;
    roll_back(root, &dir, &newest)
}

/// Put back the old files of a patch or undo that was interrupted. Returns
/// whether there was one.
///
/// # Errors
///
/// Any I/O error; it can be tried again.
pub fn recover(root: &Path) -> io::Result<bool> {
    let mut any = false;
    for journal in journals(root).into_iter().filter(|a| !a.complete) {
        roll_back(root, &root.join(KEPT_FOLDER).join(&journal.id), &journal)?;
        any = true;
    }
    Ok(any)
}

/// Whether a patch or undo was interrupted.
#[must_use]
pub fn interrupted(root: &Path) -> bool {
    journals(root).iter().any(|a| !a.complete)
}

fn journals(root: &Path) -> Vec<Applied> {
    let mut all: Vec<Applied> = fs::read_dir(root.join(KEPT_FOLDER))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let journal: Applied =
                serde_json::from_slice(&fs::read(entry.path().join(JOURNAL)).ok()?).ok()?;
            // The names are joined to the install folder: only plain ones.
            let plain = journal
                .replaced
                .iter()
                .chain(&journal.added)
                .all(|f| is_safe_entry(f));
            (plain && entry.file_name().to_str() == Some(&journal.id)).then_some(journal)
        })
        .collect();
    all.sort_by(|a, b| (b.applied_at, &b.id).cmp(&(a.applied_at, &a.id)));
    all
}

fn save(dir: &Path, journal: &Applied) -> io::Result<()> {
    write_json(&dir.join(JOURNAL), &serde_json::to_vec_pretty(journal)?).map_err(io::Error::other)
}

/// Unpack `archive` into `to`; the files, `/`-separated, without folders and
/// without what a patch never brings.
fn unpack(archive: File, to: &Path) -> io::Result<Vec<String>> {
    let mut zip = ZipArchive::new(BufReader::new(archive)).map_err(io::Error::other)?;
    let mut files = Vec::new();
    let mut left = MAX_UNPACKED;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(io::Error::other)?;
        let name = entry
            .name()
            .map_err(std::io::Error::other)?
            .replace('\\', "/");
        if entry.is_dir() || name.ends_with('/') {
            continue;
        }
        let target = is_safe_entry(&name)
            .then(|| joined_is_within(to, &name))
            .flatten()
            .ok_or_else(|| {
                io::Error::other(format!("the patch holds an unsafe file name: {name:?}"))
            })?;
        let settings = IniFile::ALL
            .iter()
            .any(|f| name.eq_ignore_ascii_case(&format!("System/{}", f.name())));
        let version_control = name.split('/').any(|part| part.starts_with(".git"));
        if settings || version_control {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&target).map_err(|e| annotate(e, "create", &target))?;
        // One byte past the limit is enough to know it was passed.
        let wrote = io::copy(&mut io::Read::take(&mut entry, left + 1), &mut out)?;
        left = left
            .checked_sub(wrote)
            .ok_or_else(|| io::Error::other("the patch is far larger than a patch should be"))?;
        files.push(name);
    }
    if !files.iter().any(|f| f.eq_ignore_ascii_case(CORE)) {
        return Err(io::Error::other("the zip is not a UT2004 patch"));
    }
    Ok(files)
}

fn rename_into(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| annotate(e, "create", parent))?;
    }
    rename_with_retry(from, to).map_err(|e| annotate(e, "replace", to))
}

fn move_in(root: &Path, dir: &Path, journal: &Applied) -> io::Result<()> {
    let (old, new) = (dir.join("old"), dir.join("new"));
    for file in &journal.replaced {
        rename_into(&root.join(file), &old.join(file))?;
        rename_into(&new.join(file), &root.join(file))?;
    }
    for file in &journal.added {
        rename_into(&new.join(file), &root.join(file))?;
    }
    Ok(())
}

/// Undo as much of `journal` as was done. Each file's place tells how far it
/// got, so this can run again after stopping anywhere.
fn roll_back(root: &Path, dir: &Path, journal: &Applied) -> io::Result<()> {
    for file in &journal.replaced {
        let old = dir.join("old").join(file);
        if old.symlink_metadata().is_ok() {
            // Replaces the new file, if it had got in.
            rename_into(&old, &root.join(file))?;
        }
    }
    for file in &journal.added {
        // Still staged: it never got in, so what is there is not ours.
        if dir.join("new").join(file).exists() {
            continue;
        }
        let target = root.join(file);
        match fs::remove_file(&target) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(annotate(e, "remove", &target))
            }
            _ => {}
        }
    }
    // The journal goes first: a leftover folder without one means nothing.
    fs::remove_file(dir.join(JOURNAL))?;
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

fn digest(path: &PathBuf) -> Option<Sha256Digest> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).ok()?;
    Some(Sha256Digest::from_bytes(hasher.finalize().into()))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use ncp_manifest::ut99::Artifact;

    use super::*;

    fn zip(files: &[(&str, &str)]) -> File {
        let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        for (name, text) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap()
    }

    fn patch(tag: &str) -> Patch {
        Patch {
            tag: tag.into(),
            windows: Artifact {
                url: "https://example.com/p.zip".into(),
                sha256: Sha256Digest::from_bytes([1; 32]),
                size_bytes: 1,
            },
            core_sha256: None,
            note: None,
        }
    }

    fn game() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("System")).unwrap();
        fs::write(dir.path().join("System/Core.dll"), "old core").unwrap();
        fs::write(dir.path().join("System/User.ini"), "mine").unwrap();
        dir
    }

    fn read(root: &Path, file: &str) -> Option<String> {
        fs::read_to_string(root.join(file)).ok()
    }

    const FILES: &[(&str, &str)] = &[
        ("System/Core.dll", "new core"),
        ("System/D3D11Drv.dll", "added"),
        ("System/User.ini", "theirs"),
        ("SystemLocalized/.gitattributes", "x"),
    ];

    #[test]
    fn applies_and_undoes() {
        let dir = game();
        let root = dir.path();
        let done = apply(root, zip(FILES), &patch("rc3")).unwrap();
        assert_eq!(read(root, "System/Core.dll").unwrap(), "new core");
        assert_eq!(read(root, "System/D3D11Drv.dll").unwrap(), "added");
        assert_eq!(read(root, "System/User.ini").unwrap(), "mine");
        assert!(!root.join("SystemLocalized").exists());
        assert_eq!(in_place(root).unwrap().tag, "rc3");
        assert!(is_at(root, &patch("rc3")));

        undo(root, &done.id).unwrap();
        assert_eq!(read(root, "System/Core.dll").unwrap(), "old core");
        assert_eq!(read(root, "System/D3D11Drv.dll"), None);
        assert!(applied(root).is_empty());
        assert!(!interrupted(root));
    }

    #[test]
    fn only_the_newest_patch_can_be_undone() {
        let dir = game();
        let root = dir.path();
        let first = apply(root, zip(FILES), &patch("a")).unwrap();
        let second = apply(root, zip(&[("System/Core.dll", "newer")]), &patch("b")).unwrap();
        assert!(undo(root, &first.id).is_err());
        undo(root, &second.id).unwrap();
        assert_eq!(read(root, "System/Core.dll").unwrap(), "new core");
        undo(root, &first.id).unwrap();
        assert_eq!(read(root, "System/Core.dll").unwrap(), "old core");
    }

    #[test]
    fn an_interrupted_patch_is_put_back_from_any_step() {
        // Steps: old core out, new core in, new file in.
        for stop_after in 0..=3 {
            let dir = game();
            let root = dir.path();
            let journal = Applied {
                id: "patch-x".into(),
                tag: "rc3".into(),
                sha256: Sha256Digest::from_bytes([1; 32]),
                applied_at: Local::now(),
                core_sha256: None,
                replaced: vec!["System/Core.dll".into()],
                added: vec!["System/D3D11Drv.dll".into()],
                complete: false,
            };
            let kept = root.join(KEPT_FOLDER).join("patch-x");
            unpack(zip(FILES), &kept.join("new")).unwrap();
            save(&kept, &journal).unwrap();
            let (core, added) = ("System/Core.dll", "System/D3D11Drv.dll");
            let steps = [
                (root.join(core), kept.join("old").join(core)),
                (kept.join("new").join(core), root.join(core)),
                (kept.join("new").join(added), root.join(added)),
            ];
            for (from, to) in &steps[..stop_after] {
                rename_into(from, to).unwrap();
            }
            assert!(interrupted(root));
            assert!(recover(root).unwrap());
            assert_eq!(read(root, core).unwrap(), "old core", "{stop_after}");
            assert_eq!(read(root, added), None, "{stop_after}");
            assert!(!recover(root).unwrap());
        }
    }

    #[test]
    fn a_bad_zip_changes_nothing() {
        for files in [
            &[("System/Core.dll", "x"), ("../evil.dll", "x")][..],
            &[("readme.txt", "x")],
        ] {
            let dir = game();
            assert!(apply(dir.path(), zip(files), &patch("x")).is_err());
            assert_eq!(read(dir.path(), "System/Core.dll").unwrap(), "old core");
            assert!(!dir.path().join("evil.dll").exists());
            assert!(journals(dir.path()).is_empty());
        }
    }

    #[test]
    fn a_core_put_back_by_steam_is_no_longer_patched() {
        let dir = game();
        apply(dir.path(), zip(FILES), &patch("rc3")).unwrap();
        fs::write(dir.path().join("System/Core.dll"), "old core").unwrap();
        assert!(in_place(dir.path()).is_none());
    }
}
