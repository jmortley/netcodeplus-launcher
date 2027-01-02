//! The folder the player chose, and what the launcher makes in it.
//!
//! ```text
//! <chosen folder>/UT4-Season6/       the launcher's own, or it stays away
//!   launcher.json                    says so
//!   windows-x86_64/                  one for each system
//!     lock                           held by the one launcher that works here
//!     active.json                    which installation is played, and what it is
//!     install-1/
//!       release.json, .minisig, .slhdsa   the signed list it was made from
//!       finished                     every file was read back and was right
//!       game/                        the package's files
//!       patch-1/                     what was put on top of them later
//!     install-2/                     an update or a repair, until it is active
//! ```
//!
//! The files of a package are never changed. An update or a repair is unpacked
//! into a new `install-…` next to it, read back, and becomes the active one when
//! `active.json` is replaced, which is one rename. Whatever ends before that
//! leaves the active one as it was. What isn't active any more is removed
//! later, file by file, and only files the launcher put there: anything else a
//! player has in it stays, and so does the folder around it.
//!
//! A release that only has a few small files more than its package doesn't need
//! another copy of the game for them: see [`super::patch`].
//!
//! # Links
//!
//! The chosen folder is resolved once, when it is chosen, and what is kept and
//! shown is the real place. From then on nothing on the way there may be a
//! link: it is resolved again before anything is written, and on Windows the
//! folders are held open so that nobody can exchange them meanwhile.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::SystemTime;

use ncp_manifest::season::{
    PackageFile, ProfileMigration, SeasonFile, SeasonPackage, SeasonRelease, Target,
};
use ncp_manifest::{ManifestSignatures, Sha256Digest, TrustRoot};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::platform;
use super::unpack::walk;
use crate::fs_util::clear_readonly;
use crate::install::is_ut4_install_root;
use crate::vault::{self, hold, is_reparse, make_and_hold, open_own, open_to_read, plain_len};
use crate::vault::{Pending, VaultError};

/// The one folder the launcher makes where the player says.
const ROOT: &str = "UT4-Season6";
const MARK: &str = "launcher.json";
const LOCK: &str = "lock";
const ACTIVE: &str = "active.json";
const INSTALL: &str = "install-";
pub(super) const RELEASE: [&str; 3] = [
    "release.json",
    "release.json.minisig",
    "release.json.slhdsa",
];
pub(super) const FINISHED: &str = "finished";
const GAME: &str = "game";

/// How many installations there may be next to each other. More than two only
/// while something keeps old ones from being removed.
pub(super) const MAX_INSTALLS: u32 = 99;
/// The most any of the launcher's own files here may be read to. The signed
/// list is the longest.
const MAX_RECORD: u64 = 4 * 1024 * 1024;
/// The longest path Windows gives a program that doesn't ask for more, with its
/// end mark.
const WINDOWS_PATH: usize = 260;

/// What is wrong with a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteError {
    /// There is a folder of that name that the launcher didn't make.
    Taken,
    /// The game can't be put there: a network folder, one that belongs to
    /// something else, or one whose name can't be written down.
    Unsuitable,
    /// It is too deep for Windows.
    TooLong,
    /// Its drive is set up so that no program on it can be started.
    NoPrograms,
    /// It isn't there.
    Missing,
    /// No permission to write there.
    NoAccess,
    /// The drive, a link on the way, or another launcher.
    Disk(VaultError),
}

impl From<VaultError> for SiteError {
    fn from(error: VaultError) -> Self {
        Self::Disk(error)
    }
}

impl From<std::io::Error> for SiteError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::NotFound => Self::Missing,
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Self::NoAccess,
            _ => Self::Disk(error.into()),
        }
    }
}

/// `launcher.json`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    schema: u32,
    made_by: String,
    channel: String,
}

impl Mark {
    fn new(channel: &str) -> Self {
        Self {
            schema: 1,
            made_by: "UT Community Launcher".into(),
            channel: channel.into(),
        }
    }
}

