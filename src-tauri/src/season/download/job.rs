//! The work itself, one step after the other.
//!
//! A download asks again who the player is and what is published, hashes what
//! is already here, fetches the rest one object at a time, asks both questions
//! once more and only then says that the release is verified. A pause, a lost
//! connection or a restart leaves unfinished objects as they are; the next run
//! goes through the same steps and picks up where each file ends.
//!
//! With a release that can be installed the same job goes on from there
//! ([`super::install`]).

use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::io::ErrorKind;
use std::path::Path;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use ncp_host::season::import::{Category, Preview};
use ncp_host::season::play::Renderer;
use ncp_host::season::site::Receipt;
use ncp_host::vault::{self, OpenVault, Partial, Pending, Vault, VaultError};
use ncp_manifest::season::{Accepted, SeasonError, SeasonRelease};
use ncp_manifest::{Error as ManifestError, ManifestSignatures, Sha256Digest};
use ncp_net::{ranged_start, RangedLost, RangedRefusal};
use serde_json::json;
use tokio::task::spawn_blocking;

use super::super::flow::{self, Session};
use super::super::wire::CHANNEL;
use super::state::{
    Body as _, Downloads, Home, Inner, Offer, Published, Sizes, Stage, Way, World, PROGRESS,
};
use super::wire::{self, Ask, Denied, File, Link, Notice, Trouble};

/// Problems in a row before a job gives up.
const MAX_TRIES: u32 = 5;
/// A download that got this much further than ever before counts from the
/// start again.
const GOT_FURTHER: u64 = 8 * 1024 * 1024;
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How long to stay away after being rate limited, when the server didn't say.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);
/// The longest a job waits for a server that asked for time. For more than
/// that it stops, and the player can't start another one before.
const MAX_WAIT: Duration = Duration::from_secs(120);
const MAX_HOLD: Duration = Duration::from_secs(3600);
/// A link is not used in its last moments, or in the second half of a very
/// short life.
const LINK_MARGIN: Duration = Duration::from_secs(30);
/// How much is collected in memory before it is written.
const PIECE: usize = 1024 * 1024;
/// Left free on the drive.
pub(super) const SPARE: u64 = 64 * 1024 * 1024;
/// A small file that can't be put in its place may be open in a virus scanner.
pub(super) const COMMIT_TRIES: u32 = 5;
pub(super) const COMMIT_WAIT: Duration = Duration::from_millis(100);

/// What allows a job to do anything.
#[derive(Clone)]
pub(super) struct Ticket {
    pub job: u64,
    pub session: Session,
}

/// Work to run in the background after a `begin_*` call accepted it.
pub(super) enum Job {
    /// Look at what is published.
    Check(Ticket),
    /// Bring everything here, and install it if it can be.
    Fetch(Ticket),
    /// Remove what is unfinished.
    Clear(Ticket),
    /// Look at what is installed.
    Look(Ticket),
    /// Let the player pick a folder.
    Choose(Ticket),
    /// Check the installation, and make a new one if it isn't right.
    Repair(Ticket),
    /// Start the game, drawing with this.
    Play(Ticket, Renderer),
    /// See what could be taken over from UT4 4.15.
    Preview(Ticket),
    /// Take these over, if they still are as they were shown.
    Import(Ticket, Arc<Preview>, Vec<Category>),
}

impl Job {
    fn ticket(&self) -> &Ticket {
        match self {
            Self::Check(ticket)
            | Self::Fetch(ticket)
            | Self::Clear(ticket)
            | Self::Look(ticket)
            | Self::Choose(ticket)
            | Self::Repair(ticket)
            | Self::Play(ticket, _)
            | Self::Preview(ticket)
            | Self::Import(ticket, ..) => ticket,
        }
    }
}

/// Why a job ended early.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum End {
    /// Something else took over. There is nothing left to say or change.
    Stopped,
    /// ut4stats does not accept the session any more.
    Refused,
    /// More has to be downloaded than the player was told.
    More,
    Failed(Failure),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Failure {
    pub notice: Notice,
    /// How long to stay away.
    pub hold: Duration,
    /// How many bytes the drive is short of.
    pub short: u64,
    /// Names that belong to the notice.
    pub details: Vec<String>,
}

impl Failure {
    fn of(notice: Notice) -> Self {
        Self {
            notice,
            hold: Duration::ZERO,
            short: 0,
            details: Vec::new(),
        }
    }
}

impl End {
    /// The drive lacks `short` bytes.
    pub(super) fn no_space(short: u64) -> Self {
        Self::Failed(Failure {
            notice: Notice::NoSpace,
            hold: Duration::ZERO,
            short,
            details: Vec::new(),
        })
    }

    /// `notice`, with the names it is about.
    pub(super) fn about(notice: Notice, details: Vec<String>) -> Self {
        Self::Failed(Failure {
            notice,
            hold: Duration::ZERO,
            short: 0,
            details,
        })
    }
}

impl From<Notice> for End {
    fn from(notice: Notice) -> Self {
        Self::about(notice, Vec::new())
    }
}

