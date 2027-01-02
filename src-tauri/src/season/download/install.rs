//! From a verified download to a game that is played.
//!
//! An installation unpacks the archive into a new folder beside the one that is
//! played, reads every file back, asks once more who the player is and whether
//! this is still the release that is published, and then makes the new folder
//! the one that is played ([`ncp_host::season::site`]). Whatever ends it before
//! that also removes the new folder; the old one was never touched.
//!
//! A repair is the same, from the archive that is already here if it is. It
//! only starts when a file is found to be wrong.
//!
//! A release that has the package of the installed game and a few small files
//! more ([`Way::Patch`]) doesn't need the archive. The installed files of the
//! package are read first. Only if every one is right are the small ones
//! downloaded, and put into that installation in one step
//! ([`ncp_host::season::patch`]). If one is damaged, the player is shown what a
//! repair takes before anything large is downloaded.
//!
//! Playing asks the server first, like everything else: who is let in and what
//! is published decide, not what is on the drive. So a player who lost access,
//! or has an older game, is told so; what is installed stays.
//!
//! The launcher keeps its own note of which installation it has checked. The
//! receipt that lies with the game is only believed when it is in there: a
//! folder from somewhere else has to be read once before it can be played.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ncp_host::season::patch::{self, Patch};
use ncp_host::season::play::{self, NotReady, NotStarted, Renderer};
use ncp_host::season::roster::{self, Migrated};
use ncp_host::season::site::{OpenSite, Proof, Receipt, Setup, Site, SiteError};
use ncp_host::season::unpack::{self, UnpackError};
use ncp_host::vault::{OpenVault, Pending, VaultError};
use ncp_manifest::season::{SeasonFile, Target};
use serde::{Deserialize, Serialize};

use super::super::wire::CHANNEL;
use super::job::{blocking, estimate, End, Paces, Ticket, SPARE};
use super::state::{
    Downloads, Home, Inner, Installed, Place, Published, Room, Sizes, Stage, Way, World,
};
use super::wire::Notice;

/// What a file takes on a drive beyond its length, at most.
const PER_FILE: u64 = 4096;
/// The most names that are passed on to the page.
const MAX_DETAILS: usize = 8;

/// The launcher's own note about the folder and the installations in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chosen {
    schema: u32,
    target: Target,
    folder: String,
    /// The installations that were read and were right. Two for a moment, while
    /// one takes the place of the other.
    proven: Vec<Receipt>,
    /// The one whose package was read and was damaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    broken: Option<Receipt>,
}

impl From<SiteError> for End {
    fn from(error: SiteError) -> Self {
        Notice::from(error).into()
    }
}

impl From<SiteError> for Notice {
    fn from(error: SiteError) -> Self {
        match error {
            SiteError::Taken => Self::FolderTaken,
            SiteError::Unsuitable => Self::FolderUnsuitable,
            SiteError::TooLong => Self::FolderTooLong,
            SiteError::NoPrograms => Self::FolderNoPrograms,
            SiteError::Missing => Self::FolderMissing,
            SiteError::NoAccess => Self::FolderNoAccess,
            SiteError::Disk(VaultError::Full) => Self::NoSpace,
            SiteError::Disk(VaultError::InUse) => Self::FolderInUse,
            SiteError::Disk(VaultError::Linked) => Self::FolderLinked,
            SiteError::Disk(VaultError::Failed) => Self::FolderDisk,
        }
    }
}

impl From<UnpackError> for End {
    fn from(error: UnpackError) -> Self {
        match error {
            UnpackError::Stopped => Self::Stopped,
            UnpackError::Package(_) => Notice::BadPackage.into(),
            UnpackError::NoPrograms => Notice::FolderNoPrograms.into(),
            UnpackError::Disk(error) => SiteError::Disk(error).into(),
        }
    }
}

/// Names for the page, not too many.
fn names(names: impl IntoIterator<Item = PathBuf>) -> Vec<String> {
    names
        .into_iter()
        .take(MAX_DETAILS)
        .map(|path| path.display().to_string())
        .collect()
}

/// `notice` with the names of `paths`, if there are any.
fn about(notice: Notice, paths: Vec<PathBuf>) -> Option<(Notice, Vec<String>)> {
    (!paths.is_empty()).then(|| (notice, names(paths)))
}

fn proof(published: &Published) -> Proof<'_> {
    Proof {
        bytes: &published.bytes,
        signatures: &published.signatures,
    }
}

/// How `release` gets to this PC when the game in `there` is installed, as far as
/// that can be told at a glance. Its files are read before it is relied on. One
/// of them that is missing or has another length is seen here already.
fn way(release: &Published, site: &Site, there: &mut Installed) -> Way {
    if !release.is_base(&there.receipt) {
        return Way::Whole;
    }
    let game = site.game(&there.receipt);
    there.broken |= !looks_whole(release, &game);
    if there.broken {
        return Way::Whole;
    }
    Way::Patch(patch::missing(&game, release.addons()))
}