/// `active.json`: what the installation is that is played.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    schema: u32,
    /// The season it belongs to.
    pub channel: String,
    /// The system it is for.
    pub target: Target,
    /// Its folder.
    pub(super) install: String,
    /// The release it was made from, by number, name and the SHA-256 of its
    /// signed list.
    pub sequence: u64,
    /// The name of that release.
    pub build_id: String,
    /// The SHA-256 of its signed list.
    pub manifest_sha256: Sha256Digest,
    /// The SHA-256 of the package it was unpacked from. Two releases with the
    /// same package and the same patch are the same game.
    pub archive_sha256: Sha256Digest,
    /// What it has besides that package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<Overlay>,
    /// The folder of the last patch that was put on top of it, if one was. The
    /// folder also stands for one that took things away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) patch_folder: Option<String>,
}

/// What a patch adds to an installation ([`ncp_manifest::season::SeasonPatch`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// The patch, by name.
    pub id: String,
    /// The signed list of the release it was made for, by SHA-256.
    pub base_manifest_sha256: Sha256Digest,
    /// What has to be done to the player's settings.
    pub profile_migration: ProfileMigration,
    /// Its files, by path.
    pub files: Vec<SeasonFile>,
}

impl Overlay {
    /// What `release` adds to its package for `target`.
    #[must_use]
    pub fn of(release: &SeasonRelease, target: Target) -> Option<Self> {
        let patch = release.patch()?;
        let mut files = release.addons(target).to_vec();
        files.sort_by(|one, other| one.path.cmp(&other.path));
        Some(Self {
            id: patch.id.clone(),
            base_manifest_sha256: patch.base.manifest_sha256,
            profile_migration: patch.profile_migration,
            files,
        })
    }

    /// Whether `other` makes the same game: the names of both don't matter, nor
    /// what either has for another system.
    #[must_use]
    pub fn is_same_game(&self, other: &Self) -> bool {
        (self.profile_migration, &self.files) == (other.profile_migration, &other.files)
    }
}

impl Receipt {
    /// The one number for the fields above: a launcher that only knows the first
    /// must not take a patched game for one without a patch.
    fn schema_for(patch: Option<&Overlay>, folder: Option<&String>) -> u32 {
        if patch.is_none() && folder.is_none() {
            1
        } else {
            2
        }
    }

    /// Whether it is one that [`OpenSite::receipt`] could have written: the number
    /// fits what is in it, and it names no other folders and files than the
    /// launcher does.
    fn is_sound(&self) -> bool {
        let addons = self.target.addons();
        self.schema == Self::schema_for(self.patch.as_ref(), self.patch_folder.as_ref())
            && numbered(INSTALL, &self.install).is_some()
            && self
                .patch_folder
                .as_ref()
                .is_none_or(|name| numbered(super::patch::PATCH, name).is_some())
            && self
                .patch
                .iter()
                .flat_map(|patch| &patch.files)
                .all(|file| addons.contains(&file.path.as_str()))
    }
}

/// The number in the name of a folder the launcher numbers: `before` and 1 to
/// [`MAX_INSTALLS`].
pub(super) fn numbered(before: &str, name: &str) -> Option<u32> {
    let number: u32 = name.strip_prefix(before)?.parse().ok()?;
    let ours = (1..=MAX_INSTALLS).contains(&number) && name == format!("{before}{number}");
    ours.then_some(number)
}

/// Where the game is or will be for one system. Making one changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    channel: String,
    target: Target,
    /// What the player chose, resolved.
    folder: PathBuf,
}

