//! The few small files a release may have besides its package
//! ([`ncp_manifest::season::SeasonPatch`]), put into an installation that is
//! there. So nobody needs a second copy of the game for them.
//!
//! ```text
//! install-1/
//!   game/                          as before, and the files of the patch
//!   patch-1/                       the last patch. The game never looks here
//!     release.json, .minisig, .slhdsa   the signed list with it
//!     <sha256>                     a file that isn't in its place yet
//!     finished                     all of them are
//!   set-aside/                     files that were where one of them goes
//! ```
//!
//! # All or nothing
//!
//! The files are written into a new `patch-…` and read back first. Nothing in
//! the game has changed until then. Replacing `active.json`, which is one
//! rename, decides that the installation has the patch. Only after that are the
//! files moved to their places, and what the patch before had and this one
//! doesn't is removed ([`OpenSite::settle`]).
//!
//! That may end at any point. Whoever works on the installation next, also
//! right before a start, goes on with it first. So the game is started with all
//! of the old files or with all of the new ones, and never with some of each.
//!
//! # What isn't the launcher's
//!
//! A file where one of the patch goes, and that no patch put there, is in the
//! way: that is found out and said before anything changes
//! ([`OpenSite::in_the_way`]). One that a patch did put there and that somebody
//! changed since is moved to `set-aside`. Only files with exactly the bytes of a
//! signed list are ever removed.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};

use ncp_manifest::season::{SeasonFile, SeasonPackage, SeasonRelease};
use ncp_manifest::{Sha256Digest, TrustRoot};

use super::site::{
    is_plain_folder, numbered, remove_unnamed, OpenSite, Proof, Receipt, SiteError, FAILED,
    FINISHED, MAX_INSTALLS, RELEASE,
};
use crate::fs_util::{clear_readonly, rename_with_retry, retrying};
use crate::vault::{self, hold, make_and_hold, open_to_read, plain_len, Pending, VaultError};

pub(super) const PATCH: &str = "patch-";
const SET_ASIDE: &str = "set-aside";

/// A patch that isn't part of the installation yet: a new folder with what it
/// needs.
#[derive(Debug)]
pub struct Patch {
    name: String,
    folder: PathBuf,
    _held: [File; 2],
}

impl Patch {
    /// Write a copy of `from` for `file`, and see that it is that file.
    ///
    /// # Errors
    ///
    /// [`SiteError`]; also when `from` is another file.
    pub fn add(&self, file: &SeasonFile, from: File) -> Result<(), SiteError> {
        let mut bytes = Vec::new();
        from.take(file.size_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(VaultError::from)?;
        let path = self.folder.join(file.sha256.to_string());
        let mut to = vault::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(VaultError::from)?;
        to.write_all(&bytes).map_err(VaultError::from)?;
        to.sync_all().map_err(VaultError::from)?;
        drop(to);
        if is_right(&path, file) {
            Ok(())
        } else {
            Err(FAILED)
        }
    }
}

/// The digest of the plain file at `path`. `None` also for one with a second
/// name: nobody knows who writes to that.
fn digest_of(path: &Path) -> Option<Sha256Digest> {
    plain_len(path)?;
    let mut file = open_to_read(path).ok()?;
    vault::digest(&mut file, &AtomicBool::new(false), &AtomicU64::new(0)).ok()?
}

/// Whether exactly `file` is at `path`.
fn is_right(path: &Path, file: &SeasonFile) -> bool {
    plain_len(path) == Some(file.size_bytes) && digest_of(path) == Some(file.sha256)
}

fn is_there(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
}

/// The ones of `files` that aren't in `game`, or not as they were signed. All of
/// each is read: they are small.
#[must_use]
pub fn missing(game: &Path, files: &[SeasonFile]) -> Vec<SeasonFile> {
    let wrong = |file: &&SeasonFile| !is_right(&game.join(&file.path), file);
    files.iter().filter(wrong).cloned().collect()
}

/// Whether every file of `package` is in `game` with the right length. Says only
/// whether it is worth looking closer.
#[must_use]
pub fn looks_whole(game: &Path, package: &SeasonPackage) -> bool {
    let whole = |path: &str, len| plain_len(&game.join(path)) == Some(len);
    let mut files = package.files.iter();
    files.all(|file| whole(&file.path, file.unpacked_bytes))
}

/// Hold every folder from `game` on to where `path` is, so that none can be
/// exchanged for a link.
fn hold_way(game: &Path, path: &str) -> Result<Vec<File>, VaultError> {
    let mut held = vec![hold(game)?];
    for (end, _) in path.match_indices('/') {
        held.push(hold(&game.join(&path[..end]))?);
    }
    Ok(held)
}

impl OpenSite {
    fn install(&self, receipt: &Receipt) -> PathBuf {
        self.base().join(&receipt.install)
    }