fn looks_whole(release: &Published, game: &Path) -> bool {
    let package = release.package();
    package.is_some_and(|(_, package, _)| patch::looks_whole(game, package))
}

/// What was found in an installation.
struct Read {
    site: Site,
    /// How many files of its package are missing or not the ones that were
    /// signed.
    wrong: usize,
    /// The same for the ones that come on top.
    missing: Vec<SeasonFile>,
    /// Game PAKs that don't belong there.
    extra: Vec<PathBuf>,
}

fn lock<T>(work: &Mutex<T>) -> MutexGuard<'_, T> {
    work.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is being made in a site and isn't played yet.
enum Made {
    /// A new installation.
    Whole(Setup),
    /// Files for the one that is there.
    Patch(Patch),
}

/// A site that is held for work, with what is being made in it. However the
/// work ends, what is not the installation that is played goes away with this.
pub(super) struct Work<W: World> {
    downloads: Arc<Downloads<W>>,
    open: OpenSite,
    made: Option<Made>,
    /// Where files are now that were in the way of a patch.
    moved: Vec<PathBuf>,
}

impl<W: World> Work<W> {
    pub(super) fn site(&self) -> &Site {
        self.open.site()
    }

    /// Comes back with the folders that have something of the player's own in
    /// them.
    fn sweep(&mut self) -> Vec<PathBuf> {
        // It holds its folder open.
        self.made = None;
        let env = &self.downloads.season.env;
        let keys = self.downloads.rules.keys.as_ref();
        keys.map_or_else(Vec::new, |keys| {
            self.moved
                .extend(self.open.settle(keys, |game| env.is_running(game)));
            self.open.sweep(keys, |game| env.is_running(game))
        })
    }
}

impl<W: World> Drop for Work<W> {
    fn drop(&mut self) {
        if self.made.is_some() {
            self.sweep();
        }
    }
}

impl<W: World> Downloads<W> {
    // ---- What is there ------------------------------------------------------

    fn target(&self) -> Result<Target, End> {
        self.rules.target.ok_or_else(|| Notice::Unsupported.into())
    }

    fn at(&self) -> Result<&Place, End> {
        self.place.as_ref().ok_or_else(|| Notice::Disk.into())
    }

    /// Where the game keeps its settings, for the number the release has.
    pub(super) fn profile(&self, version: u32) -> Result<PathBuf, End> {
        let profiles = self.at()?.profiles.as_ref().ok_or(Notice::Profile)?;
        Ok(profiles.join(version.to_string()))
    }

    /// The note, if there is one for this system. One that can't be read is
    /// none: the player picks the folder again, and what is in it is checked.
    fn chosen(&self) -> Option<Chosen> {
        let bytes = fs::read(&self.place.as_ref()?.chosen).ok()?;
        serde_json::from_slice::<Chosen>(&bytes)
            .ok()
            .filter(|chosen| chosen.schema == 1 && Some(chosen.target) == self.rules.target)
    }

    /// Where the game is or goes, and whether it can.
    pub(super) fn site(&self) -> Result<(Site, Result<(), SiteError>), SiteError> {
        let (place, target) = self
            .place
            .as_ref()
            .zip(self.rules.target)
            .ok_or(SiteError::Unsuitable)?;
        if let Some(chosen) = self.chosen() {
            let site = Site::at(Path::new(&chosen.folder), target, CHANNEL);
            let fine = site.recheck(&place.keep_out);
            return Ok((site, fine));
        }
        let (base, name) = place.usual.as_ref().ok_or(SiteError::Unsuitable)?;
        Site::usual(base, name, target, CHANNEL, &place.keep_out).map(|site| (site, Ok(())))
    }

    /// Everything about the place of the game that can be seen without asking
    /// anybody or changing anything, and what `release` still has to download
    /// for it. `true`: nothing.
    pub(super) fn survey(&self, release: Option<&Published>) -> (Home, Sizes, bool) {
        let count = |way: &Way| match (release, self.place.as_ref()) {
            (Some(release), Some(place)) => estimate(&place.vault, &release.objects(way)),
            _ => (Sizes::default(), true),
        };
        let (site, fine) = match self.site() {
            Ok(found) => found,
            Err(error) => {
                let home = Home {
                    notice: self.rules.target.map(|_| error.into()),
                    archive: self.lacks_archive(release),
                    ..Home::default()
                };
                let (sizes, present) = count(&home.way);
                return (home, sizes, present);
            }
        };
        let (proven, broken) = self
            .chosen()
            .map_or_else(Default::default, |chosen| (chosen.proven, chosen.broken));
        let mut installed = site.look().map(|receipt| Installed {
            proven: proven.contains(&receipt),
            broken: broken.as_ref() == Some(&receipt),
            receipt,
        });
        let game = release.and_then(Published::installed);
        let fine = fine.and_then(|()| game.map_or(Ok(()), |game| site.fits(game)));
        let done = match (release, &installed) {
            (Some(release), Some(there)) => !there.broken && release.is(&there.receipt),
            _ => false,
        };
        let way = match (release, &mut installed) {
            (Some(release), Some(there)) if !done => way(release, &site, there),
            _ => Way::Whole,
        };
        let (sizes, present) = count(&way);
        let archive = !done && way == Way::Whole && self.lacks_archive(release);
        let home = Home {
            folder: Some(site.root().display().to_string()),
            notice: fine.err().map(Notice::from),
            room: if game.is_some() && !done {
                let missing = (!present).then_some(sizes.need - sizes.have);
                self.room(release, &way, missing)
            } else {
                Room::default()
            },
            installed,
            way,
            archive,
        };
        (home, sizes, present)
    }