/// The real place of a folder, as programs are told it.
fn real(folder: &Path) -> Result<PathBuf, SiteError> {
    let real = fs::canonicalize(folder)?;
    #[cfg(windows)]
    let real = {
        use std::path::{Component, Prefix};
        // `\\?\C:\…`, without the part that only some programs understand.
        let mut parts = real.components();
        let drive = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => char::from(letter),
                _ => return Err(SiteError::Unsuitable),
            },
            _ => return Err(SiteError::Unsuitable),
        };
        let mut plain = PathBuf::from(format!("{drive}:\\"));
        plain.extend(parts.filter(|part| matches!(part, Component::Normal(_))));
        plain
    };
    // It is shown, and kept as text.
    real.to_str().ok_or(SiteError::Unsuitable)?;
    Ok(real)
}

/// Read one of the launcher's own small files. `None` when it is missing, a
/// link, too long or not what it should be.
fn read_own<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&read_bytes(path)?).ok()
}

fn read_bytes(path: &Path) -> Option<Vec<u8>> {
    plain_len(path).filter(|len| *len <= MAX_RECORD)?;
    let mut bytes = Vec::new();
    let file = open_to_read(path).ok()?;
    file.take(MAX_RECORD).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

pub(super) fn is_plain_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_reparse(&meta))
}

/// The small files in `folder` that were about to get their name when the PC or
/// the launcher ended ([`Pending`]).
fn unnamed(folder: &Path) -> Vec<PathBuf> {
    let is_one = |path: &PathBuf| {
        let name = path.file_name().and_then(|name| name.to_str());
        let end = name.and_then(|name| name.strip_prefix(".tmp"));
        end.is_some_and(|end| end.len() == 6 && end.bytes().all(|b| b.is_ascii_alphanumeric()))
            && plain_len(path).is_some_and(|len| len <= MAX_RECORD)
    };
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).filter(is_one).collect()
}

pub(super) fn remove_unnamed(folder: &Path) {
    for path in unnamed(folder) {
        let _ = fs::remove_file(path);
    }
}

impl Site {
    /// The site in a `folder` that was accepted by [`Self::choose`] before.
    #[must_use]
    pub fn at(folder: &Path, target: Target, channel: &str) -> Self {
        Self {
            channel: channel.into(),
            target,
            folder: folder.to_path_buf(),
        }
    }

    /// Where the game goes if the player doesn't care: into the folder `name` in
    /// `base`, which may not be there yet ([`platform::usual_folder`]).
    ///
    /// # Errors
    ///
    /// [`SiteError`] as from [`Self::choose`].
    pub fn usual(
        base: &Path,
        name: &str,
        target: Target,
        channel: &str,
        keep_out: &[PathBuf],
    ) -> Result<Self, SiteError> {
        let folder = base.join(name);
        let folder = if folder.exists() {
            real(&folder)?
        } else {
            real(base)?.join(name)
        };
        let site = Self::at(&folder, target, channel);
        site.check(keep_out)?;
        Ok(site)
    }

    /// Whether a site that was chosen before can still be used.
    ///
    /// # Errors
    ///
    /// [`SiteError`] says why it can't.
    pub fn recheck(&self, keep_out: &[PathBuf]) -> Result<(), SiteError> {
        if real(&self.folder)? != self.folder {
            return Err(VaultError::Linked.into());
        }
        self.check(keep_out)
    }

    /// The site in the folder a player picked, if the game can go there. Makes
    /// nothing that stays.
    ///
    /// # Errors
    ///
    /// [`SiteError`] says why it can't.
    pub fn choose(
        folder: &Path,
        target: Target,
        channel: &str,
        keep_out: &[PathBuf],
    ) -> Result<Self, SiteError> {
        let mut folder = real(folder)?;
        if !folder.is_dir() {
            return Err(SiteError::Unsuitable);
        }
        // They picked the launcher's folder and not the one it is in.
        let own = Some(Mark::new(channel));
        if folder.ends_with(ROOT) && read_own(&folder.join(MARK)) == own {
            folder.pop();
        }
        let site = Self::at(&folder, target, channel);
        site.check(keep_out)?;
        // Says now what would otherwise be found out after the download.
        tempfile::tempfile_in(&folder)?;
        Ok(site)
    }

