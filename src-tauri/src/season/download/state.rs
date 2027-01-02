//! What the downloads know, what the player may ask for, and what the page is
//! told, with everything outside behind [`World`].
//!
//! A job belongs to one number of its own and to one verified session. Every
//! step asks whether both still hold before it changes anything
//! ([`Downloads::step`]), and every wait ends when they stop holding
//! ([`Downloads::stopped`]). A new job first waits for the old one to put its
//! file down. So signing out, running out of time, switching accounts or
//! pressing a button ends the work within a moment, and nothing that arrives
//! late counts.
//!
//! Locks are taken in one order: this state first, the sign-in's second.

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ncp_host::season::play::{NotStarted, Plan, PlayerName, Renderer, Started};
use ncp_host::season::site::{Overlay, Receipt};
use ncp_host::season::unpack::UnpackError;
use ncp_host::vault::{Partial, Vault, VaultError};
use ncp_manifest::season::{SeasonFile, SeasonPackage, SeasonRelease, Target};
use ncp_manifest::{ManifestSignatures, Sha256Digest, TrustRoot};
use ncp_net::{RangedHead, RangedLost};
use semver::Version;
use serde::Serialize;
use tauri::async_runtime::Mutex as AsyncMutex;
use tokio::sync::watch;

use super::super::flow::{Env, Season, Session};
use super::super::wire::Reply;
use super::job::{End, Failure, Found, Job, Paces, Ticket};
use super::settings::{self, Import, ImportView};
use super::wire::{Ask, Link, Notice};

/// How often the page hears about progress.
pub(super) const PROGRESS: Duration = Duration::from_millis(250);
/// The speed shown is that of the last few seconds.
const SPEED_WINDOW: Duration = Duration::from_secs(5);

/// The world outside the downloads, on top of the sign-in's.
pub(super) trait World: Env {
    type Body: Body;
    /// Ask ut4stats. Never follows a redirect.
    fn ask(&self, ask: Ask<'_>) -> impl Future<Output = Reply> + Send;
    /// Ask the storage for the object behind `link`, from byte `from` on.
    fn open(
        &self,
        link: &Link,
        from: u64,
    ) -> impl Future<Output = Result<(RangedHead, Self::Body), RangedLost>> + Send;
    /// Bytes free on the drive of `folder`, if that can be told.
    fn free_space(&self, folder: &Path) -> Option<u64>;
    /// The same for two folders on one drive, and only then.
    fn drive(&self, folder: &Path) -> Option<u64>;
    /// Add a piece to a download. Here so that a test can fill the drive.
    fn append(&self, partial: &mut Partial, bytes: &[u8]) -> Result<(), VaultError> {
        partial.append(bytes)
    }
    /// Called with every piece that is about to be unpacked or was read back.
    /// Here for the same reason.
    fn unpacking(&self, _bytes: u64) -> Result<(), UnpackError> {
        Ok(())
    }
    /// Let the player pick a folder, starting at `start`. `None`: they didn't.
    fn pick_folder(&self, start: Option<PathBuf>) -> impl Future<Output = Option<PathBuf>> + Send;
    /// The active classic UT4 Saved folder, including redirected Documents.
    fn classic_saved(&self) -> Option<PathBuf>;
    /// Whether the game runs from the folder `game`.
    fn is_running(&self, game: &Path) -> bool;
    /// Whether classic UT4 runs, from wherever.
    fn classic_is_running(&self) -> bool;
    /// Start the game and suggest `name` to it. May take a few seconds.
    fn start_game(&self, plan: &Plan, name: Option<&PlayerName>) -> Result<Started, NotStarted>;
    /// Tell the page to ask for the view again.
    fn progressed(&self);
}

/// The body of a storage answer ([`ncp_net::RangedBody`]).
pub(super) trait Body: Send + 'static {
    fn next(
        &mut self,
        buffer: &mut Vec<u8>,
    ) -> impl Future<Output = Result<bool, RangedLost>> + Send;
}

/// Where things are kept.
#[derive(Debug, Clone)]
pub(super) struct Place {
    pub vault: Vault,
    /// The newest release ever accepted. Outside the download folder: a player
    /// who deletes that to make room must not lose the replay protection.
    pub record: PathBuf,
    /// The folder the player chose for the game, and which installation there
    /// this launcher has checked.
    pub chosen: PathBuf,
    /// What the player chose the game to draw with.
    pub prefs: PathBuf,
    /// Where the game goes otherwise: a folder that is there, and one in it.
    pub usual: Option<(PathBuf, String)>,
    /// Below this the game keeps its settings, by profile version.
    pub profiles: Option<PathBuf>,
    /// Folders the game can't be installed in, or around.
    pub keep_out: Vec<PathBuf>,
}

/// What the downloads are checked against.
pub(super) struct Rules {
    /// `None` in a build without the season's keys.
    pub keys: Option<TrustRoot>,
    /// This launcher's version.
    pub version: Version,
    /// The system whose game runs on this PC. `None`: neither does.
    pub target: Option<Target>,
}