    /// Whether the archive of `release` isn't on this PC, as far as its length
    /// tells.
    fn lacks_archive(&self, release: Option<&Published>) -> bool {
        let package = release.and_then(Published::package);
        let (Some((_, package, _)), Some(place)) = (package, self.place.as_ref()) else {
            return false;
        };
        !place.vault.has(&package.sha256, package.size_bytes)
    }

    /// The room for what is `missing` of `release` on its `way`, and for
    /// installing it if it can be. The game that is installed stays until the new
    /// one is, so it frees nothing. Room that can't be told is not missing: the
    /// drive says so itself when it is full.
    pub(super) fn room(
        &self,
        release: Option<&Published>,
        way: &Way,
        missing: Option<u64>,
    ) -> Room {
        let Some(place) = self.place.as_ref() else {
            return Room::default();
        };
        let env = &self.season.env;
        let downloads = place.vault.root();
        let download = missing.map_or(0, |missing| missing + SPARE);
        let short =
            |needed: u64, free: Option<u64>| free.map_or(0, |free| needed.saturating_sub(free));
        let there = if download > 0 {
            short(download, env.free_space(downloads))
        } else {
            0
        };
        let game = release.and_then(Published::installed);
        let (Some(game), Ok((site, _))) = (game, self.site()) else {
            return Room {
                elsewhere: download,
                short: there,
                ..Room::default()
            };
        };
        let (bytes, files) = match way {
            Way::Whole => (game.unpacked_size_bytes, game.files.len()),
            Way::Patch(files) => (files.iter().map(|file| file.size_bytes).sum(), files.len()),
        };
        let install = bytes + files as u64 * PER_FILE + SPARE;
        // Not knowing counts as one drive, which needs more.
        let apart = matches!(
            (env.drive(downloads), env.drive(site.folder())),
            (Some(one), Some(other)) if one != other
        );
        let needed = install + if apart { 0 } else { download };
        let free = env.free_space(site.folder());
        Room {
            needed,
            free,
            elsewhere: if apart { download } else { 0 },
            short: short(needed, free).max(there),
        }
    }

    pub(super) async fn look(self: &Arc<Self>, ticket: &Ticket) -> Result<(), End> {
        let this = self.clone();
        let (home, ..) = blocking(move || this.survey(None)).await?;
        self.step(ticket, |inner| {
            inner.home = home;
            inner.looked = true;
        })
    }

    // ---- The folder ---------------------------------------------------------

    /// Write the note and change the state with it.
    async fn remember(
        &self,
        ticket: &Ticket,
        site: &Site,
        (proven, broken): (Vec<Receipt>, Option<Receipt>),
        change: impl Fn(&mut Inner),
    ) -> Result<(), End> {
        let path = self.at()?.chosen.clone();
        let chosen = Chosen {
            schema: 1,
            target: site.target(),
            folder: site.folder().display().to_string(),
            proven,
            broken,
        };
        let pending = blocking(move || {
            let bytes = serde_json::to_vec(&chosen).map_err(|_| Notice::Record)?;
            let folder = path.parent().ok_or(Notice::Record)?;
            fs::create_dir_all(folder).map_err(|_| Notice::Record)?;
            Pending::write(&path, &bytes).map_err(|_| Notice::Record)
        })
        .await??;
        self.commit(ticket, pending, change)
            .await
            .map_err(|end| match end {
                End::Failed(_) => Notice::Record.into(),
                end => end,
            })
    }

    /// Ask the player for a folder and see whether the game can go there. The
    /// system's own picker is the only way a path gets in here.
    pub(super) async fn choose(self: &Arc<Self>, ticket: &Ticket) -> Result<(), End> {
        let this = self.clone();
        let start = blocking(move || {
            let (site, _) = this.site().ok()?;
            let there = site.folder().ancestors().find(|folder| folder.is_dir());
            there.map(Path::to_path_buf)
        })
        .await?;
        let picked = self.season.env.pick_folder(start);
        let Some(picked) = self.or_stop(ticket, picked).await? else {
            return self.step(ticket, |inner| inner.enter(inner.settled()));
        };
        let (target, this) = (self.target()?, self.clone());
        let (site, before) = blocking(move || {
            let place = this.at()?;
            let site = Site::choose(&picked, target, CHANNEL, &place.keep_out)?;
            // What was checked in another folder says nothing about this one.
            let same = Path::new(site.folder());
            let before = this
                .chosen()
                .filter(|chosen| Path::new(&chosen.folder) == same);
            Ok::<_, End>((site, before))
        })
        .await??;
        let known = before.map_or_else(Default::default, |chosen| (chosen.proven, chosen.broken));
        self.remember(ticket, &site, known, |_| {}).await?;

        let release = self.step(ticket, |inner| inner.release.clone())?;
        let this = self.clone();
        let (home, sizes, _) = blocking(move || this.survey(release.as_deref())).await?;
        self.step(ticket, |inner| {
            inner.home = home;
            inner.sizes = sizes;
            inner.enter(inner.settled());
        })
    }