    /// The rules that need nothing to be written. `keep_out` are folders with
    /// something else in them: the downloads, settings, profiles.
    fn check(&self, keep_out: &[PathBuf]) -> Result<(), SiteError> {
        let root = self.root();
        for other in keep_out {
            // Resolved like the site, if it is there to resolve.
            let other = real(other).unwrap_or_else(|_| other.clone());
            if root.starts_with(&other) || other.starts_with(&root) {
                return Err(SiteError::Unsuitable);
            }
        }
        // Not inside another game.
        if self.folder.ancestors().any(is_ut4_install_root) {
            return Err(SiteError::Unsuitable);
        }
        if platform::forbids_programs(&self.folder) {
            return Err(SiteError::NoPrograms);
        }
        self.owner()?;
        Ok(())
    }

    /// Whether the launcher's folder is there. `false` also for an empty one, or
    /// one with nothing but a mark that never got its name: it was made by a
    /// launcher that got no further, or doesn't matter.
    fn owner(&self) -> Result<bool, SiteError> {
        let root = self.root();
        match fs::symlink_metadata(&root) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
            Ok(meta) if !meta.is_dir() || is_reparse(&meta) => return Err(SiteError::Taken),
            Ok(_) => {}
        }
        if read_own(&root.join(MARK)) == Some(Mark::new(&self.channel)) {
            return Ok(true);
        }
        if fs::read_dir(&root)?.count() == unnamed(&root).len() {
            Ok(false)
        } else {
            Err(SiteError::Taken)
        }
    }

    /// What the player chose, resolved.
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The system it is for.
    #[must_use]
    pub fn target(&self) -> Target {
        self.target
    }

    /// The launcher's folder in it, to be shown.
    #[must_use]
    pub fn root(&self) -> PathBuf {
        self.folder.join(ROOT)
    }

    pub(super) fn base(&self) -> PathBuf {
        self.root().join(self.target.id())
    }

    /// Where the files of an installation are.
    #[must_use]
    pub fn game(&self, receipt: &Receipt) -> PathBuf {
        self.base().join(&receipt.install).join(GAME)
    }

    /// Whether every file of `package` gets a path its system can use.
    ///
    /// # Errors
    ///
    /// [`SiteError::TooLong`] when not.
    pub fn fits(&self, package: &SeasonPackage) -> Result<(), SiteError> {
        if self.target != Target::Windows {
            return Ok(());
        }
        let game = self
            .base()
            .join(format!("{INSTALL}{MAX_INSTALLS}"))
            .join(GAME);
        let before = game.to_string_lossy().encode_utf16().count();
        // The paths in the list are plain ASCII. Two more: a separator before
        // and the end mark after.
        let longest = package.files.iter().map(|file| file.path.len()).max();
        if before + longest.unwrap_or(0) + 2 > WINDOWS_PATH {
            return Err(SiteError::TooLong);
        }
        Ok(())
    }

    /// The installation that is played, if there is one. Takes no lock and
    /// changes nothing. It is only as good as `active.json`, which anybody can
    /// write: the caller compares it with what it knows itself.
    #[must_use]
    pub fn look(&self) -> Option<Receipt> {
        if real(&self.folder).ok()? != self.folder || !self.owner().ok()? {
            return None;
        }
        let base = self.base();
        if !is_plain_folder(&base) {
            return None;
        }
        let receipt: Receipt = read_own(&base.join(ACTIVE))?;
        let ours = receipt.is_sound()
            && receipt.channel == self.channel
            && receipt.target == self.target
            && is_plain_folder(&base.join(&receipt.install))
            && is_plain_folder(&self.game(&receipt));
        ours.then_some(receipt)
    }

    /// Take the site for work, making what isn't there.
    ///
    /// # Errors
    ///
    /// [`SiteError`]; [`VaultError::InUse`] while another launcher has it.
    pub fn open(&self) -> Result<OpenSite, SiteError> {
        // At most the last folder of the way is new: the usual one.
        match fs::create_dir(&self.folder) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let mut held = vec![hold(&self.folder)?];
        // Now that it can't be exchanged any more.
        if real(&self.folder)? != self.folder {
            return Err(VaultError::Linked.into());
        }
        let root = self.root();
        if !self.owner()? {
            match make_and_hold(&root) {
                Ok(folder) => held.push(folder),
                Err(VaultError::Failed) => return Err(SiteError::NoAccess),
                Err(error) => return Err(error.into()),
            }
            let mark = serde_json::to_vec(&Mark::new(&self.channel)).map_err(|_| FAILED)?;
            Pending::write(&root.join(MARK), &mark)?.commit()?;
        } else {
            held.push(hold(&root)?);
        }
        let base = self.base();
        held.push(make_and_hold(&base)?);
        let lock = open_own(&base.join(LOCK))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(VaultError::InUse.into()),
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        remove_unnamed(&root);
        remove_unnamed(&base);
        Ok(OpenSite {
            site: self.clone(),
            base,
            _held: held,
            _lock: lock,
        })
    }
}