/// What a release has for this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Offer {
    /// Loose files, to be downloaded and no more.
    Files,
    /// A game that can be installed.
    Package(Target),
    /// Nothing, and why.
    Nothing(Notice),
}

/// A release that passed every check, with the bytes that prove it.
pub(super) struct Published {
    pub release: SeasonRelease,
    pub bytes: Vec<u8>,
    pub signatures: ManifestSignatures,
    pub offer: Offer,
    /// What to download for `offer`, for somebody who has nothing: nothing of
    /// what is for another system.
    objects: Vec<(Sha256Digest, u64)>,
    /// The game as it is once it is installed.
    installed: Option<SeasonPackage>,
}

/// How the published game gets to this PC.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum Way {
    /// As a whole, from its archive.
    #[default]
    Whole,
    /// The installed one has the same package. Only these are missing, or
    /// nothing is but there is something too much.
    Patch(Vec<SeasonFile>),
}

impl Published {
    /// What there is for this PC is decided here, before anything is counted
    /// or asked for.
    pub(super) fn new(
        release: SeasonRelease,
        bytes: Vec<u8>,
        signatures: ManifestSignatures,
        target: Option<Target>,
    ) -> Self {
        let offer = match (&release.manifest.install, target) {
            (None, _) => Offer::Files,
            (Some(_), None) => Offer::Nothing(Notice::Unsupported),
            (Some(install), Some(target)) if install.targets.contains_key(&target) => {
                Offer::Package(target)
            }
            (Some(_), Some(_)) => Offer::Nothing(Notice::NoTarget),
        };
        let objects = match offer {
            Offer::Files => release.objects(),
            Offer::Package(target) => {
                let archive = release.package(target);
                let archive = archive.map(|package| (package.sha256, package.size_bytes));
                archive
                    .into_iter()
                    .chain(objects_of(release.addons(target)))
                    .collect()
            }
            Offer::Nothing(_) => Vec::new(),
        };
        let installed = match offer {
            Offer::Package(target) => release.installed(target),
            _ => None,
        };
        Self {
            release,
            bytes,
            signatures,
            offer,
            objects,
            installed,
        }
    }

    /// What to download to get there on this `way`.
    pub(super) fn objects(&self, way: &Way) -> Vec<(Sha256Digest, u64)> {
        match way {
            Way::Whole => self.objects.clone(),
            Way::Patch(missing) => objects_of(missing).collect(),
        }
    }

    /// The game as it is once it is installed: [`Self::package`], and what comes
    /// on top.
    pub(super) fn installed(&self) -> Option<&SeasonPackage> {
        self.installed.as_ref()
    }

    /// What comes on top of [`Self::package`].
    pub(super) fn addons(&self) -> &[SeasonFile] {
        match self.offer {
            Offer::Package(target) => self.release.addons(target),
            _ => &[],
        }
    }

    /// The package for this PC, with its system and the number of its profile.
    /// It is exactly what is in the archive.
    pub(super) fn package(&self) -> Option<(Target, &SeasonPackage, u32)> {
        let Offer::Package(target) = self.offer else {
            return None;
        };
        let profile = self.release.manifest.install.as_ref()?.profile_version;
        Some((target, self.release.package(target)?, profile))
    }

    /// Whether `receipt` is for the game this release has. An installation from
    /// an older release is, when only another system's game changed.
    pub(super) fn is(&self, receipt: &Receipt) -> bool {
        let added = Overlay::of(&self.release, receipt.target);
        let same = match (&added, &receipt.patch) {
            (Some(added), Some(patch)) => added.is_same_game(patch),
            (added, patch) => added.is_none() && patch.is_none(),
        };
        same && self.is_base(receipt)
    }

    /// Whether the game in `receipt` was unpacked from the same archive. Then a
    /// few small files at most make the difference.
    pub(super) fn is_base(&self, receipt: &Receipt) -> bool {
        self.package().is_some_and(|(target, package, _)| {
            receipt.target == target && receipt.archive_sha256 == package.sha256
        })
    }
}

fn objects_of(files: &[SeasonFile]) -> impl Iterator<Item = (Sha256Digest, u64)> + '_ {
    files.iter().map(|file| (file.sha256, file.size_bytes))
}

/// An installation that is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Installed {
    pub receipt: Receipt,
    /// This launcher read all of it and it was right. Without that it is only a
    /// folder that says so itself.
    pub proven: bool,
    /// This launcher read it and files of its package were damaged, so it can't
    /// be patched and not be repaired without the archive.
    pub broken: bool,
}

/// How much room a release needs, and how much there is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Room {
    /// On the drive the game goes to. What still has to be downloaded counts
    /// here too when that is the same drive.
    pub needed: u64,
    /// `None`: it can't be told.
    pub free: Option<u64>,
    /// On the drive of the downloads, when that is another one.
    pub elsewhere: u64,
    /// How much is missing on the one that lacks more.
    pub short: u64,
}

/// What is known about the place of the game.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Home {
    /// The launcher's folder there, to be shown.
    pub folder: Option<String>,
    /// Why nothing can be installed there.
    pub notice: Option<Notice>,
    pub installed: Option<Installed>,
    pub room: Room,
    /// How the published game gets there, if it isn't there.
    pub way: Way,
    /// Whether its archive has to be downloaded for that.
    pub archive: bool,
}