    /// Hold the site for work, finish what earlier work had decided, and remove
    /// what it left behind.
    pub(super) fn take_site(self: &Arc<Self>) -> Result<Work<W>, End> {
        let (site, fine) = self.site()?;
        fine?;
        let mut work = Work {
            downloads: self.clone(),
            open: site.open()?,
            made: None,
            moved: Vec::new(),
        };
        work.sweep();
        Ok(work)
    }

    /// See that the game can go where it should, before anything is downloaded.
    pub(super) async fn try_site(self: &Arc<Self>, ticket: &Ticket) -> Result<(), End> {
        let this = self.clone();
        let published = self.step(ticket, |inner| inner.release.clone())?;
        blocking(move || {
            let work = this.take_site()?;
            if let Some(game) = published.as_deref().and_then(Published::installed) {
                work.open.site().fits(game)?;
            }
            Ok(())
        })
        .await?
    }

    // ---- Installing ---------------------------------------------------------

    /// Install what [`Self::finish`] just said is verified.
    pub(super) async fn install(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        vault: &Arc<OpenVault>,
        published: &Arc<Published>,
    ) -> Result<(), End> {
        let work = self.unpack(ticket, vault, published).await?;
        let work = self.prove(ticket, work, published).await?;
        let work = Arc::new(Mutex::new(work));
        let done = self.activate(ticket, paces, vault, &work, published).await;
        // Whatever is left to clean up takes a while.
        blocking(move || drop(work)).await?;
        done
    }

    /// One piece of `bytes` more: whether to go on.
    fn tick(&self, stop: &AtomicBool, done: &AtomicU64, bytes: u64) -> Result<(), UnpackError> {
        if stop.load(Ordering::Relaxed) {
            return Err(UnpackError::Stopped);
        }
        self.season.env.unpacking(bytes)?;
        done.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }

    fn enter_work(&self, ticket: &Ticket, stage: Stage, bytes: u64) -> Result<(), End> {
        self.step(ticket, |inner| {
            inner.enter(stage);
            (inner.sizes.checked, inner.sizes.check) = (0, bytes);
        })
    }

    /// Write the files of the archive into a new folder, and what comes on top.
    async fn unpack(
        self: &Arc<Self>,
        ticket: &Ticket,
        vault: &Arc<OpenVault>,
        published: &Arc<Published>,
    ) -> Result<Work<W>, End> {
        let (_, package, _) = published.package().ok_or(Notice::NoTarget)?;
        let (digest, size) = (package.sha256, package.size_bytes);
        let total = published
            .installed()
            .map_or(0, |game| game.unpacked_size_bytes);
        self.enter_work(ticket, Stage::Unpacking, total)?;
        let (this, vault, published) = (self.clone(), vault.clone(), published.clone());
        self.hash(ticket, 0, move |stop, done| {
            let (target, package, _) = published.package().ok_or(Notice::NoTarget)?;
            // Its digest was just seen to be right. Every file in it is
            // compared with the signed list on its own all the same.
            let archive = vault.object(&digest, size)?.ok_or(Notice::Disk)?;
            let mut work = this.take_site()?;
            // Counted again: the sweep made room, the download took some.
            let short = this.room(Some(&published), &Way::Whole, None).short;
            if short > 0 {
                return Err(End::no_space(short));
            }
            let begun = work.open.begin(proof(&published));
            if begun.is_err() {
                work.sweep();
            }
            let Made::Whole(setup) = work.made.insert(Made::Whole(begun?)) else {
                return Err(Notice::FolderDisk.into());
            };
            let mut tick = |bytes| this.tick(stop, done, bytes);
            unpack::unpack(archive, target, package, setup, &mut tick)?;
            for file in published.addons() {
                let from = vault.object(&file.sha256, file.size_bytes)?;
                let from = from.ok_or(Notice::Disk)?;
                unpack::add(from, target, file, setup, &mut tick)?;
            }
            Ok(work)
        })
        .await?
    }