impl From<VaultError> for End {
    fn from(error: VaultError) -> Self {
        match error {
            VaultError::Full => Notice::NoSpace,
            VaultError::InUse => Notice::InUse,
            VaultError::Linked => Notice::Linked,
            VaultError::Failed => Notice::Disk,
        }
        .into()
    }
}

/// How often something may be asked for. Each limit is `(count, time)`.
struct Pace {
    limits: &'static [(usize, Duration)],
    /// The moments of the latest requests, oldest first.
    sent: VecDeque<Duration>,
}

impl Pace {
    fn new(limits: &'static [(usize, Duration)]) -> Self {
        Self {
            limits,
            sent: VecDeque::new(),
        }
    }

    /// How long the next request has to wait. Counts it when it needn't.
    fn next(&mut self, now: Duration) -> Duration {
        let wait = self
            .limits
            .iter()
            .filter_map(|(count, time)| {
                let nth = self.sent.len().checked_sub(*count)?;
                Some((self.sent[nth] + *time).saturating_sub(now))
            })
            .max()
            .unwrap_or_default();
        if wait.is_zero() {
            let longest = self.limits.iter().map(|(count, _)| *count).max();
            if self.sent.len() >= longest.unwrap_or(0) {
                self.sent.pop_front();
            }
            self.sent.push_back(now);
        }
        wait
    }
}

/// Kept from job to job: the server counts requests, not downloads. Each limit
/// is a little under the server's own.
pub(super) struct Paces {
    /// Who the player is and what is published. The server allows 60 a minute.
    questions: Pace,
    /// Links. The server allows 120 a minute and 1,200 an hour.
    links: Pace,
}

impl Paces {
    pub(super) fn new() -> Self {
        const MINUTE: Duration = Duration::from_secs(60);
        const HOUR: Duration = Duration::from_secs(3600);
        Self {
            questions: Pace::new(&[(40, MINUTE)]),
            links: Pace::new(&[(100, MINUTE), (1100, HOUR)]),
        }
    }
}

/// How many problems there were in a row.
#[derive(Default)]
struct Tries {
    failed: u32,
    /// The most that was ever here when the count last started again.
    best: u64,
}

impl Tries {
    /// How long to wait before the next try, or that there is none.
    fn after(&mut self, trouble: Trouble) -> Result<Duration, End> {
        let asked = match trouble.wait {
            Some(wait) => Some(wait.clamp(Duration::from_secs(1), MAX_HOLD)),
            None if trouble.notice == Notice::RateLimited => Some(RATE_LIMIT_WAIT),
            None => None,
        };
        let wait = asked.unwrap_or_else(|| Duration::from_secs(1 << self.failed).min(MAX_BACKOFF));
        self.failed += 1;
        // An answer that makes no sense won't make more of it a second later.
        if trouble.notice == Notice::BadReply || self.failed >= MAX_TRIES || wait > MAX_WAIT {
            return Err(End::Failed(Failure {
                notice: trouble.notice,
                hold: asked.unwrap_or_default(),
                short: 0,
                details: Vec::new(),
            }));
        }
        Ok(wait)
    }

    /// `have` bytes of the release are here. Only what was never reached before
    /// counts, so a transfer that starts over again and again still ends.
    fn reached(&mut self, have: u64) {
        if have >= self.best + GOT_FURTHER {
            self.best = have;
            self.failed = 0;
        }
    }
}

/// A link with the time it has left.
struct Held {
    link: Link,
    until: Duration,
    /// The same by the PC's clock, which goes on while it sleeps.
    until_utc: DateTime<Utc>,
}

/// How a transfer ended.
enum Got {
    /// Everything there is to get.
    All,
    /// Not all of it. `true`: the storage did not accept the link.
    Trouble(Trouble, bool),
    /// The server can't continue where this file ends.
    StartOver,
}

const NO_ANSWER: Trouble = Trouble {
    notice: Notice::Unavailable,
    wait: None,
};

/// What to make of a storage answer that brings no bytes.
fn refused(refusal: RangedRefusal, from: u64, wait: Option<Duration>) -> Result<Got, End> {
    let trouble = |notice| Got::Trouble(Trouble { notice, wait }, false);
    Ok(match refusal {
        // Run out, or never good. Says nothing about the player's session.
        RangedRefusal::Status(400 | 401 | 403) => Got::Trouble(
            Trouble {
                notice: Notice::Refused,
                wait,
            },
            true,
        ),
        RangedRefusal::Status(404) => return Err(Notice::Missing.into()),
        RangedRefusal::Status(429) => trouble(Notice::RateLimited),
        RangedRefusal::Status(408 | 500..=599) => trouble(Notice::Unavailable),
        RangedRefusal::Unsatisfiable | RangedRefusal::Malformed if from > 0 => Got::StartOver,
        _ => trouble(Notice::BadReply),
    })
}

/// Work for a thread that may wait for the disk. It is always waited for: the
/// next job must not find the last one's files open.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, End> {
    spawn_blocking(work)
        .await
        .map_err(|_| VaultError::Failed.into())
}