impl Home {
    /// Why more has to be downloaded now than the page said when this was `shown`.
    pub(super) fn why_more(&self, shown: &Self) -> Notice {
        match &self.installed {
            None if shown.installed.is_some() => Notice::Gone,
            Some(there) if there.broken && !shown.archive => Notice::BaseDamaged,
            _ => Notice::ArchiveLost,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Idle,
    /// Asking what is published.
    Checking,
    /// Something is published and verified.
    Ready,
    /// The same questions again, before a download starts.
    Starting,
    /// Hashing the files that are already here.
    Scanning,
    Downloading,
    /// Hashing a file that just arrived.
    Verifying,
    /// Everything is here; asking once more whether it still counts.
    Finishing,
    Paused,
    /// Removing what was not finished.
    Clearing,
    /// Everything is downloaded and right. Nothing is installed from it.
    Verified,
    /// The release has nothing for this PC.
    Unavailable,
    /// The player picks a folder.
    Choosing,
    /// Writing the game's files.
    Unpacking,
    /// Reading them back.
    Proving,
    /// They are right; asking once more whether they still count, and then
    /// making them the ones that are played.
    Activating,
    /// Committed. Finish housekeeping with the lock held before offering Play.
    Cleaning,
    /// The release that is published is installed.
    Installed,
    /// The same questions again, before a start or a check of the
    /// installation.
    Asking,
    /// Reading the installation.
    Examining,
    /// Starting the game.
    Launching,
    /// Looking what could be taken over from UT4 4.15.
    Comparing,
    /// Taking it over.
    Importing,
}

impl Stage {
    /// Can be paused: what has arrived stays.
    fn downloads(self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Scanning | Self::Downloading | Self::Verifying | Self::Finishing
        )
    }

    /// Can be cancelled, not paused.
    fn installs(self) -> bool {
        matches!(
            self,
            Self::Unpacking | Self::Proving | Self::Activating | Self::Examining
        )
    }

    fn runs(self) -> bool {
        self.downloads()
            || self.installs()
            || matches!(
                self,
                Self::Checking
                    | Self::Clearing
                    | Self::Choosing
                    | Self::Asking
                    | Self::Launching
                    | Self::Cleaning
                    | Self::Comparing
                    | Self::Importing
            )
    }
}

/// Bytes, over the distinct contents of the release.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Sizes {
    /// Already here.
    pub reused: u64,
    /// The full size of everything that isn't.
    pub need: u64,
    /// How much of that has arrived.
    pub have: u64,
    /// The hashing or unpacking that is going on: done, and all of it.
    pub checked: u64,
    pub check: u64,
}

impl Sizes {
    /// What is still to be downloaded.
    pub(super) fn left(&self) -> u64 {
        self.need.saturating_sub(self.have)
    }
}

/// Something to say, and the names that belong to it.
pub(super) type Told = (Notice, Vec<String>);

pub(super) struct Inner {
    /// Grows with every job and every button that ends one.
    job: u64,
    revision: u64,
    /// The session all of the rest is for; `0` without one.
    session: u64,
    pub stage: Stage,
    pub release: Option<Arc<Published>>,
    /// The inventory whose files all passed, in this session.
    pub verified: Option<Sha256Digest>,
    pub sizes: Sizes,
    /// Whether `home` was looked at in this session, and the job that does.
    pub looked: bool,
    looking: u64,
    pub home: Home,
    pub notice: Option<Notice>,
    /// Names that belong to the notice: files in the way, missing libraries.
    pub details: Vec<String>,
    /// What else there is to say, each with its names.
    pub more: Vec<Told>,
    /// The connection has a problem that is being waited out.
    pub trouble: bool,
    /// When the wait that is going on ends ([`Env::monotonic`]).
    pub resumes: Duration,
    /// What is missing on the drive.
    short: u64,
    /// No new request before this moment. Survives a change of session: it is
    /// this connection that was asked to wait.
    pub(super) hold: Duration,
    /// What the next start draws with. Survives that too: it is this PC's.
    pub(super) renderer: Renderer,
    /// What there is to see of taking settings over, and the job whose it is.
    /// The next job puts it away.
    pub(super) import: Option<(u64, Import)>,
    pub meter: Meter,
    /// When the page last heard of progress.
    said: Duration,
}

impl Inner {
    fn new(renderer: Renderer) -> Self {
        Self {
            job: 0,
            revision: 0,
            session: 0,
            stage: Stage::Idle,
            release: None,
            verified: None,
            sizes: Sizes::default(),
            looked: false,
            looking: 0,
            home: Home::default(),
            notice: None,
            details: Vec::new(),
            more: Vec::new(),
            trouble: false,
            resumes: Duration::ZERO,
            short: 0,
            hold: Duration::ZERO,
            renderer,
            import: None,
            meter: Meter::default(),
            said: Duration::ZERO,
        }
    }