    /// Read every file back from the drive.
    async fn prove(
        self: &Arc<Self>,
        ticket: &Ticket,
        work: Work<W>,
        published: &Arc<Published>,
    ) -> Result<Work<W>, End> {
        let total = published
            .installed()
            .map_or(0, |game| game.unpacked_size_bytes);
        self.enter_work(ticket, Stage::Proving, total)?;
        let (this, published) = (self.clone(), published.clone());
        self.hash(ticket, 0, move |stop, done| {
            let (target, ..) = published.package().ok_or(Notice::NoTarget)?;
            let listed = published.installed().ok_or(Notice::NoTarget)?;
            let Some(Made::Whole(setup)) = &work.made else {
                return Err(Notice::FolderDisk.into());
            };
            let found = unpack::examine(setup.game(), target, listed, &mut |bytes| {
                this.tick(stop, done, bytes)
            })?;
            // A minute ago every byte was right, and nothing else was there.
            if found.wrong + found.extra > 0 {
                return Err(Notice::FolderDisk.into());
            }
            Ok(work)
        })
        .await?
    }

    /// Make what was made the game that is played.
    async fn activate(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        vault: &Arc<OpenVault>,
        work: &Arc<Mutex<Work<W>>>,
        published: &Arc<Published>,
    ) -> Result<(), End> {
        self.enter_work(ticket, Stage::Activating, 0)?;
        let previous = self.step(ticket, |inner| {
            inner
                .home
                .installed
                .as_ref()
                .map(|there| there.receipt.clone())
        })?;
        let latest = self.refresh(ticket, paces).await?;
        if latest.published.release.sha256 != published.release.sha256 {
            return self.show(ticket, latest, Some(Notice::Changed));
        }
        let (this, proof, mine) = (self.clone(), published.clone(), work.clone());
        let (site, before, receipt, pending, proven) = blocking(move || {
            let work = lock(&mine);
            let (_, package, _) = proof.package().ok_or(Notice::NoTarget)?;
            let site = work.open.site().clone();
            let before = site.look();
            // A receipt that disappeared or changed during staging cannot
            // authorize retiring the game that was there at the start.
            if before != previous {
                return Err(Notice::FolderDisk.into());
            }
            let (receipt, pending) = match (&work.made, &before) {
                (Some(Made::Whole(setup)), _) => {
                    work.open.finish(setup, &proof.release, package)?
                }
                (Some(Made::Patch(patch)), Some(before)) => {
                    this.can_patch(&work.open, &proof, before)?;
                    let open = &work.open;
                    open.finish_patch(patch, before, &proof.release, package)?
                }
                _ => return Err(Notice::FolderDisk.into()),
            };
            // The one before counts until the very end, if it did.
            let (mut proven, broken) = this
                .chosen()
                .map_or_else(Default::default, |chosen| (chosen.proven, chosen.broken));
            proven.retain(|known| Some(known) == before.as_ref());
            proven.push(receipt.clone());
            // A new folder may have the number of one that was damaged once.
            let broken = broken.filter(|known| *known != receipt);
            Ok::<_, End>((site, before, receipt, pending, (proven, broken)))
        })
        .await??;
        self.remember(ticket, &site, proven, |_| {}).await?;
        let done = |inner: &mut Inner| {
            inner.home = Home {
                folder: Some(site.root().display().to_string()),
                installed: Some(Installed {
                    receipt: receipt.clone(),
                    proven: true,
                    broken: false,
                }),
                ..Home::default()
            };
            (inner.sizes.checked, inner.sizes.check) = (0, 0);
            inner.notice = None;
            inner.details.clear();
            inner.enter(Stage::Cleaning);
        };
        // From here on the new one is played, whatever happens.
        self.commit(ticket, pending, done)
            .await
            .map_err(|end| match end {
                End::Failed(_) => Notice::FolderDisk.into(),
                end => end,
            })?;

        let (vault, work, published) = (vault.clone(), work.clone(), published.clone());
        let this = self.clone();
        let told = blocking(move || {
            let mut work = lock(&work);
            // Also puts the files of a patch into their places.
            let left = work.sweep();
            let game = site.game(&receipt);
            if !patch::missing(&game, published.addons()).is_empty() {
                // Play goes on with it, and so does a repair.
                return vec![(Notice::FolderDisk, Vec::new())];
            }
            // Never seed a profile until activation has succeeded. A running
            // game may be saving settings, so defer that case to Play.
            let version = published.package().map(|(_, _, version)| version);
            let profile = version.and_then(|version| this.profile(version).ok());
            let profile = profile.filter(|_| !this.season.env.is_running(&site.root()));
            let unfit = profile.and_then(|profile| {
                this.import_settings(&profile);
                this.migrate(&published, &profile)
            });
            // What the old one came from can't be used for anything any more:
            // only what is published is installed or repaired.
            if let Some(before) = before {
                let now = published.objects(&Way::Whole);
                let patched = before.patch.iter().flat_map(|patch| &patch.files);
                for old in patched
                    .map(|file| file.sha256)
                    .chain([before.archive_sha256])
                {
                    if now.iter().all(|(digest, _)| *digest != old) {
                        let _ = vault.forget(&old);
                    }
                }
            }
            let moved = std::mem::take(&mut work.moved);
            let told = [
                about(Notice::SetAside, moved),
                about(Notice::Leftover, left),
                unfit,
            ];
            told.into_iter().flatten().collect()
        })
        .await?;
        self.step(ticket, |inner| {
            inner.tell(told.clone());
            inner.enter(Stage::Installed);
        })
    }