pub(super) const FAILED: SiteError = SiteError::Disk(VaultError::Failed);

/// The signed list of a release, as it came.
#[derive(Debug, Clone, Copy)]
pub struct Proof<'a> {
    /// The document.
    pub bytes: &'a [u8],
    /// Its two signatures.
    pub signatures: &'a ManifestSignatures,
}

impl Proof<'_> {
    /// Write all three into `folder`, the document last.
    pub(super) fn write(&self, folder: &Path) -> Result<(), SiteError> {
        let [json, minisig, slh_dsa] = RELEASE;
        for (name, bytes) in [
            (minisig, self.signatures.minisig.as_bytes()),
            (slh_dsa, self.signatures.slh_dsa.as_bytes()),
            (json, self.bytes),
        ] {
            Pending::write(&folder.join(name), bytes)?.commit()?;
        }
        Ok(())
    }
}

/// A site, taken for work until this is dropped.
#[derive(Debug)]
pub struct OpenSite {
    site: Site,
    base: PathBuf,
    _held: Vec<File>,
    _lock: File,
}

impl OpenSite {
    /// The site.
    #[must_use]
    pub fn site(&self) -> &Site {
        &self.site
    }

    /// Make a new folder for an installation, with the list it will be made
    /// from, so that whoever finds it unfinished knows what is in it.
    ///
    /// # Errors
    ///
    /// [`SiteError`]; nothing is active that wasn't before.
    pub fn begin(&self, proof: Proof<'_>) -> Result<Setup, SiteError> {
        for number in 1..=MAX_INSTALLS {
            let name = format!("{INSTALL}{number}");
            let folder = self.base.join(&name);
            // Never one that is there, whatever is in it.
            match fs::symlink_metadata(&folder) {
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let mut held = vec![make_and_hold(&folder)?];
            proof.write(&folder)?;
            let game = folder.join(GAME);
            held.push(make_and_hold(&game)?);
            return Ok(Setup {
                name,
                folder,
                game,
                made: BTreeSet::new(),
                _held: held,
            });
        }
        Err(FAILED)
    }

    /// The receipt of an installation that was read back and is right, and
    /// `active.json` for it, ready to replace the one before. Committing it is
    /// what makes the installation the one that is played.
    ///
    /// # Errors
    ///
    /// [`SiteError`] when it can't be written.
    pub fn finish(
        &self,
        setup: &Setup,
        release: &SeasonRelease,
        package: &SeasonPackage,
    ) -> Result<(Receipt, Pending), SiteError> {
        Pending::write(&setup.folder.join(FINISHED), b"")?.commit()?;
        vault::sync_folder(&setup.game);
        self.receipt(&setup.name, None, release, package)
    }

    /// The receipt of `install` once it is what `release` says.
    pub(super) fn receipt(
        &self,
        install: &str,
        patch_folder: Option<String>,
        release: &SeasonRelease,
        package: &SeasonPackage,
    ) -> Result<(Receipt, Pending), SiteError> {
        let patch = Overlay::of(release, self.site.target);
        let receipt = Receipt {
            schema: Receipt::schema_for(patch.as_ref(), patch_folder.as_ref()),
            channel: self.site.channel.clone(),
            target: self.site.target,
            install: install.into(),
            sequence: release.manifest.sequence,
            build_id: release.manifest.build_id.clone(),
            manifest_sha256: release.sha256,
            archive_sha256: package.sha256,
            patch,
            patch_folder,
        };
        let bytes = serde_json::to_vec(&receipt).map_err(|_| FAILED)?;
        let pending = Pending::write(&self.base.join(ACTIVE), &bytes)?;
        Ok((receipt, pending))
    }

    /// Remove every installation that isn't the active one, as far as the
    /// launcher made it. `busy` says whether a game runs from a folder; then it
    /// stays for the next time. `keys` are the season's.
    ///
    /// Comes back with the folders that still have something of the player's own
    /// in them.
    pub fn sweep(&self, keys: &TrustRoot, busy: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
        let active = self.site.look().map(|receipt| receipt.install);
        // A missing receipt is as inconclusive as a damaged one. Keep every
        // finished game until a replacement is known to be active.
        let unsure = active.is_none();
        let mut kept = Vec::new();
        for number in 1..=MAX_INSTALLS {
            let name = format!("{INSTALL}{number}");
            let folder = self.base.join(&name);
            if active.as_ref() == Some(&name)
                || !is_plain_folder(&folder)
                || (unsure && folder.join(FINISHED).try_exists().unwrap_or(true))
                || busy(&folder.join(GAME))
            {
                continue;
            }
            if !self.remove(&folder, keys) {
                kept.push(folder);
            }
        }
        kept
    }

    /// Remove what the launcher put into `folder`. `true` when all of it is
    /// gone.
    fn remove(&self, folder: &Path, keys: &TrustRoot) -> bool {
        let mark = folder.join(FINISHED);
        let finished = plain_len(&mark).is_some();
        let since = changed_at(&mark);
        let game = folder.join(GAME);
        // The list is there before the first file is.
        if fs::symlink_metadata(&game).is_ok() {
            let (Some(kept), true, Ok(there)) =
                (self.kept(folder, keys), is_plain_folder(&game), walk(&game))
            else {
                return false;
            };
            let Some(package) = kept.package(self.site.target) else {
                return false;
            };
            let files = &package.files;
            self.remove_addons(folder, &game, &kept, finished, keys);
            let mut folders = BTreeSet::new();
            for file in files {
                let parts = file.path.match_indices('/');
                folders.extend(parts.map(|(end, _)| &file.path[..end]));
                let Some(len) = there.files.get(&file.path) else {
                    continue;
                };
                let path = game.join(&file.path);
                // While it was being unpacked nobody else had a reason to touch
                // it, and the last one is only half there.
                if !finished || is_unchanged(&path, *len, file, since) {
                    let _ = clear_readonly(&path);
                    let _ = fs::remove_file(&path);
                }
            }
            // From the inside out. One that still has something in it stays.
            for name in folders.iter().rev() {
                let folder = game.join(name);
                // Not a link somebody put there instead.
                if is_plain_folder(&folder) {
                    let _ = fs::remove_dir(folder);
                }
            }
            if fs::remove_dir(&game).is_err() {
                return false;
            }
        }
        // Each has the list that says what was put in, so they go last.
        self.remove_patches(folder, None);
        for name in [FINISHED].iter().chain(&RELEASE) {
            let _ = fs::remove_file(folder.join(name));
        }
        remove_unnamed(folder);
        fs::remove_dir(folder).is_ok()
    }

    /// The signed list in `folder`: what an installation or a patch was made
    /// from.
    pub(super) fn kept(&self, folder: &Path, keys: &TrustRoot) -> Option<SeasonRelease> {
        let text = |name| String::from_utf8(read_bytes(&folder.join(name))?).ok();
        let [json, minisig, slh_dsa] = RELEASE;
        let signatures = ManifestSignatures {
            minisig: text(minisig)?,
            slh_dsa: text(slh_dsa)?,
        };
        let bytes = read_bytes(&folder.join(json))?;
        SeasonRelease::read_kept(&bytes, &signatures, keys, &self.site.channel).ok()
    }

    /// Where everything of this system is.
    pub(super) fn base(&self) -> &Path {
        &self.base
    }
}

fn changed_at(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).ok()?.modified().ok()
}