    /// Forget everything but what doesn't belong to a session, and begin again
    /// for `session`.
    fn start_over(&mut self, session: u64) {
        *self = Self {
            job: self.job + 1,
            revision: self.revision + 1,
            session,
            hold: self.hold,
            ..Self::new(self.renderer)
        };
    }

    pub(super) fn is_busy(&self) -> bool {
        self.stage.runs()
    }

    /// What there is to see of taking settings over, if it is still about the
    /// installation that is there.
    pub(super) fn import(&self) -> Option<&Import> {
        let import = self.import.as_ref();
        let import = import.filter(|(job, _)| *job == self.job && self.is_playable());
        import.map(|(_, import)| import)
    }

    /// Where things stand while nothing runs and nothing was interrupted.
    pub(super) fn settled(&self) -> Stage {
        match &self.release {
            None => Stage::Idle,
            Some(published) if matches!(published.offer, Offer::Nothing(_)) => Stage::Unavailable,
            Some(_) if self.newest().is_some() => Stage::Installed,
            Some(published) if self.verified == Some(published.release.sha256) => Stage::Verified,
            Some(_) => Stage::Ready,
        }
    }

    /// Whether the archive is only downloaded after the page said so: where it
    /// may not be needed at all.
    fn asks(&self) -> bool {
        let release = self.release.as_ref();
        matches!(self.home.way, Way::Patch(_))
            || release.is_some_and(|published| published.release.patch().is_some())
    }

    /// Whether that is so as well when a download of it has to begin again. A game
    /// that was patched once may go back to a release that has no patch.
    pub(super) fn asks_twice(&self) -> bool {
        let installed = self.home.installed.as_ref();
        self.asks() || installed.is_some_and(|there| there.receipt.patch.is_some())
    }

    /// How much may be downloaded before the player is asked again: what the page
    /// says is left of a game.
    pub(super) fn told(&self) -> u64 {
        let game = self.release.as_ref().and_then(|found| found.package());
        game.map_or(u64::MAX, |_| self.sizes.left())
    }

    /// Whether there is something to download or install, and nothing runs.
    fn can_start(&self) -> bool {
        let Some(published) = &self.release else {
            return false;
        };
        match self.stage {
            Stage::Ready | Stage::Paused => true,
            Stage::Verified => published.package().is_some(),
            _ => false,
        }
    }

    /// Whether there is an installation nothing newer is known about. Only that
    /// can be repaired: what isn't published any more can't be had again.
    fn can_repair(&self) -> bool {
        !self.stage.runs() && self.newest().is_some()
    }

    fn newest(&self) -> Option<&Installed> {
        let release = self.release.as_ref();
        let installed = self.home.installed.as_ref();
        installed.filter(|there| {
            !there.broken && release.is_none_or(|published| published.is(&there.receipt))
        })
    }

    /// Whether there is one that was checked, too.
    fn is_playable(&self) -> bool {
        self.newest().is_some_and(|there| there.proven)
    }

    pub(super) fn can_play(&self) -> bool {
        !self.stage.runs() && self.is_playable()
    }

    /// Whether another folder can be chosen. Not while there is an
    /// installation: it would be forgotten and stay on the drive.
    fn can_choose(&self) -> bool {
        let release = self.release.as_ref();
        !self.stage.runs()
            && self.looked
            && self.home.installed.is_none()
            && release.is_none_or(|published| published.package().is_some())
    }

    /// What an answer of the server says about the release, and what was seen of
    /// the installation with it.
    pub(super) fn learn(&mut self, found: &Found) {
        self.release = Some(found.published.clone());
        self.home = found.home.clone();
        self.looked = true;
    }

    /// Say all of `told`, or nothing.
    pub(super) fn tell(&mut self, told: impl IntoIterator<Item = Told>) {
        let mut told = told.into_iter();
        (self.notice, self.details) = match told.next() {
            Some((notice, details)) => (Some(notice), details),
            None => (None, Vec::new()),
        };
        self.more = told.collect();
    }

    /// Go on to `stage`: the one before it went well.
    pub(super) fn enter(&mut self, stage: Stage) {
        self.stage = stage;
        self.trouble = false;
    }
}

/// The recent past of a transfer, for its speed.
#[derive(Default)]
pub(super) struct Meter {
    total: u64,
    seen: VecDeque<(Duration, u64)>,
}

impl Meter {
    pub(super) fn add(&mut self, now: Duration, bytes: u64) {
        if self.seen.is_empty() {
            self.seen.push_back((now, self.total));
        }
        self.total += bytes;
        let several = self.seen.len() > 1;
        match self.seen.back_mut() {
            // One entry for each moment is plenty.
            Some(last) if several && now.saturating_sub(last.0) < PROGRESS / 2 => {
                last.1 = self.total;
            }
            _ => self.seen.push_back((now, self.total)),
        }
        while self.seen.len() > 2 && now.saturating_sub(self.seen[0].0) > SPEED_WINDOW {
            self.seen.pop_front();
        }
    }