    // ---- A few small files ---------------------------------------------------

    /// Do what the patch in `published` asks for in the player's settings. Comes
    /// back with what to say if that didn't work. It is tried again before every
    /// start, and the game is fine without it.
    fn migrate(&self, published: &Published, profile: &Path) -> Option<(Notice, Vec<String>)> {
        let patch = published.release.patch()?;
        match roster::migrate(patch.profile_migration, profile) {
            Ok(Migrated::Later) => Some((Notice::RosterLater, Vec::new())),
            Ok(_) => None,
            Err(_) => {
                let file = profile.join("Saved").join("Config").join("Mod.ini");
                about(Notice::Roster, vec![file])
            }
        }
    }

    /// Whether files can be put into the installation in `receipt` now.
    fn can_patch(
        &self,
        open: &OpenSite,
        published: &Published,
        receipt: &Receipt,
    ) -> Result<(), End> {
        if self.season.env.is_running(&open.site().root()) {
            return Err(Notice::CloseToUpdate.into());
        }
        let found = open.in_the_way(receipt, published.addons())?;
        if !found.is_empty() {
            return Err(End::about(Notice::InTheWay, names(found)));
        }
        Ok(())
    }

    /// Read the installation in `receipt` and compare it with the signed list.
    /// Nothing is asked for or changed. `patching`: it is about to be changed.
    async fn read_installed(
        self: &Arc<Self>,
        ticket: &Ticket,
        published: &Arc<Published>,
        receipt: &Receipt,
        patching: bool,
    ) -> Result<Read, End> {
        let total = published
            .package()
            .map_or(0, |(_, package, _)| package.unpacked_size_bytes);
        self.enter_work(ticket, Stage::Examining, total)?;
        let (this, published, receipt) = (self.clone(), published.clone(), receipt.clone());
        self.hash(ticket, 0, move |stop, done| {
            let (target, package, profile) = published.package().ok_or(Notice::NoTarget)?;
            let work = this.take_site()?;
            let site = work.open.site().clone();
            if site.look().as_ref() != Some(&receipt) {
                return Err(Notice::Gone.into());
            }
            if patching {
                this.can_patch(&work.open, &published, &receipt)?;
            }
            let game = site.game(&receipt);
            let examined = unpack::examine(&game, target, package, &mut |bytes| {
                this.tick(stop, done, bytes)
            })?;
            let missing = patch::missing(&game, published.addons());
            // These stop the game from being started, so say where they are.
            // One that can't be looked for is found then.
            let profile = this.profile(profile)?;
            let listed = published.installed().ok_or(Notice::NoTarget)?;
            let extra = play::extra_paks(&game, listed, &profile).unwrap_or_default();
            Ok::<_, End>(Read {
                site,
                wrong: examined.wrong,
                missing,
                extra,
            })
        })
        .await?
    }

    /// Make the installation in `receipt`, which has the package of `published`,
    /// that release. Its files are read first, before anything is asked for.
    pub(super) async fn patch(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        published: &Arc<Published>,
        receipt: &Receipt,
    ) -> Result<(), End> {
        let read = self
            .read_installed(ticket, published, receipt, true)
            .await?;
        if read.wrong > 0 {
            return self
                .repair_package(ticket, paces, published, receipt, &read.site)
                .await;
        }
        self.add(ticket, paces, published, receipt, read.missing)
            .await
    }

    /// Download what is `missing` in the installation in `receipt`, whose
    /// package is all right, and put it there.
    async fn add(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        published: &Arc<Published>,
        receipt: &Receipt,
        missing: Vec<SeasonFile>,
    ) -> Result<(), End> {
        let way = Way::Patch(missing);
        let vault = self.open_vault().await?;
        if !self
            .bring_patch(ticket, paces, &vault, published, (&way, receipt))
            .await?
        {
            return Ok(());
        }
        self.enter_work(ticket, Stage::Activating, 0)?;
        let (this, from, new) = (self.clone(), vault.clone(), published.clone());
        let receipt = receipt.clone();
        let work = self
            .hash(ticket, 0, move |_, _| {
                let mut work = this.take_site()?;
                let site = work.open.site().clone();
                if site.look().as_ref() != Some(&receipt) {
                    return Err(Notice::Gone.into());
                }
                this.can_patch(&work.open, &new, &receipt)?;
                let missing = patch::missing(&site.game(&receipt), new.addons());
                let way = Way::Patch(missing.clone());
                let short = this.room(Some(&new), &way, None).short;
                if short > 0 {
                    return Err(End::no_space(short));
                }
                let begun = work.open.begin_patch(&receipt, proof(&new));
                if begun.is_err() {
                    work.sweep();
                }
                let patch = begun?;
                let staged = missing.iter().try_for_each(|file| {
                    let object = from.object(&file.sha256, file.size_bytes)?;
                    Ok::<_, End>(patch.add(file, object.ok_or(Notice::Disk)?)?)
                });
                work.made = Some(Made::Patch(patch));
                staged.map(|()| work)
            })
            .await??;
        let work = Arc::new(Mutex::new(work));
        let done = self.activate(ticket, paces, &vault, &work, published).await;
        blocking(move || drop(work)).await?;
        done
    }