/// The newest inventory this launcher ever accepted.
fn read_record(path: &Path) -> Result<Option<Accepted>, Notice> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| Notice::Record),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Notice::Record),
    }
}

fn write_record(path: &Path, accepted: &Accepted) -> Result<Pending, Notice> {
    let folder = path.parent().ok_or(Notice::Record)?;
    fs::create_dir_all(folder).map_err(|_| Notice::Record)?;
    let bytes = serde_json::to_vec(accepted).map_err(|_| Notice::Record)?;
    Pending::write(path, &bytes).map_err(|_| Notice::Record)
}

fn why(error: &SeasonError) -> Notice {
    match error {
        SeasonError::Manifest(ManifestError::Expired { .. }) => Notice::Expired,
        SeasonError::Manifest(
            ManifestError::LauncherTooOld { .. } | ManifestError::SchemaVersionUnsupported { .. },
        ) => Notice::LauncherTooOld,
        SeasonError::Manifest(ManifestError::SequenceTooOld { .. })
        | SeasonError::SequenceReused => Notice::RolledBack,
        _ => Notice::Unverified,
    }
}

/// Count missing objects separately. An absent empty file needs zero bytes.
pub(super) fn estimate(vault: &Vault, objects: &[(Sha256Digest, u64)]) -> (Sizes, bool) {
    let mut sizes = Sizes::default();
    let mut present = true;
    for (digest, size) in objects {
        if vault.has(digest, *size) {
            sizes.reused += size;
        } else {
            present = false;
            sizes.need += size;
            let started = vault.started(digest);
            if started <= *size {
                sizes.have += started;
            }
        }
    }
    (sizes, present)
}

/// Drop `done`, which nobody is allowed to use any more: with an installation
/// that wasn't finished, that is a lot of files to remove.
async fn put_away<T: Send + 'static>(done: T, end: End) -> End {
    let _ = blocking(move || drop(done)).await;
    end
}

/// What [`Downloads::refresh`] found.
pub(super) struct Found {
    pub published: Arc<Published>,
    pub sizes: Sizes,
    /// Whether all of it is downloaded, by the lengths of the files.
    pub present: bool,
    pub home: Home,
}

impl<W: World> Downloads<W> {
    /// Do what a `begin_*` call accepted.
    pub(super) async fn run(self: Arc<Self>, job: Job) {
        let ticket = job.ticket();
        let ended = match self.or_stop(ticket, self.work.lock()).await {
            Err(end) => Err(end),
            Ok(mut paces) => match &job {
                Job::Check(ticket) => self.check(ticket, &mut paces).await,
                Job::Fetch(ticket) => self.fetch(ticket, &mut paces).await,
                Job::Clear(ticket) => self.clear(ticket).await,
                Job::Look(ticket) => self.look(ticket).await,
                Job::Choose(ticket) => self.choose(ticket).await,
                Job::Repair(ticket) => self.repair(ticket, &mut paces).await,
                Job::Play(ticket, renderer) => self.play(ticket, &mut paces, *renderer).await,
                Job::Preview(ticket) => self.preview(ticket, &mut paces).await,
                Job::Import(ticket, shown, chosen) => {
                    self.import(ticket, &mut paces, shown, chosen).await
                }
            },
        };
        match ended {
            Ok(()) | Err(End::Stopped) => {}
            Err(End::Refused) => self.season.refuse(ticket.session.number).await,
            Err(End::Failed(failure)) => self.fail(ticket, &failure),
            // Where it can happen the page is told the new price.
            Err(End::More) => self.fail(ticket, &Failure::of(Notice::ArchiveLost)),
        }
        self.season.env.progressed();
    }

    /// Wait for `work`, or until `ticket` may do nothing more.
    pub(super) async fn or_stop<T>(
        &self,
        ticket: &Ticket,
        work: impl Future<Output = T>,
    ) -> Result<T, End> {
        tokio::select! {
            biased;
            () = self.stopped(ticket) => Err(End::Stopped),
            done = work => Ok(done),
        }
    }

    /// Wait `time`, and let the page say so.
    async fn wait(
        &self,
        ticket: &Ticket,
        time: Duration,
        trouble: Option<Trouble>,
    ) -> Result<(), End> {
        let resumes = self.now() + time;
        self.step(ticket, |inner| {
            if let Some(reason) = trouble {
                inner.trouble = true;
                // Pausing or cancelling a retry must not reset a server hold.
                if reason.wait.is_some() || reason.notice == Notice::RateLimited {
                    inner.hold = inner.hold.max(resumes);
                }
            }
            inner.resumes = resumes;
        })?;
        self.or_stop(ticket, self.season.env.sleep(time)).await
    }

    /// Wait before the next try, if there is to be one.
    async fn settle(
        &self,
        ticket: &Ticket,
        tries: &mut Tries,
        trouble: Trouble,
    ) -> Result<(), End> {
        let time = tries.after(trouble)?;
        self.wait(ticket, time, Some(trouble)).await
    }

    /// Wait until one more request keeps to `pace`.
    async fn pace(&self, ticket: &Ticket, pace: &mut Pace) -> Result<(), End> {
        loop {
            let time = pace.next(self.now());
            if time.is_zero() {
                return Ok(());
            }
            self.wait(ticket, time, None).await?;
        }
    }