    /// Bytes a second. `None` until there is something to measure, and when
    /// nothing has arrived for a while.
    fn speed(&self, now: Duration) -> Option<u64> {
        let (first, last) = (self.seen.front()?, self.seen.back()?);
        let time = last.0.saturating_sub(first.0).as_millis();
        if time == 0 || now.saturating_sub(last.0) > SPEED_WINDOW {
            return None;
        }
        u64::try_from(u128::from(last.1 - first.1) * 1000 / time).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPhase {
    /// No verified session: nothing to show.
    Locked,
    Idle,
    Checking,
    Ready,
    Starting,
    Scanning,
    Downloading,
    Verifying,
    Finishing,
    Paused,
    Clearing,
    Verified,
    Unavailable,
    Choosing,
    Unpacking,
    Proving,
    Activating,
    Installed,
    Asking,
    Examining,
    Launching,
    Comparing,
    Importing,
}

/// What the page is told about an installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledView {
    /// The release it was made from, by name.
    pub build: String,
    /// Whether it is the game that is published. `None` while that isn't known.
    pub current: Option<bool>,
    /// Whether this launcher has checked it.
    pub proven: bool,
    /// Whether its own files are damaged, so that it has to be downloaded again.
    pub damaged: bool,
}

/// Everything the page is told about the downloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DownloadView {
    /// Grows with every change, so the page can drop an older view.
    pub revision: u64,
    pub phase: DownloadPhase,
    /// The verified release, by the names its publisher gave it.
    pub build: Option<String>,
    pub maps: Option<String>,
    /// All of the release, each content once.
    pub total_bytes: u64,
    /// What was already here.
    pub reused_bytes: u64,
    /// What had to come from the server, and how much of it has.
    pub need_bytes: u64,
    pub have_bytes: u64,
    /// The hashing or unpacking that is going on.
    pub checked_bytes: u64,
    pub check_bytes: u64,
    /// Bytes a second.
    pub speed: Option<u64>,
    pub notice: Option<Notice>,
    /// Names that belong to the notice: files in the way, missing libraries.
    pub details: Vec<String>,
    /// What else there is to say, each with its names.
    pub more: Vec<Told>,
    /// The system whose game runs on this PC. `None`: neither does.
    pub platform: Option<Target>,
    /// Whether the release can be installed on this PC.
    pub installable: bool,
    /// The size of the installed game.
    pub unpacked_bytes: u64,
    /// The folder of the game, to be shown. The page can't change it: it can
    /// only ask for the system's own folder picker.
    pub folder: Option<String>,
    /// Why the game can't be installed there.
    pub folder_notice: Option<Notice>,
    /// The room an installation needs on the drive of that folder, and has.
    pub room_bytes: u64,
    pub free_bytes: Option<u64>,
    /// The room the download needs on another drive.
    pub elsewhere_bytes: u64,
    /// Whether only a few small files are missing in the installed game.
    pub patch: bool,
    /// Whether the player is asked again before a damaged game is downloaded as
    /// a whole.
    pub asks: bool,
    pub installed: Option<InstalledView>,
    /// Waiting out a connection problem.
    pub trouble: bool,
    /// Seconds until the running job goes on by itself.
    pub wait_seconds: Option<u64>,
    /// How many bytes the drive is short of.
    pub short_bytes: u64,
    /// Seconds until the launcher may ask the server again.
    pub hold_seconds: Option<u64>,
    pub can_check: bool,
    /// Download, install, resume or try again.
    pub can_start: bool,
    pub can_pause: bool,
    pub can_cancel: bool,
    pub can_choose: bool,
    pub can_repair: bool,
    pub can_play: bool,
    /// What Play draws with. `None`: there is nothing to choose.
    pub renderer: Option<Renderer>,
    pub can_set_renderer: bool,
    /// Settings from UT4 4.15: what could be taken over, or how it went.
    pub import: Option<ImportView>,
}

/// Whole seconds, rounded up; `None` for no time.
fn seconds(time: Duration) -> Option<u64> {
    Some(time.as_nanos().div_ceil(1_000_000_000))
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| u64::try_from(seconds).ok())
}

pub(super) struct Downloads<W> {
    pub season: Arc<Season<W>>,
    /// `None` when the system did not say where a program may keep its files.
    pub place: Option<Place>,
    pub rules: Rules,
    inner: Mutex<Inner>,
    /// The latest job's number, for the ones that have to stop.
    turn: watch::Sender<u64>,
    /// Held by the job that runs: one at a time.
    pub work: AsyncMutex<Paces>,
}