    /// The files in the installation of `receipt` that are where one of `files`
    /// goes and that no patch put there. One with the right bytes is no trouble.
    ///
    /// # Errors
    ///
    /// [`SiteError`] when one of the folders on the way isn't one.
    pub fn in_the_way(
        &self,
        receipt: &Receipt,
        files: &[SeasonFile],
    ) -> Result<Vec<PathBuf>, SiteError> {
        let game = self.site().game(receipt);
        let ours = |path: &str| {
            let mut patched = receipt.patch.iter().flat_map(|patch| &patch.files);
            patched.any(|file| file.path == path)
        };
        let mut found = Vec::new();
        for file in files {
            let _held = hold_way(&game, &file.path)?;
            let at = game.join(&file.path);
            if is_there(&at) && !is_right(&at, file) && !ours(&file.path) {
                found.push(at);
            }
        }
        Ok(found)
    }

    /// Make a new folder for a patch of the installation in `receipt`, with the
    /// signed list of the release it is to become.
    ///
    /// # Errors
    ///
    /// [`SiteError`]; the installation is as before.
    pub fn begin_patch(&self, receipt: &Receipt, proof: Proof<'_>) -> Result<Patch, SiteError> {
        let install = self.install(receipt);
        let held = hold(&install)?;
        for number in 1..=MAX_INSTALLS {
            let name = format!("{PATCH}{number}");
            let folder = install.join(&name);
            if is_there(&folder) {
                continue;
            }
            let new = make_and_hold(&folder)?;
            proof.write(&folder)?;
            return Ok(Patch {
                name,
                folder,
                _held: [held, new],
            });
        }
        Err(FAILED)
    }

    /// The receipt of the installation with `patch`, and `active.json` for it.
    /// Committing that is what makes the patch a part of the installation.
    /// `package` is the one it was unpacked from, and nothing but the patch may
    /// be different from `before`.
    ///
    /// # Errors
    ///
    /// [`SiteError`] when it can't be written.
    pub fn finish_patch(
        &self,
        patch: &Patch,
        before: &Receipt,
        release: &SeasonRelease,
        package: &SeasonPackage,
    ) -> Result<(Receipt, Pending), SiteError> {
        if before.archive_sha256 != package.sha256 {
            return Err(FAILED);
        }
        vault::sync_folder(&patch.folder);
        self.receipt(&before.install, Some(patch.name.clone()), release, package)
    }

    /// Put the files of the patch the installation has into their places, if
    /// they aren't there yet, and remove what it doesn't have any more. Not
    /// while a game runs from there, which `busy` says. `keys` are the season's.
    ///
    /// Comes back with the new places of files that weren't the launcher's. If
    /// something doesn't work, the next call tries again; [`missing`] tells.
    pub fn settle(&self, keys: &TrustRoot, busy: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
        let mut moved = Vec::new();
        let Some(receipt) = self.site().look() else {
            return moved;
        };
        let (install, game) = (self.install(&receipt), self.site().game(&receipt));
        if busy(&game) {
            return moved;
        }
        let Ok(_held) = hold(&install) else {
            return moved;
        };
        let done = receipt.patch_folder.as_ref().is_none_or(|name| {
            let folder = install.join(name);
            plain_len(&folder.join(FINISHED)).is_some()
                || (self.put_in_place(&receipt, &folder, keys, &mut moved)
                    && Pending::write(&folder.join(FINISHED), b"")
                        .is_ok_and(|mark| mark.commit().is_ok()))
        });
        if done {
            self.remove_patches(&install, receipt.patch_folder.as_deref());
        }
        moved
    }

