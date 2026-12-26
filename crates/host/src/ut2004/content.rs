//! The community's maps and packages: which the install lacks, and putting a
//! downloaded one in place.

use std::fs::{self, File};
use std::io;
use std::path::Path;

use chrono::Local;
use ncp_manifest::ut2004::{is_content_path, ContentFile};
use ncp_manifest::Sha256Digest;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::KEPT_FOLDER;
use crate::fs_util::{annotate, rename_with_retry};
use crate::ut99::commit::{finish, persist_over};

/// The files of `wanted` the install at `root` lacks or has in another
/// version. A file of the right size is read to compare it.
#[must_use]
pub fn missing<'a>(root: &Path, wanted: &'a [ContentFile]) -> Vec<&'a ContentFile> {
    wanted
        .iter()
        .filter(|f| {
            let path = root.join(&f.path);
            let size_matches =
                fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == f.artifact.size_bytes);
            !(size_matches && digest(&path).ok() == Some(f.artifact.sha256))
        })
        .collect()
}

/// Copy the verified `download` of `file` into the install at `root`. A
/// different file of that name moves to the launcher's folder in the install
/// first, so nothing of the player's is lost.
///
/// # Errors
///
/// A path that is not a content path, bytes that changed since they were
/// verified, or any I/O error.
pub fn place(root: &Path, file: &ContentFile, download: &Path) -> io::Result<()> {
    if !is_content_path(&file.path) {
        return Err(io::Error::other(format!(
            "{:?} is not a content file",
            file.path
        )));
    }
    let target = root.join(&file.path);
    let folder = target
        .parent()
        .ok_or_else(|| io::Error::other("no folder"))?;
    fs::create_dir_all(folder).map_err(|e| annotate(e, "create", folder))?;
    let mut tmp = NamedTempFile::new_in(folder).map_err(|e| annotate(e, "write in", folder))?;
    io::copy(&mut File::open(download)?, &mut tmp).map_err(|e| annotate(e, "write", &target))?;
    let tmp = finish(tmp)?;
    if digest(&tmp)? != file.artifact.sha256 {
        return Err(io::Error::other(format!(
            "{} changed while it was copied",
            file.path
        )));
    }
    let mut kept = None;
    if target.symlink_metadata().is_ok() {
        let aside = root
            .join(KEPT_FOLDER)
            .join("replaced")
            .join(Local::now().format("%Y%m%d-%H%M%S%.3f").to_string())
            .join(&file.path);
        if let Some(parent) = aside.parent() {
            fs::create_dir_all(parent)?;
        }
        rename_with_retry(&target, &aside).map_err(|e| annotate(e, "move aside", &target))?;
        kept = Some(aside);
    }
    persist_over(tmp, &target).map_err(|e| {
        if let Some(aside) = kept {
            let _ = rename_with_retry(&aside, &target);
        }
        annotate(e, "place", &target)
    })
}

fn digest(path: &Path) -> io::Result<Sha256Digest> {
    let mut hasher = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(Sha256Digest::from_bytes(hasher.finalize().into()))
}

#[cfg(test)]
mod tests {
    use ncp_manifest::ut99::Artifact;

    use super::*;

    #[test]
    fn places_a_map_and_keeps_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let (root, download) = (dir.path().join("game"), dir.path().join("dl"));
        fs::create_dir_all(root.join("Maps")).unwrap();
        fs::write(root.join("Maps/DM-A.ut2"), "old map").unwrap();
        fs::write(&download, "new map").unwrap();
        let file = ContentFile {
            path: "Maps/DM-A.ut2".into(),
            artifact: Artifact {
                url: "https://example.com/a".into(),
                sha256: digest(&download).unwrap(),
                size_bytes: 7,
            },
        };
        let wanted = [file.clone()];
        assert_eq!(missing(&root, &wanted).len(), 1);
        place(&root, &file, &download).unwrap();
        assert!(missing(&root, &wanted).is_empty());
        let stamp = fs::read_dir(root.join(KEPT_FOLDER).join("replaced"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(
            fs::read_to_string(stamp.path().join("Maps/DM-A.ut2")).unwrap(),
            "old map"
        );
        // Bytes other than the signed ones are never placed.
        fs::write(&download, "bad map").unwrap();
        assert!(place(&root, &file, &download).is_err());
        assert_eq!(
            fs::read_to_string(root.join("Maps/DM-A.ut2")).unwrap(),
            "new map"
        );
    }
}