impl<W: World> Downloads<W> {
    pub(super) fn new(season: Arc<Season<W>>, place: Option<Place>, rules: Rules) -> Self {
        let prefs = place.as_ref().map(|place| &place.prefs);
        let renderer = prefs.map_or_else(Renderer::default, |at| settings::read_renderer(at));
        Self {
            season,
            place,
            rules,
            inner: Mutex::new(Inner::new(renderer)),
            turn: watch::Sender::new(0),
            work: AsyncMutex::new(Paces::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn now(&self) -> Duration {
        self.season.env.monotonic()
    }

    /// The release can expire before the session, even during a stalled
    /// transfer. Keep the login and any server hold. A check for a new
    /// release and cleanup of partials do not depend on the old release.
    fn release_left(&self, inner: &mut Inner) -> Option<Duration> {
        if matches!(
            inner.stage,
            Stage::Checking | Stage::Clearing | Stage::Asking
        ) {
            return None;
        }
        let expires = inner.release.as_ref()?.release.manifest.expires_at;
        let left = (expires - self.season.env.utc())
            .to_std()
            .unwrap_or_default();
        if left.is_zero() {
            inner.start_over(inner.session);
            inner.notice = Some(Notice::Expired);
            self.turn.send_replace(inner.job);
        }
        Some(left)
    }

    /// The session this all belongs to. When it is over or another one, what is
    /// known is forgotten first and whatever runs is told to stop.
    fn follow(&self, inner: &mut Inner) -> Option<Session> {
        let session = self.season.session();
        let number = session.as_ref().map_or(0, |session| session.number);
        if inner.session != number {
            inner.start_over(number);
            self.turn.send_replace(inner.job);
        }
        self.release_left(inner);
        session
    }

    pub(super) fn view(&self) -> DownloadView {
        let now = self.now();
        let mut inner = self.lock();
        let live = self.follow(&mut inner).is_some();
        let stage = inner.stage;
        let ready = self.rules.keys.is_some();
        let held = inner.hold > now;
        let running = stage.runs();
        let release = inner.release.as_ref();
        let package = release.and_then(|published| published.package());
        let home = &inner.home;
        let idle = live && ready && !running && !held;
        DownloadView {
            revision: inner.revision,
            phase: match stage {
                _ if !live => DownloadPhase::Locked,
                Stage::Idle => DownloadPhase::Idle,
                Stage::Checking => DownloadPhase::Checking,
                Stage::Ready => DownloadPhase::Ready,
                Stage::Starting => DownloadPhase::Starting,
                Stage::Scanning => DownloadPhase::Scanning,
                Stage::Downloading => DownloadPhase::Downloading,
                Stage::Verifying => DownloadPhase::Verifying,
                Stage::Finishing => DownloadPhase::Finishing,
                Stage::Paused => DownloadPhase::Paused,
                Stage::Clearing => DownloadPhase::Clearing,
                Stage::Verified => DownloadPhase::Verified,
                Stage::Unavailable => DownloadPhase::Unavailable,
                Stage::Choosing => DownloadPhase::Choosing,
                Stage::Unpacking => DownloadPhase::Unpacking,
                Stage::Proving => DownloadPhase::Proving,
                Stage::Activating | Stage::Cleaning => DownloadPhase::Activating,
                Stage::Installed => DownloadPhase::Installed,
                Stage::Asking => DownloadPhase::Asking,
                Stage::Examining => DownloadPhase::Examining,
                Stage::Launching => DownloadPhase::Launching,
                Stage::Comparing => DownloadPhase::Comparing,
                Stage::Importing => DownloadPhase::Importing,
            },
            build: release.map(|p| p.release.manifest.build_id.clone()),
            maps: release.map(|p| p.release.manifest.map_set.clone()),
            total_bytes: release.map_or(0, |p| {
                let objects = p.objects(&home.way);
                objects.iter().map(|(_, size)| size).sum()
            }),
            reused_bytes: inner.sizes.reused,
            need_bytes: inner.sizes.need,
            have_bytes: inner.sizes.have,
            checked_bytes: inner.sizes.checked,
            check_bytes: inner.sizes.check,
            speed: inner
                .meter
                .speed(now)
                .filter(|_| stage == Stage::Downloading),
            notice: match inner.notice {
                None if live && !ready => Some(Notice::NoKeys),
                notice => notice,
            },
            details: inner.details.clone(),
            more: inner.more.clone(),
            platform: self.rules.target.filter(|_| live),
            installable: package.is_some(),
            unpacked_bytes: release
                .and_then(|published| published.installed())
                .map_or(0, |game| game.unpacked_size_bytes),
            folder: home.folder.clone(),
            folder_notice: home.notice,
            room_bytes: home.room.needed,
            free_bytes: home.room.free,
            elsewhere_bytes: home.room.elsewhere,
            patch: matches!(home.way, Way::Patch(_)),
            asks: inner.asks(),
            installed: home.installed.as_ref().map(|there| {
                let is = |published: &Arc<Published>| published.is(&there.receipt);
                let current = release.map(|published| !there.broken && is(published));
                InstalledView {
                    build: match release {
                        // The same game under a newer release's name.
                        Some(published) if current == Some(true) => {
                            published.release.manifest.build_id.clone()
                        }
                        _ => there.receipt.build_id.clone(),
                    },
                    current,
                    proven: there.proven,
                    damaged: there.broken,
                }
            }),
            trouble: running && inner.trouble,
            wait_seconds: seconds(inner.resumes.saturating_sub(now)).filter(|_| running),
            short_bytes: inner.short,
            hold_seconds: seconds(inner.hold.saturating_sub(now)).filter(|_| live && !running),
            can_check: idle,
            can_start: live && !held && inner.can_start(),
            can_pause: stage.downloads(),
            can_cancel: match stage {
                Stage::Checking
                | Stage::Paused
                | Stage::Choosing
                | Stage::Asking
                | Stage::Comparing => true,
                Stage::Ready => inner.sizes.have > 0,
                stage => stage.downloads() || stage.installs(),
            },
            can_choose: live && self.rules.target.is_some() && inner.can_choose(),
            can_repair: idle && inner.can_repair(),
            can_play: idle && inner.can_play(),
            renderer: Some(inner.renderer).filter(|_| live && self.has_renderers()),
            can_set_renderer: live && !running && self.has_renderers(),
            import: inner.import().map(Import::view),
        }
    }

    // ---- What the player can ask for -------------------------------------

    /// Take over from whatever runs, if there is a session and `allowed` says
    /// yes. It moves the stage on.
    pub(super) fn begin(&self, allowed: impl FnOnce(&mut Inner, bool) -> bool) -> Option<Ticket> {
        let now = self.now();
        let mut inner = self.lock();
        let session = self.follow(&mut inner)?;
        let held = inner.hold > now;
        if !allowed(&mut inner, held) {
            return None;
        }
        inner.job += 1;
        inner.revision += 1;
        if inner.notice.is_none() {
            inner.details.clear();
            inner.more.clear();
        }
        inner.trouble = false;
        inner.resumes = Duration::ZERO;
        inner.short = 0;
        inner.meter = Meter::default();
        self.turn.send_replace(inner.job);
        Some(Ticket {
            job: inner.job,
            session,
        })
    }

    /// Look at what is published now.
    pub(super) fn begin_check(&self) -> Option<Job> {
        self.rules.keys.as_ref()?;
        self.begin(|inner, held| {
            let yes = !held && !inner.stage.runs();
            if yes {
                inner.stage = Stage::Checking;
                inner.notice = None;
            }
            yes
        })
        .map(Job::Check)
    }

    /// See what is installed, once in every session. Asks nobody. Another job
    /// may end this one before it is done; then the next call starts it again.
    pub(super) fn begin_look(&self) -> Option<Job> {
        self.rules.target?;
        self.begin(|inner, _| {
            let yes = !inner.looked && inner.looking != inner.job && inner.stage == Stage::Idle;
            if yes {
                inner.looking = inner.job + 1;
            }
            yes
        })
        .map(Job::Look)
    }

    /// Let the player pick the folder for the game.
    pub(super) fn begin_choose(&self) -> Option<Job> {
        self.rules.target?;
        self.begin(|inner, _| {
            let yes = inner.can_choose();
            if yes {
                inner.stage = Stage::Choosing;
                inner.notice = None;
            }
            yes
        })
        .map(Job::Choose)
    }

    /// Read the installation and put right what isn't.
    pub(super) fn begin_repair(&self) -> Option<Job> {
        self.begin_with_installed(|inner| inner.can_repair())
            .map(Job::Repair)
    }

    /// Start the game, with what it is to draw with in this moment.
    pub(super) fn begin_play(&self) -> Option<Job> {
        let mut renderer = Renderer::default();
        let ticket = self.begin_with_installed(|inner| {
            renderer = inner.renderer;
            inner.can_play()
        })?;
        Some(Job::Play(ticket, renderer))
    }

    pub(super) fn begin_with_installed(
        &self,
        allowed: impl FnOnce(&mut Inner) -> bool,
    ) -> Option<Ticket> {
        self.rules.keys.as_ref()?;
        self.begin(|inner, held| {
            let yes = !held && allowed(inner);
            if yes {
                inner.stage = Stage::Asking;
                inner.notice = None;
            }
            yes
        })
    }

    /// Download and install the release that is shown, or go on with it. A
    /// second click while it runs does nothing.
    pub(super) fn begin_start(&self) -> Option<Job> {
        self.begin(|inner, held| {
            let yes = !held && inner.can_start();
            if yes {
                inner.stage = Stage::Starting;
                inner.notice = None;
            }
            yes
        })
        .map(Job::Fetch)
    }

    /// Stop and keep what has arrived.
    pub(super) fn pause(&self) {
        let _ = self.begin(|inner, _| {
            let yes = inner.stage.downloads();
            if yes {
                inner.stage = Stage::Paused;
                inner.notice = None;
            }
            yes
        });
    }

    /// Give up. A question just stops; a download also loses what was not
    /// finished, and an installation what was unpacked. Files that are complete
    /// stay: another release may use them.
    pub(super) fn begin_cancel(&self) -> Option<Job> {
        let mut clear = false;
        let ticket = self.begin(|inner, _| {
            match inner.stage {
                Stage::Checking | Stage::Choosing | Stage::Asking | Stage::Comparing => {
                    inner.stage = inner.settled();
                }
                stage
                    if stage.downloads()
                        || stage.installs()
                        || matches!(stage, Stage::Paused | Stage::Ready) =>
                {
                    inner.stage = Stage::Clearing;
                    clear = true;
                }
                _ => return false,
            }
            inner.notice = None;
            true
        })?;
        clear.then_some(Job::Clear(ticket))
    }

    // ---- How the work changes it -----------------------------------------

    /// Change something while nothing runs, which no job has to know about.
    /// `None`: a job runs, or there is no session.
    pub(super) fn change_settled<T>(&self, change: impl FnOnce(&mut Inner) -> T) -> Option<T> {
        let mut inner = self.lock();
        self.follow(&mut inner)?;
        if inner.stage.runs() {
            return None;
        }
        inner.revision += 1;
        Some(change(&mut inner))
    }

    /// Stop at the earlier deadline. Use the same lock order as a state change.
    fn time_left(&self, ticket: &Ticket) -> Result<Duration, End> {
        let mut inner = self.lock();
        let remaining = self.release_left(&mut inner);
        let session = self.season.session().ok_or(End::Stopped)?;
        if inner.job != ticket.job || session.number != ticket.session.number {
            return Err(End::Stopped);
        }
        Ok(remaining.map_or(session.left, |left| left.min(session.left)))
    }

    pub(super) fn current(&self, ticket: &Ticket) -> Result<(), End> {
        self.time_left(ticket).map(|_| ())
    }

    /// The last question before a start: whether the job and its session still
    /// hold, and in the same moment which name the server suggested for this
    /// player when the job asked it. Nothing is locked any more afterwards.
    pub(super) fn player_name(&self, ticket: &Ticket) -> Result<Option<PlayerName>, End> {
        let mut inner = self.lock();
        self.release_left(&mut inner);
        if inner.job != ticket.job {
            return Err(End::Stopped);
        }
        self.season
            .while_signed_in(ticket.session.number, |member| member.player_name.clone())
            .ok_or(End::Stopped)
    }

    /// Only a deliberate pause can finish saving the displayed buffer. The
    /// worker still owns the vault. Sign-out and cancellation discard it.
    pub(super) fn paused(&self, ticket: &Ticket) -> bool {
        let mut inner = self.lock();
        self.follow(&mut inner);
        inner.session == ticket.session.number
            && inner.job == ticket.job + 1
            && inner.stage == Stage::Paused
    }

    /// Change the state for `ticket` and tell the page. Neither the job nor its
    /// session can end while `change` runs, so it must be quick.
    pub(super) fn step<T>(
        &self,
        ticket: &Ticket,
        change: impl FnOnce(&mut Inner) -> T,
    ) -> Result<T, End> {
        self.change(ticket, change, true)
    }

    /// [`Self::step`] for what changes many times a second.
    pub(super) fn progress(
        &self,
        ticket: &Ticket,
        change: impl FnOnce(&mut Inner),
    ) -> Result<(), End> {
        self.change(ticket, change, false)
    }

    fn change<T>(
        &self,
        ticket: &Ticket,
        change: impl FnOnce(&mut Inner) -> T,
        tell: bool,
    ) -> Result<T, End> {
        let now = self.now();
        let (done, tell) = {
            let mut inner = self.lock();
            self.release_left(&mut inner);
            if inner.job != ticket.job {
                return Err(End::Stopped);
            }
            let done = self
                .season
                .while_signed_in(ticket.session.number, |_| change(&mut inner))
                .ok_or(End::Stopped)?;
            inner.revision += 1;
            let tell = tell || now.saturating_sub(inner.said) >= PROGRESS;
            if tell {
                inner.said = now;
            }
            (done, tell)
        };
        if tell {
            self.season.env.progressed();
        }
        Ok(done)
    }

    /// The job could not go on. What it found and what it has stay.
    pub(super) fn fail(&self, ticket: &Ticket, failure: &Failure) {
        let hold = self.now() + failure.hold;
        let _ = self.step(ticket, |inner| {
            inner.notice = Some(failure.notice);
            inner.details.clone_from(&failure.details);
            inner.more.clear();
            inner.short = failure.short;
            inner.hold = inner.hold.max(hold);
            if failure.notice == Notice::Gone {
                inner.home.installed = None;
            }
            if failure.notice.ends_release() {
                inner.release = None;
                inner.sizes = Sizes::default();
            }
            inner.stage = if inner.release.is_some() && inner.stage.downloads() {
                Stage::Paused
            } else {
                inner.settled()
            };
        });
    }

    /// Ends when `ticket` may do nothing more. A session that runs out while
    /// the PC sleeps is noticed within [`WATCH_STEP`] of waking, and by
    /// [`Self::current`] before the next piece is used.
    pub(super) async fn stopped(&self, ticket: &Ticket) {
        let mut jobs = self.turn.subscribe();
        let mut sessions = self.season.turns();
        loop {
            // Marked as seen before looking, so no change falls in between.
            jobs.borrow_and_update();
            sessions.borrow_and_update();
            let Ok(left) = self.time_left(ticket) else {
                return;
            };
            tokio::select! {
                _ = jobs.changed() => {}
                _ = sessions.changed() => {}
                () = self.season.env.sleep(left.min(WATCH_STEP)) => {}
            }
        }
    }
}

/// The session's end is looked for at least this often: a sleeping PC may not
/// count the time it slept.
const WATCH_STEP: Duration = Duration::from_secs(30);