/// A timestamp can rule out an untouched file, but only its contents confirm it.
fn is_unchanged(path: &Path, len: u64, listed: &PackageFile, finished: Option<SystemTime>) -> bool {
    if len != listed.unpacked_bytes {
        return false;
    }
    if changed_at(path)
        .zip(finished)
        .is_some_and(|(changed, end)| changed > end)
    {
        return false;
    }
    let Ok(mut file) = open_to_read(path) else {
        return false;
    };
    let found = vault::digest(&mut file, &AtomicBool::new(false), &AtomicU64::new(0));
    found == Ok(Some(listed.content_sha256))
}

/// A new installation that isn't finished: a folder this launcher just made,
/// for files that aren't there yet.
#[derive(Debug)]
pub struct Setup {
    name: String,
    folder: PathBuf,
    game: PathBuf,
    /// The folders that were made in it, by path.
    made: BTreeSet<String>,
    _held: Vec<File>,
}

impl Setup {
    /// Where its files are.
    #[must_use]
    pub fn game(&self) -> &Path {
        &self.game
    }

    /// A new file at `path`, one of the signed list's. The folders on the way
    /// are made too, and have to be new or made by this.
    pub(super) fn create(&mut self, path: &str) -> Result<File, VaultError> {
        for (end, _) in path.match_indices('/') {
            if !self.made.contains(&path[..end]) {
                fs::create_dir(self.game.join(&path[..end]))?;
                self.made.insert(path[..end].to_string());
            }
        }
        let new = vault::options()
            .write(true)
            .create_new(true)
            .open(self.game.join(path))?;
        Ok(new)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ncp_manifest::Sha256Digest;

    use super::*;

    /// A replaced file can keep the size and timestamp of the original.
    #[test]
    fn a_large_file_that_somebody_changed_is_not_the_launchers() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("large.pak");
        let len = 16 * 1024 * 1024 + 1;
        let file = File::create(&path).expect("a new file");
        file.set_len(len).expect("room");
        let listed = PackageFile {
            path: "large.pak".into(),
            content_sha256: Sha256Digest::from_bytes([7; 32]),
            unpacked_bytes: len,
        };
        drop(file);
        let written = changed_at(&path).expect("a time");
        let second = Duration::from_secs(1);
        for (finished, unchanged) in [
            (Some(written + second), false),
            (Some(written), false),
            (Some(written - second), false),
            (None, false),
        ] {
            assert_eq!(is_unchanged(&path, len, &listed, finished), unchanged);
        }
        let later = Some(written + second);
        assert!(!is_unchanged(&path, len - 1, &listed, later));
        // One that isn't large is read, whenever it was written.
        File::create(&path).unwrap().set_len(9).expect("less room");
        let small = PackageFile {
            unpacked_bytes: 9,
            ..listed
        };
        assert!(!is_unchanged(&path, 9, &small, later));
    }
}