    /// `true` when everything is as the signed list in `folder` says.
    fn put_in_place(
        &self,
        receipt: &Receipt,
        folder: &Path,
        keys: &TrustRoot,
        moved: &mut Vec<PathBuf>,
    ) -> bool {
        let (install, game) = (self.install(receipt), self.site().game(receipt));
        // Not what the receipt says: that isn't signed.
        let signed = self.kept(folder, keys);
        let Some(release) = signed.filter(|kept| kept.sha256 == receipt.manifest_sha256) else {
            return false;
        };
        let known = self.known(&install, keys);
        let wanted = release.addons(self.site().target());
        let paths: BTreeSet<&str> = known
            .iter()
            .chain(wanted)
            .map(|file| file.path.as_str())
            .collect();
        let mut all = true;
        for path in paths {
            let Ok(_held) = hold_way(&game, path) else {
                all = false;
                continue;
            };
            let at = game.join(path);
            let wanted = wanted.iter().find(|file| file.path == path);
            if wanted.is_some_and(|file| is_right(&at, file)) {
                continue;
            }
            if is_there(&at) && !clear(&at, path, &known, &install, moved) {
                all = false;
                continue;
            }
            if let Some(file) = wanted {
                let staged = folder.join(file.sha256.to_string());
                all &= is_right(&staged, file) && rename_with_retry(&staged, &at).is_ok();
            }
            if let Some(folder) = at.parent() {
                vault::sync_folder(folder);
            }
        }
        all
    }

    /// Every file that a signed list in this installation puts on top of its
    /// package: the one it was made from, and those of its patches.
    fn known(&self, install: &Path, keys: &TrustRoot) -> Vec<SeasonFile> {
        let target = self.site().target();
        patches(install)
            .into_iter()
            .chain([install.to_path_buf()])
            .filter_map(|folder| self.kept(&folder, keys))
            .flat_map(|kept| kept.addons(target).to_vec())
            .collect()
    }

    /// Remove the files that patches put into the installation in `install`,
    /// which isn't played any more. `kept` is the list it was made from. One
    /// that somebody changed stays.
    pub(super) fn remove_addons(
        &self,
        install: &Path,
        game: &Path,
        kept: &SeasonRelease,
        finished: bool,
        keys: &TrustRoot,
    ) {
        let own = kept.addons(self.site().target());
        for file in self.known(install, keys) {
            // One that was never finished may have half of one.
            let path = game.join(&file.path);
            let half = !finished && own.contains(&file) && plain_len(&path).is_some();
            if hold_way(game, &file.path).is_ok() && (half || is_right(&path, &file)) {
                let _ = clear_readonly(&path);
                let _ = fs::remove_file(&path);
            }
        }
    }

    /// Remove the folders of all patches of an installation but `active`, as far
    /// as the launcher made them.
    pub(super) fn remove_patches(&self, install: &Path, active: Option<&str>) {
        for folder in patches(install) {
            if active.is_some_and(|active| folder.ends_with(active)) {
                continue;
            }
            for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let name = name.to_str().unwrap_or_default();
                let staged = Sha256Digest::from_hex(name).is_ok();
                let ours = staged || name == FINISHED || RELEASE.contains(&name);
                if ours && plain_len(&path).is_some() {
                    let _ = clear_readonly(&path);
                    let _ = retrying(|| fs::remove_file(&path));
                }
            }
            remove_unnamed(&folder);
            let _ = fs::remove_dir(&folder);
        }
        let _ = fs::remove_dir(install.join(SET_ASIDE));
    }
}

/// The folders of patches in an installation, finished or not.
fn patches(install: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(install).into_iter().flatten().flatten();
    entries
        .filter(|entry| {
            let name = entry.file_name();
            name.to_str()
                .is_some_and(|name| numbered(PATCH, name).is_some())
        })
        .map(|entry| entry.path())
        .filter(|path| is_plain_folder(path))
        .collect()
}

/// Make room at `at`, which is `path` in the game: remove a file with the bytes
/// of a signed list, and move anything else out of the game.
fn clear(
    at: &Path,
    path: &str,
    known: &[SeasonFile],
    install: &Path,
    moved: &mut Vec<PathBuf>,
) -> bool {
    let mut listed = known.iter().filter(|file| file.path == path);
    if listed.any(|file| is_right(at, file)) {
        return clear_readonly(at).is_ok() && retrying(|| fs::remove_file(at)).is_ok();
    }
    let aside = install.join(SET_ASIDE);
    let (Ok(_held), Some(name)) = (make_and_hold(&aside), at.file_name()) else {
        return false;
    };
    for number in 1..=MAX_INSTALLS {
        let to = aside.join(format!("{number}-{}", name.to_string_lossy()));
        if is_there(&to) {
            continue;
        }
        let gone = rename_with_retry(at, &to).is_ok();
        if gone {
            moved.push(to);
        }
        return gone;
    }
    false
}