    // ---- What is published --------------------------------------------------

    /// Ask who the player is and what is published, and check all of it.
    pub(super) async fn refresh(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
    ) -> Result<Found, End> {
        let mut tries = Tries::default();
        loop {
            self.pace(ticket, &mut paces.questions).await?;
            let confirmed = self.season.confirm(&ticket.session);
            match self.or_stop(ticket, confirmed).await? {
                Ok(()) => break,
                Err(flow::Denied::Refused) => return Err(End::Refused),
                Err(flow::Denied::Trouble(trouble)) => {
                    self.settle(ticket, &mut tries, trouble.into()).await?;
                }
            }
        }
        let bytes = self.file(ticket, paces, &mut tries, File::Manifest).await?;
        let minisig = self.file(ticket, paces, &mut tries, File::Minisig).await?;
        let slh_dsa = self.file(ticket, paces, &mut tries, File::SlhDsa).await?;

        let this = self.clone();
        let (found, record) = blocking(move || this.accept(bytes, minisig, slh_dsa)).await??;
        match record {
            Some(record) => {
                let written = self.commit(ticket, record, |_| {}).await;
                written.map_err(|end| match end {
                    End::Failed(_) => Notice::Record.into(),
                    end => end,
                })?;
            }
            None => self.current(ticket)?,
        }
        Ok(found)
    }

    async fn file(
        &self,
        ticket: &Ticket,
        paces: &mut Paces,
        tries: &mut Tries,
        file: File,
    ) -> Result<Vec<u8>, End> {
        loop {
            self.pace(ticket, &mut paces.questions).await?;
            let ask = Ask::File(file, &ticket.session.token);
            let reply = self.or_stop(ticket, self.season.env.ask(ask)).await?;
            match wire::read_file(reply) {
                Ok(bytes) => return Ok(bytes),
                Err(Denied::Refused) => return Err(End::Refused),
                Err(Denied::Missing) if file == File::Manifest => {
                    return Err(Notice::Unpublished.into())
                }
                Err(Denied::Missing) => return Err(Notice::Incomplete.into()),
                Err(Denied::Trouble(trouble)) => self.settle(ticket, tries, trouble).await?,
            }
        }
    }

    /// Every check on the bytes: the signatures, then what they say, then
    /// whether it is as new as the newest one ever accepted. The record of that
    /// comes back too, if it has to change.
    fn accept(
        &self,
        bytes: Vec<u8>,
        minisig: Vec<u8>,
        slh_dsa: Vec<u8>,
    ) -> Result<(Found, Option<Pending>), Notice> {
        let keys = self.rules.keys.as_ref().ok_or(Notice::NoKeys)?;
        let place = self.place.as_ref().ok_or(Notice::Disk)?;
        let text = |bytes| String::from_utf8(bytes).map_err(|_| Notice::Unverified);
        let signatures = ManifestSignatures {
            minisig: text(minisig)?,
            slh_dsa: text(slh_dsa)?,
        };
        let accepted = read_record(&place.record)?;
        let release = SeasonRelease::load_and_verify(
            &bytes,
            &signatures,
            keys,
            CHANNEL,
            self.season.env.utc(),
            &self.rules.version,
            accepted.as_ref(),
        )
        .map_err(|error| why(&error))?;
        let newest = release.accepted();
        let record = (accepted != Some(newest))
            .then(|| write_record(&place.record, &newest))
            .transpose()?;
        let published = Published::new(release, bytes, signatures, self.rules.target);
        let (home, sizes, present) = self.survey(Some(&published));
        Ok((
            Found {
                published: Arc::new(published),
                sizes,
                present,
                home,
            },
            record,
        ))
    }

    /// Put a prepared file in its place and change the state with it, both or
    /// neither, while the job and its session still hold.
    pub(super) async fn commit(
        &self,
        ticket: &Ticket,
        pending: Pending,
        change: impl Fn(&mut Inner),
    ) -> Result<(), End> {
        let mut tries = 0;
        loop {
            let done = self.step(ticket, |inner| pending.commit_now().map(|()| change(inner)))?;
            tries += 1;
            match done {
                Ok(()) => return Ok(()),
                Err(error) if tries == COMMIT_TRIES => return Err(error.into()),
                Err(_) => {
                    let wait = self.season.env.sleep(COMMIT_WAIT);
                    self.or_stop(ticket, wait).await?;
                }
            }
        }
    }

    pub(super) fn show(
        &self,
        ticket: &Ticket,
        found: Found,
        notice: Option<Notice>,
    ) -> Result<(), End> {
        self.step(ticket, |inner| {
            // Files went missing since they were found right.
            if !found.present {
                inner.verified = None;
            }
            inner.notice = match found.published.offer {
                Offer::Nothing(why) => Some(why),
                _ => notice,
            };
            inner.sizes = found.sizes;
            inner.learn(&found);
            inner.enter(inner.settled());
        })
    }