    /// Files of the package of the installation in `receipt` are damaged. With
    /// its archive here it is installed again, otherwise the player decides.
    async fn repair_package(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        published: &Arc<Published>,
        receipt: &Receipt,
        site: &Site,
    ) -> Result<(), End> {
        self.remember(ticket, site, (Vec::new(), Some(receipt.clone())), |inner| {
            if let Some(there) = &mut inner.home.installed {
                (there.proven, there.broken) = (false, true);
            }
        })
        .await?;
        let vault = self.at()?.vault.clone();
        let objects = published.objects(&Way::Whole);
        let (_, package, _) = published.package().ok_or(Notice::NoTarget)?;
        let (digest, size) = (package.sha256, package.size_bytes);
        let (here, (sizes, _)) =
            blocking(move || (vault.has(&digest, size), estimate(&vault, &objects))).await?;
        if here {
            let told = sizes.left();
            return self
                .build_whole(ticket, paces, published, sizes, told)
                .await;
        }
        self.ask_for_archive(ticket, published).await
    }

    /// The same once the player has seen what it takes. The files may be right
    /// again by now, or something only kept them from being read then. Looking
    /// takes a minute, and the archive hours.
    pub(super) async fn mend(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        published: &Arc<Published>,
        receipt: &Receipt,
        (sizes, told): (Sizes, u64),
    ) -> Result<(), End> {
        let (this, release, there) = (self.clone(), published.clone(), receipt.clone());
        let whole = blocking(move || {
            let (site, _) = this.site()?;
            Ok::<_, End>(looks_whole(&release, &site.game(&there)))
        })
        .await??;
        if whole {
            let read = self
                .read_installed(ticket, published, receipt, false)
                .await?;
            if read.wrong == 0 {
                return self
                    .add(ticket, paces, published, receipt, read.missing)
                    .await;
            }
        }
        self.build_whole(ticket, paces, published, sizes, told)
            .await
    }

    /// Show what has to be downloaded now that it is more than the page said, and
    /// leave it to the player.
    pub(super) async fn ask_for_archive(
        self: &Arc<Self>,
        ticket: &Ticket,
        published: &Arc<Published>,
    ) -> Result<(), End> {
        let (this, release) = (self.clone(), published.clone());
        let (home, sizes, _) = blocking(move || this.survey(Some(&release))).await?;
        if let Some(notice) = home.notice {
            return Err(notice.into());
        }
        self.step(ticket, |inner| {
            inner.notice = Some(home.why_more(&inner.home));
            inner.home = home;
            inner.sizes = sizes;
            // What was verified for a patch isn't enough any more.
            inner.verified = None;
            inner.enter(inner.settled());
        })
    }

    /// What came of work on the installation in `receipt`. Where it failed because
    /// that one isn't there any more, the page says so, with what a new one takes.
    pub(super) async fn or_gone(
        self: &Arc<Self>,
        ticket: &Ticket,
        published: &Arc<Published>,
        receipt: &Receipt,
        done: Result<(), End>,
    ) -> Result<(), End> {
        if !matches!(done, Err(End::Failed(_))) {
            return done;
        }
        let this = self.clone();
        let there = blocking(move || {
            let (site, fine) = this.site().ok()?;
            fine.ok().map(|()| site.look())
        })
        .await?;
        if there.is_some_and(|there| there.as_ref() != Some(receipt)) {
            return self.ask_for_archive(ticket, published).await;
        }
        done
    }

    // ---- With an installation ----------------------------------------------

    /// Ask again who the player is and what is published, and go on if that is
    /// what is installed. Otherwise the page is told, and there is nothing to
    /// go on with.
    async fn ask_about_installed(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
    ) -> Result<Option<(super::job::Found, Installed)>, End> {
        let found = self.refresh(ticket, paces).await?;
        let notice = match &found.home.installed {
            None => Notice::Gone,
            Some(there) if there.broken => Notice::BaseDamaged,
            Some(there) if !found.published.is(&there.receipt) => Notice::Outdated,
            Some(there) => {
                let there = there.clone();
                return Ok(Some((found, there)));
            }
        };
        self.show(ticket, found, Some(notice))?;
        Ok(None)
    }

    /// The same for what needs an installation this launcher has checked, and on
    /// to `stage` with it.
    pub(super) async fn ask_for_checked(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        stage: Stage,
    ) -> Result<Option<(Arc<Published>, Receipt)>, End> {
        let Some((found, there)) = self.ask_about_installed(ticket, paces).await? else {
            return Ok(None);
        };
        if !there.proven {
            self.show(ticket, found, Some(Notice::Unproven))?;
            return Ok(None);
        }
        self.step(ticket, |inner| {
            inner.sizes = found.sizes;
            inner.learn(&found);
            inner.enter(stage);
        })?;
        Ok(Some((found.published, there.receipt)))
    }

