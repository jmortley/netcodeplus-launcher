//! Copies of the player's two settings files, taken before the launcher
//! changes either, kept in the launcher's own data folder (they hold saved
//! server passwords, so they never go anywhere else).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use ncp_manifest::ut2004::IniFile;
use serde::{Deserialize, Serialize};

use super::state::write_json;
use crate::fs_util::annotate;

/// How many backups are kept.
pub const KEPT: usize = 20;

const META: &str = "backup.json";

/// One backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    /// Its folder name.
    pub id: String,
    /// When it was taken.
    pub taken_at: DateTime<Local>,
    /// What it was taken before, in words for the player.
    pub reason: String,
    /// The install the files came from.
    pub root: PathBuf,
}

/// Copy the settings files of the install at `root` into `backups`, then
/// delete the oldest beyond [`KEPT`].
///
/// # Errors
///
/// Any I/O error; nothing is left behind then.
pub fn take(backups: &Path, root: &Path, reason: &str) -> io::Result<Backup> {
    let taken_at = Local::now();
    let stamp = taken_at.format("%Y%m%d-%H%M%S").to_string();
    fs::create_dir_all(backups)?;
    let (id, dir) = free_folder(backups, &stamp)?;
    let backup = Backup {
        id,
        taken_at,
        reason: reason.to_string(),
        root: root.to_path_buf(),
    };
    let copied = (|| {
        for file in IniFile::ALL {
            let from = root.join("System").join(file.name());
            if from.is_file() {
                fs::copy(&from, dir.join(file.name()))
                    .map_err(|e| annotate(e, "back up", &from))?;
            }
        }
        // Last, so a folder without it is not a backup.
        write_json(&dir.join(META), &serde_json::to_vec_pretty(&backup)?).map_err(io::Error::other)
    })();
    if let Err(e) = copied {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    for old in list(backups).into_iter().skip(KEPT) {
        let _ = fs::remove_dir_all(backups.join(&old.id));
    }
    Ok(backup)
}

/// Make a new folder in `dir` named `stamp`, or `stamp-2` and so on.
pub(super) fn free_folder(dir: &Path, stamp: &str) -> io::Result<(String, PathBuf)> {
    for n in 1..1000 {
        let id = if n == 1 {
            stamp.to_string()
        } else {
            format!("{stamp}-{n}")
        };
        let path = dir.join(&id);
        match fs::create_dir(&path) {
            Ok(()) => return Ok((id, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(annotate(e, "create", &path)),
        }
    }
    Err(io::Error::other("no free folder name"))
}

/// Every backup in `backups`, newest first.
#[must_use]
pub fn list(backups: &Path) -> Vec<Backup> {
    let mut found: Vec<Backup> = fs::read_dir(backups)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let bytes = fs::read(entry.path().join(META)).ok()?;
            let backup: Backup = serde_json::from_slice(&bytes).ok()?;
            // The folder's own name counts, so a file can't point elsewhere.
            (entry.file_name().to_str() == Some(&backup.id)).then_some(backup)
        })
        .collect();
    found.sort_by(|a, b| (b.taken_at, &b.id).cmp(&(a.taken_at, &a.id)));
    found
}

/// Put the files of backup `id` back into the install at `root`, after a
/// backup of what is there now.
///
/// # Errors
///
/// No such backup, one of another install, or any I/O error.
pub fn restore(backups: &Path, root: &Path, id: &str) -> io::Result<()> {
    let backup = list(backups)
        .into_iter()
        .find(|b| b.id == id)
        .ok_or_else(|| io::Error::other("that backup is gone"))?;
    if backup.root != root {
        return Err(io::Error::other(
            "that backup is of another UT2004 folder; switch to it first",
        ));
    }
    let dir = backups.join(&backup.id);
    // Read before the new backup is taken, which may retire this one.
    let mut files = Vec::new();
    for file in IniFile::ALL {
        let from = dir.join(file.name());
        if from.is_file() {
            files.push((
                file,
                fs::read(&from).map_err(|e| annotate(e, "read", &from))?,
            ));
        }
    }
    take(backups, root, "Before restoring a backup")?;
    super::settings::write_files(&root.join("System"), &files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_what_was_backed_up_and_backs_up_first() {
        let dir = tempfile::tempdir().unwrap();
        let (root, backups) = (dir.path().join("game"), dir.path().join("backups"));
        let system = root.join("System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("UT2004.ini"), "[A]\r\nx=1\r\n").unwrap();
        fs::write(system.join("User.ini"), "[B]\r\ny=1\r\n").unwrap();
        let first = take(&backups, &root, "one").unwrap();
        fs::write(system.join("UT2004.ini"), "changed").unwrap();
        restore(&backups, &root, &first.id).unwrap();
        assert_eq!(
            fs::read_to_string(system.join("UT2004.ini")).unwrap(),
            "[A]\r\nx=1\r\n"
        );
        assert_eq!(list(&backups).len(), 2);
        assert!(restore(&backups, &root, "../game").is_err());
        assert!(restore(&backups, &dir.path().join("other"), &first.id).is_err());
    }

    #[test]
    fn keeps_only_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..KEPT + 3 {
            take(dir.path(), Path::new("nowhere"), "x").unwrap();
        }
        assert_eq!(list(dir.path()).len(), KEPT);
    }
}