    async fn check(self: &Arc<Self>, ticket: &Ticket, paces: &mut Paces) -> Result<(), End> {
        let found = self.refresh(ticket, paces).await?;
        self.show(ticket, found, None)
    }

    // ---- The files ----------------------------------------------------------

    pub(super) async fn open_vault(&self) -> Result<Arc<OpenVault>, End> {
        let vault = self.place.as_ref().ok_or(Notice::Disk)?.vault.clone();
        Ok(Arc::new(blocking(move || vault.open()).await??))
    }

    async fn fetch(self: &Arc<Self>, ticket: &Ticket, paces: &mut Paces) -> Result<(), End> {
        let (wanted, told, shown) = self.step(ticket, |inner| {
            let published = inner.release.as_ref();
            let wanted = published.map(|published| published.release.sha256);
            (wanted, inner.told(), inner.home.clone())
        })?;
        let found = self.refresh(ticket, paces).await?;
        let published = found.published.clone();
        if Some(published.release.sha256) != wanted {
            return self.show(ticket, found, Some(Notice::Changed));
        }
        // The page said what this takes, and the PC isn't as it was then. What is
        // in a folder that can't be used isn't known: that is said further on.
        let more = found.home.archive && found.sizes.left() > told;
        if more && found.home.notice.is_none() {
            let notice = found.home.why_more(&shown);
            return self.show(ticket, found, Some(notice));
        }

        self.build(ticket, paces, &found, told).await
    }

    /// Everything from what is already here to the end, on the way that was
    /// found. `told`: as for [`Self::build_whole`].
    async fn build(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        found: &Found,
        told: u64,
    ) -> Result<(), End> {
        let published = &found.published;
        match (&found.home.way, &found.home.installed) {
            (Way::Patch(_), Some(there)) => {
                let done = self.patch(ticket, paces, published, &there.receipt).await;
                self.or_gone(ticket, published, &there.receipt, done).await
            }
            (Way::Whole, Some(there)) if there.broken && published.is_base(&there.receipt) => {
                let known = (found.sizes, told);
                let done = self
                    .mend(ticket, paces, published, &there.receipt, known)
                    .await;
                self.or_gone(ticket, published, &there.receipt, done).await
            }
            _ => {
                self.build_whole(ticket, paces, published, found.sizes, told)
                    .await
            }
        }
    }

    /// From the archive: a verified download, and an installed game if that is
    /// what the release is. The player was `told` how much is left to download.
    /// Where it would be more because of the archive, this ends with the new
    /// price on the page.
    pub(super) async fn build_whole(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        published: &Arc<Published>,
        sizes: Sizes,
        told: u64,
    ) -> Result<(), End> {
        let way = Way::Whole;
        let package = published.package();
        if package.is_some() {
            // Before hours of downloading, not after.
            self.try_site(ticket).await?;
        }
        let vault = self.open_vault().await?;
        let objects = published.objects(&way);
        let missing = self.scan(ticket, &vault, &objects, sizes).await?;
        if !missing.is_empty() {
            let what = (&way, missing.as_slice());
            match self
                .bring(ticket, paces, &vault, published, what, told)
                .await
            {
                Err(End::More) => return self.ask_for_archive(ticket, published).await,
                done => done?,
            }
        }
        let verified = self
            .finish(ticket, paces, &vault, published, (&way, None), &objects)
            .await?;
        if verified && package.is_some() {
            self.install(ticket, paces, &vault, published).await?;
        }
        Ok(())
    }

    /// The same for the few files of a patch of the installation in `receipt`.
    /// `false`: it ended, and the page says why.
    pub(super) async fn bring_patch(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        vault: &Arc<OpenVault>,
        published: &Arc<Published>,
        (way, receipt): (&Way, &Receipt),
    ) -> Result<bool, End> {
        let objects = published.objects(way);
        let (place, all) = (self.place.as_ref().ok_or(Notice::Disk)?, objects.clone());
        let folder = place.vault.clone();
        let (sizes, _) = blocking(move || estimate(&folder, &all)).await?;
        let missing = self.scan(ticket, vault, &objects, sizes).await?;
        if !missing.is_empty() {
            let what = (way, missing.as_slice());
            self.bring(ticket, paces, vault, published, what, u64::MAX)
                .await?;
        }
        let way = (way, Some(receipt));
        self.finish(ticket, paces, vault, published, way, &objects)
            .await
    }

    /// Hash every one of `objects` that is already here. Comes back with the
    /// ones that are missing or wrong.
    async fn scan(
        self: &Arc<Self>,
        ticket: &Ticket,
        vault: &Arc<OpenVault>,
        objects: &[(Sha256Digest, u64)],
        sizes: Sizes,
    ) -> Result<Vec<(Sha256Digest, u64)>, End> {
        self.step(ticket, |inner| {
            inner.enter(Stage::Scanning);
            inner.sizes = Sizes {
                check: sizes.reused,
                ..sizes
            };
        })?;
        let mut missing = Vec::new();
        let mut checked = 0;
        for (digest, size) in objects.iter().copied() {
            let vault = vault.clone();
            let same = self
                .hash(ticket, checked, move |stop, read| {
                    Ok(match vault.object(&digest, size)? {
                        Some(mut file) => vault::digest(&mut file, stop, read)? == Some(digest),
                        None => false,
                    })
                })
                .await?;
            match same {
                Ok(true) => checked += size,
                Ok(false) => missing.push((digest, size)),
                Err(error) => return Err(VaultError::into(error)),
            }
        }
        Ok(missing)
    }