    pub(super) async fn repair(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
    ) -> Result<(), End> {
        let Some((found, there)) = self.ask_about_installed(ticket, paces).await? else {
            return Ok(());
        };
        let (published, receipt) = (&found.published, &there.receipt);
        self.step(ticket, |inner| {
            inner.sizes = found.sizes;
            inner.learn(&found);
        })?;
        let read = self
            .read_installed(ticket, published, receipt, false)
            .await?;
        let Read { site, extra, .. } = &read;
        if read.wrong > 0 && published.release.patch().is_some() {
            return self
                .repair_package(ticket, paces, published, receipt, site)
                .await;
        }
        let right = read.wrong == 0 && read.missing.is_empty();
        let proven = if right {
            vec![receipt.clone()]
        } else {
            Vec::new()
        };
        self.remember(ticket, site, (proven, None), |inner| {
            if let Some(there) = &mut inner.home.installed {
                there.proven = right;
            }
            if right {
                (inner.sizes.checked, inner.sizes.check) = (0, 0);
                inner.notice = Some(if extra.is_empty() {
                    Notice::Intact
                } else {
                    Notice::ExtraPaks
                });
                inner.details = names(extra.clone());
                inner.enter(inner.settled());
            }
        })
        .await?;
        if right {
            return Ok(());
        }
        if read.wrong == 0 {
            return self
                .add(ticket, paces, published, receipt, read.missing)
                .await;
        }
        self.build_whole(ticket, paces, published, found.sizes, u64::MAX)
            .await
    }

    fn import_settings(&self, profile: &Path) {
        if let Some(saved) = self.season.env.classic_saved() {
            play::import_settings(&saved, profile);
        }
    }

    pub(super) async fn play(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        renderer: Renderer,
    ) -> Result<(), End> {
        let found = self
            .ask_for_checked(ticket, paces, Stage::Launching)
            .await?;
        let Some((published, receipt)) = found else {
            return Ok(());
        };
        let this = self.clone();
        let ready = blocking(move || {
            let (target, _, profile) = published.package().ok_or(Notice::NoTarget)?;
            let listed = published.installed().ok_or(Notice::NoTarget)?;
            // Held until the game runs, so that nobody removes it meanwhile.
            let work = this.take_site()?;
            let site = work.open.site();
            if site.look().as_ref() != Some(&receipt) {
                return Err(Notice::Gone.into());
            }
            let game = site.game(&receipt);
            // Not the one before either: both would write the same settings.
            if this.season.env.is_running(&site.root()) {
                return Err(Notice::Running.into());
            }
            let profile = this.profile(profile)?;
            // Covers older installations and new profile versions that
            // reuse the installed archive. Seed before creating a default INI.
            this.import_settings(&profile);
            let plan = play::prepare(&game, listed, target, renderer, &profile);
            // Every time: the settings may have been replaced since.
            let unfit = match &plan {
                Ok(_) => this.migrate(&published, &profile),
                Err(_) => None,
            };
            Ok::<_, End>((work, plan, unfit))
        })
        .await??;
        let (mut work, plan, unfit) = ready;
        let moved = about(Notice::SetAside, std::mem::take(&mut work.moved));
        let plan = match plan {
            Ok(plan) => plan,
            Err(NotReady::Damaged) => {
                // Avoid resurrecting a damaged game's Play button on Check or
                // restart. Keep the site locked until the local proof is gone.
                let known = (Vec::new(), None);
                self.remember(ticket, work.open.site(), known, |inner| {
                    if let Some(there) = &mut inner.home.installed {
                        there.proven = false;
                    }
                })
                .await?;
                return Err(Notice::Damaged.into());
            }
            Err(NotReady::Extra(paths)) => return Err(End::about(Notice::ExtraPaks, names(paths))),
            Err(NotReady::Profile) => return Err(Notice::Profile.into()),
        };
        let (this, own) = (self.clone(), ticket.clone());
        let started = blocking(move || {
            // The last moment to change one's mind, or to be signed out. The
            // name is the one of whoever pressed Play, or none.
            let name = this.player_name(&own)?;
            let started = this.season.env.start_game(&plan, name.as_ref());
            drop(work);
            Ok::<_, End>(started)
        })
        .await??;
        let started = started.map_err(|why| match why {
            NotStarted::Forbidden => Notice::GameForbidden.into(),
            NotStarted::Libraries(names) => End::about(Notice::Libraries, names),
            NotStarted::Ended => Notice::GameEnded.into(),
            NotStarted::Failed => Notice::GameFailed.into(),
        })?;
        let vulkan = started.no_vulkan.then(|| (Notice::NoVulkan, Vec::new()));
        self.step(ticket, |inner| {
            inner.tell([vulkan, moved, unfit].into_iter().flatten());
            inner.enter(inner.settled());
        })
    }
}