    /// Run `work`, which hashes or unpacks, and show how far it is. It is told
    /// to stop and then waited for when `ticket` may do nothing more.
    pub(super) async fn hash<T: Send + 'static>(
        &self,
        ticket: &Ticket,
        before: u64,
        work: impl FnOnce(&AtomicBool, &AtomicU64) -> T + Send + 'static,
    ) -> Result<T, End> {
        let shared = Arc::new((AtomicBool::new(false), AtomicU64::new(before)));
        let theirs = shared.clone();
        let mut task = spawn_blocking(move || work(&theirs.0, &theirs.1));
        let mut stopped = pin!(self.stopped(ticket));
        loop {
            let going = tokio::select! {
                biased;
                () = &mut stopped => Err(End::Stopped),
                done = &mut task => {
                    if let Err(end) = self.current(ticket) {
                        return Err(put_away(done, end).await);
                    }
                    return done.map_err(|_| VaultError::Failed.into());
                }
                () = self.season.env.sleep(PROGRESS) => self.progress(ticket, |inner| {
                    inner.sizes.checked = shared.1.load(Ordering::Relaxed);
                }),
            };
            if let Err(end) = going {
                shared.0.store(true, Ordering::Relaxed);
                let done = task.await;
                return Err(put_away(done, end).await);
            }
        }
    }

    /// Download what is `missing`. Ends with [`End::More`] before it downloads
    /// more of the archive than the player was `told`.
    async fn bring(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        vault: &Arc<OpenVault>,
        published: &Published,
        (way, missing): (&Way, &[(Sha256Digest, u64)]),
        told: u64,
    ) -> Result<(), End> {
        let place = self.place.as_ref().ok_or(Notice::Disk)?;
        let (objects, folder) = (missing.to_vec(), place.vault.clone());
        // Not `estimate`: a file may be here with the right length and wrong.
        let started: Vec<u64> = blocking(move || {
            let part = |(digest, size): &(Sha256Digest, u64)| {
                let started = folder.started(digest);
                if started <= *size {
                    started
                } else {
                    0
                }
            };
            objects.iter().map(part).collect()
        })
        .await?;
        let need = missing.iter().map(|(_, size)| size).sum::<u64>();
        let mut have = started.iter().sum::<u64>();
        let archive = published.package().map(|(_, package, _)| package.sha256);
        let archive = archive.filter(|one| missing.iter().any(|(digest, _)| digest == one));
        if let Some(archive) = archive.filter(|_| need - have > told) {
            // One that looks complete isn't the right one. Without it the next
            // look at the folder finds the same as this one.
            let vault = vault.clone();
            blocking(move || vault.forget(&archive)).await??;
            return Err(End::More);
        }
        let spare = self.step(ticket, |inner| {
            // Starting the archive again may not cost more than was said.
            let spare = if inner.asks_twice() {
                told.saturating_sub(need - have)
            } else {
                u64::MAX
            };
            let all = inner.sizes.reused + inner.sizes.need;
            inner.enter(Stage::Downloading);
            inner.sizes = Sizes {
                reused: all - need,
                need,
                have,
                checked: 0,
                check: 0,
            };
            spare
        })?;
        // For the installation too: it is part of the same promise.
        let short = self.room(Some(published), way, Some(need - have)).short;
        if short > 0 {
            return Err(End::no_space(short));
        }

        let mut tries = Tries {
            failed: 0,
            best: have,
        };
        for ((digest, size), started) in missing.iter().zip(started) {
            let others = have - started;
            let object = Object {
                ticket,
                vault,
                digest: *digest,
                size: *size,
                others,
                spare: if Some(*digest) == archive {
                    spare
                } else {
                    u64::MAX
                },
            };
            self.object(&object, paces, &mut tries).await?;
            have = others + size;
            tries = Tries {
                failed: 0,
                best: tries.best.max(have),
            };
            self.step(ticket, |inner| {
                inner.stage = Stage::Downloading;
                inner.sizes.have = have;
            })?;
        }
        Ok(())
    }

    /// Get one object, check it and give it its place.
    async fn object(
        self: &Arc<Self>,
        object: &Object<'_>,
        paces: &mut Paces,
        tries: &mut Tries,
    ) -> Result<(), End> {
        let (ticket, digest, size) = (object.ticket, object.digest, object.size);
        let vault = object.vault.clone();
        let mut partial = blocking(move || {
            let mut partial = vault.partial(&digest)?;
            if partial.len() > size {
                partial.restart()?;
            }
            Ok::<_, VaultError>(partial)
        })
        .await??;
        let mut held = None;
        // One fresh start is worth it: what was here may be damaged. After that
        // it is the server's copy.
        let mut fresh = false;
        loop {
            if partial.len() == size {
                self.step(ticket, |inner| {
                    inner.enter(Stage::Verifying);
                    inner.sizes.have = object.others + size;
                    (inner.sizes.checked, inner.sizes.check) = (0, size);
                })?;
                let (whole, found) = self
                    .hash(ticket, 0, move |stop, read| {
                        let found = partial.digest(stop, read);
                        (partial, found)
                    })
                    .await?;
                if found? == Some(digest) {
                    let vault = object.vault.clone();
                    return Ok(blocking(move || vault.keep(whole, &digest)).await??);
                }
                // Known to be wrong, so not a byte of it is of use.
                partial = self.start_over(object, whole).await?;
                if fresh {
                    return Err(Notice::Corrupt.into());
                }
                fresh = true;
            }

            let link = match held.take().filter(|held| self.works(held)) {
                Some(link) => link,
                None => self.link(object, paces, tries).await?,
            };
            let (after, got) = self.transfer(object, &link.link, partial, tries).await?;
            partial = after;
            match got {
                Got::All => held = Some(link),
                Got::StartOver if !fresh => {
                    fresh = true;
                    partial = self.start_over(object, partial).await?;
                    held = Some(link);
                }
                Got::StartOver => return Err(Notice::BadReply.into()),
                Got::Trouble(trouble, bad_link) => {
                    if !bad_link {
                        held = Some(link);
                    }
                    self.settle(ticket, tries, trouble).await?;
                }
            }
        }
    }

    async fn start_over(&self, object: &Object<'_>, mut partial: Partial) -> Result<Partial, End> {
        let lost = partial.len();
        let partial = blocking(move || partial.restart().map(|()| partial)).await??;
        if lost > object.spare {
            return Err(End::More);
        }
        self.step(object.ticket, |inner| {
            inner.enter(Stage::Downloading);
            inner.sizes.have = object.others;
        })?;
        Ok(partial)
    }

    fn works(&self, held: &Held) -> bool {
        self.now() < held.until && self.season.env.utc() < held.until_utc
    }

    /// A new link for this one object.
    async fn link(
        &self,
        object: &Object<'_>,
        paces: &mut Paces,
        tries: &mut Tries,
    ) -> Result<Held, End> {
        let ticket = object.ticket;
        loop {
            self.pace(ticket, &mut paces.links).await?;
            // Counted from before the question, so it is over here first.
            let (now, utc) = (self.now(), self.season.env.utc());
            let ask = Ask::Link(&object.digest, &ticket.session.token);
            let reply = self.or_stop(ticket, self.season.env.ask(ask)).await?;
            match wire::read_link(&reply, &object.digest, object.size) {
                Ok(offer) => {
                    let time = offer.lifetime - LINK_MARGIN.min(offer.lifetime / 2);
                    return Ok(Held {
                        link: offer.link,
                        until: now + time,
                        until_utc: utc + time,
                    });
                }
                Err(Denied::Refused) => return Err(End::Refused),
                Err(Denied::Missing) => return Err(Notice::Missing.into()),
                Err(Denied::Trouble(trouble)) => self.settle(ticket, tries, trouble).await?,
            }
        }
    }

    /// One request to the storage, from where `partial` ends.
    async fn transfer(
        self: &Arc<Self>,
        object: &Object<'_>,
        link: &Link,
        mut partial: Partial,
        tries: &mut Tries,
    ) -> Result<(Partial, Got), End> {
        let (ticket, size) = (object.ticket, object.size);
        let from = partial.len();
        let answer = self.season.env.open(link, from);
        let Ok((head, mut body)) = self.or_stop(ticket, answer).await? else {
            return Ok((partial, Got::Trouble(NO_ANSWER, false)));
        };
        match ranged_start(&head, from, size) {
            Ok(start) if start == from => {}
            // The server sent all of it instead of the rest.
            Ok(_) => partial = self.start_over(object, partial).await?,
            Err(refusal) => {
                let got = refused(refusal, from, head.retry_after)?;
                return Ok((partial, got));
            }
        }

        let mut buffer = Vec::with_capacity(PIECE);
        let mut stopped = pin!(self.stopped(ticket));
        loop {
            let before = buffer.len();
            let read = tokio::select! {
                biased;
                () = &mut stopped => {
                    // The page includes the buffered bytes in its progress.
                    // On Pause save those too, before the next worker can start.
                    if !buffer.is_empty() && self.paused(ticket) {
                        self.write(partial, buffer).await?;
                    }
                    return Err(End::Stopped);
                }
                read = body.next(&mut buffer) => read,
            };
            let have = partial.len() + buffer.len() as u64;
            if have > size {
                // Longer than what was signed. None of this piece is kept.
                let trouble = Trouble {
                    notice: Notice::BadReply,
                    wait: None,
                };
                return Ok((partial, Got::Trouble(trouble, false)));
            }
            let now = self.now();
            self.progress(ticket, |inner| {
                inner.trouble = false;
                inner.sizes.have = object.others + have;
                inner.meter.add(now, (buffer.len() - before) as u64);
            })?;
            tries.reached(object.others + have);
            let more = read == Ok(true);
            if !more || buffer.len() >= PIECE {
                (partial, buffer) = self.write(partial, buffer).await?;
            }
            if !more {
                let got = match read {
                    _ if partial.len() == size => Got::All,
                    Ok(_) | Err(RangedLost) => Got::Trouble(NO_ANSWER, false),
                };
                return Ok((partial, got));
            }
        }
    }

    async fn write(
        self: &Arc<Self>,
        mut partial: Partial,
        mut buffer: Vec<u8>,
    ) -> Result<(Partial, Vec<u8>), End> {
        let this = self.clone();
        let (partial, buffer, written) = blocking(move || {
            let written = this.season.env.append(&mut partial, &buffer);
            buffer.clear();
            (partial, buffer, written)
        })
        .await?;
        written?;
        Ok((partial, buffer))
    }

    /// Every one of `objects` is here and right. Ask once more who the player is
    /// and what is published, and only then say so. `false`: something else is
    /// published now, or a file went away, or the installation in `receipt` did
    /// for which they are.
    async fn finish(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        vault: &Arc<OpenVault>,
        published: &Arc<Published>,
        (way, receipt): (&Way, Option<&Receipt>),
        objects: &[(Sha256Digest, u64)],
    ) -> Result<bool, End> {
        self.step(ticket, |inner| inner.enter(Stage::Finishing))?;
        let latest = self.refresh(ticket, paces).await?;
        let digest = published.release.sha256;
        if latest.published.release.sha256 != digest {
            self.show(ticket, latest, Some(Notice::Changed))?;
            return Ok(false);
        }
        if let Some(receipt) = receipt {
            if let Some(notice) = latest.home.notice {
                return Err(notice.into());
            }
            let there = latest.home.installed.as_ref();
            if there.is_none_or(|there| there.receipt != *receipt) {
                let shown = self.step(ticket, |inner| inner.home.clone())?;
                let notice = latest.home.why_more(&shown);
                self.show(ticket, latest, Some(notice))?;
                return Ok(false);
            }
        }
        // Objects checked earlier may have disappeared during another transfer.
        // Do not overwrite the last good receipt when the final inventory
        // check has already found a missing or truncated file.
        let (place, all) = (self.place.as_ref().ok_or(Notice::Disk)?, objects.to_vec());
        let folder = place.vault.clone();
        let (_, present) = blocking(move || estimate(&folder, &all)).await?;
        if !present {
            self.show(ticket, latest, Some(Notice::Disk))?;
            return Ok(false);
        }
        let (folder, proof) = (vault.clone(), published.clone());
        let whole = *way == Way::Whole;
        let now = self.season.env.utc();
        let record = blocking(move || {
            folder.put_release(&digest, "json", &proof.bytes)?;
            folder.put_release(&digest, "json.minisig", proof.signatures.minisig.as_bytes())?;
            folder.put_release(&digest, "json.slhdsa", proof.signatures.slh_dsa.as_bytes())?;
            let manifest = &proof.release.manifest;
            let mut record = json!({
                "schema": 1,
                "channel": CHANNEL,
                "sequence": manifest.sequence,
                "build_id": manifest.build_id,
                "manifest_sha256": digest,
                "verified_at": now,
            });
            // Whose archive it is that was verified, if it was needed.
            if let Some((target, package, _)) = proof.package() {
                record["target"] = json!(target);
                if whole {
                    record["archive_sha256"] = json!(package.sha256);
                }
            }
            if let Some(patch) = proof.release.patch() {
                record["patch"] = json!(patch.id);
            }
            folder.prepare_verified(record.to_string().as_bytes())
        })
        .await??;
        self.commit(ticket, record, |inner| {
            inner.verified = Some(digest);
            inner.home = latest.home.clone();
            (inner.sizes.checked, inner.sizes.check) = (0, 0);
            inner.notice = None;
            // A package goes straight into unpacking. Publishing an idle state
            // here enables a second Install or folder change before we start.
            if published.package().is_none() {
                inner.enter(Stage::Verified);
            }
        })
        .await?;
        // What is still unfinished belongs to a release that was replaced. It
        // costs nothing but room if it can't be removed.
        let vault = vault.clone();
        let _ = blocking(move || vault.discard_partials()).await?;
        Ok(true)
    }

    async fn clear(self: &Arc<Self>, ticket: &Ticket) -> Result<(), End> {
        let vault = self.open_vault().await?;
        blocking(move || vault.discard_partials()).await??;
        let published = self.step(ticket, |inner| inner.release.clone())?;
        let this = self.clone();
        let (home, sizes, _) = blocking(move || this.survey(published.as_deref())).await?;
        self.step(ticket, |inner| {
            inner.sizes = sizes;
            inner.home = home;
            inner.notice = Some(Notice::Cancelled);
            inner.enter(inner.settled());
        })
    }
}

/// One object of a running download.
struct Object<'a> {
    ticket: &'a Ticket,
    vault: &'a Arc<OpenVault>,
    digest: Sha256Digest,
    size: u64,
    /// How much of all the others is here.
    others: u64,
    /// How much of this one may be downloaded twice.
    spare: u64,
}
