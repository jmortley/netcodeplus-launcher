//! UT99 tab: PG's maps and server packages in the game's normal folders.
//!
//! The signed manifest names a content index ([`ncp_host::ut99::content`]).
//! Nothing here runs on its own: no timer, no round when the launcher starts
//! and no download the player did not ask for. Two things use it:
//!
//! - The tab's check ([`check_files`]), when the tab is opened and when the
//!   player clicks Check for updates: the index, verified against the signed
//!   manifest and kept for the tree it was checked against, and a survey of
//!   the installed tree. It only reads.
//! - Update and Install ([`update_files`]), which hold the install slot for
//!   the whole step: the files the game lacks are downloaded into
//!   `<root>/downloads/content/` and placed while the game is closed; the
//!   game is looked for again right before each file or mod set goes in.
//!
//! Play places what an earlier Update downloaded but could not place (the
//! game was started meanwhile) with the index already verified, without the
//! network ([`place_before_play`]). Closing the launcher, a cancel, or a
//! change of the installed tree stops a running step at once; partial
//! downloads are kept and the next Update resumes them.
//!
//! Placing is skipped while the game runs from our install root
//! ([`game_running_in`]), as the settings changes are.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::task::{Poll, Waker};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use ncp_host::ut99::boundary::{self, Closed, GameProbe, Ownership, Refused, SlotHeld};
use ncp_host::ut99::content::{
    self, ContentError, ContentIndex, FetchError, Layout, Progress, Totals,
};
use ncp_host::ut99::owner;
use ncp_host::ut99::record::{BuildRecord, RECORD_FILE};
use ncp_host::ut99::switch::{game_dir, journal_path, keep_aside, old_dir};
use ncp_manifest::ut99::Artifact;
use ncp_manifest::Sha256Digest;
use serde::Serialize;

use super::install::InstallSlot;
use super::process::game_running_in;
use super::{metadata_client, metadata_error, state, METADATA_TIMEOUT};

/// Set when the launcher closes; stops a running step.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// The last verified index with its digest, so Play can place without the
/// network.
///
/// Kept with the tree it was checked against (its stock names are that
/// build's) and its digest; used only while that tree is installed and the
/// newest verified manifest, unexpired, still names that digest
/// ([`authorized`]).
static INDEX: Mutex<Option<(TreeKey, Sha256Digest, ContentIndex)>> = Mutex::new(None);

/// The content entry of the newest verified manifest.
static MANIFEST: Mutex<Option<Authority>> = Mutex::new(None);

/// The content entry of a verified manifest, with what bounds its use.
#[derive(Debug, Clone)]
struct Authority {
    /// The manifest's sequence: an older manifest never replaces a newer.
    sequence: u64,
    /// When the manifest expires; past it nothing is placed on its word.
    expires_at: DateTime<Utc>,
    /// The entry; `None` when the manifest names no index.
    entry: Option<Artifact>,
}

/// The download bytes of a fresh install's content ([`fresh_install_bytes`])
/// for the index with this digest. Not tied to a tree: the sizes are the
/// index's own.
static FRESH: Mutex<Option<(Sha256Digest, u64)>> = Mutex::new(None);

/// How long the tab's manifest check waits for the index when it sizes a
/// fresh install; past it the size is unknown, never an error.
const FRESH_TIMEOUT: Duration = Duration::from_secs(2);

/// Bumped whenever the installed tree changed (install, update or switch,
/// Reinstall, going back, a recovered switch): nothing worked out before
/// counts for the tree after.
static GENERATION: AtomicU64 = AtomicU64::new(0);

// ---- which tree ----------------------------------------------------------------

/// The tree a cached answer belongs to: the install root, the build record
/// of its game folder as it is on disk (every tree the launcher builds or
/// switches in has its own), and the generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TreeKey {
    root: PathBuf,
    record: Option<RecordStamp>,
    generation: u64,
}

/// The build record file of a game folder: size, time of change and, where
/// the system has one, file number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RecordStamp {
    len: u64,
    modified: Option<SystemTime>,
    id: u64,
}

/// `None` while there is no install.
type Tree = Option<TreeKey>;

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> u64 {
    0
}

/// The key of the tree at `root` now.
fn tree_key(root: &Path, generation: u64) -> TreeKey {
    let record = std::fs::metadata(game_dir(root).join(RECORD_FILE))
        .ok()
        .map(|m| RecordStamp {
            len: m.len(),
            modified: m.modified().ok(),
            id: file_id(&m),
        });
    TreeKey {
        root: root.to_path_buf(),
        record,
        generation,
    }
}

/// The key of the tree whose game folder is `game`, now.
pub(super) fn tree_of_game(game: &Path) -> TreeKey {
    tree_key(
        game.parent().unwrap_or(game),
        GENERATION.load(Ordering::Acquire),
    )
}

/// The installed tree now, as the tab's state file at `state_file` names it
/// (reads the state file and one file's metadata).
fn current_tree(state_file: &Path) -> Tree {
    let root = state::read(state_file).ok()?.install_path?;
    Some(tree_key(&root, GENERATION.load(Ordering::Acquire)))
}

/// The installed tree changed (an install, update or switch, a Reinstall,
/// going back, a recovered switch): forget the index checked against the
/// one before and stop a step still running for it. Returns the new
/// generation.
pub(super) fn tree_changed() -> u64 {
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    STEP_STOP.store(true, Ordering::SeqCst);
    *INDEX.lock().unwrap_or_else(PoisonError::into_inner) = None;
    wake_waits();
    generation
}

/// Set when the installed tree changes ([`tree_changed`]), the launcher
/// closes ([`cancel`]) or the player cancels an Update ([`stop_step`]): the
/// running step stops at once, in the middle of a download too (the partial
/// download is kept). Cleared when a step begins ([`begin_step`]).
static STEP_STOP: AtomicBool = AtomicBool::new(false);

/// Begin a step on a tree of `generation`: `false` (and the step stops)
/// when the tree changed since or the launcher closes.
fn begin_step(generation: u64) -> bool {
    STEP_STOP.store(false, Ordering::SeqCst);
    if CANCEL.load(Ordering::SeqCst) || GENERATION.load(Ordering::SeqCst) != generation {
        STEP_STOP.store(true, Ordering::SeqCst);
        return false;
    }
    true
}

/// Why a step stopped on [`STEP_STOP`]: the launcher closes or the player
/// cancelled, or its tree is no longer the installed one.
fn step_stopped(cancelled: bool) -> ContentError {
    if cancelled || CANCEL.load(Ordering::SeqCst) {
        ContentError::Cancelled
    } else {
        ContentError::TreeChanged
    }
}

/// The player cancelled the Update or Install this step belongs to: the
/// running step stops at once, a download in progress included.
pub(super) fn stop_step() {
    STEP_STOP.store(true, Ordering::SeqCst);
    wake_waits();
}

// ---- waits that end on a stop -------------------------------------------------

/// The wakers of the waits in progress ([`until_stopped`]), each under the id
/// of its wait. [`tree_changed`], [`stop_step`] and [`cancel`] wake them all.
static WAITS: Mutex<Vec<(u64, Waker)>> = Mutex::new(Vec::new());

/// The id of the next wait.
static WAIT_IDS: AtomicU64 = AtomicU64::new(0);

/// Wake every wait in progress so it looks at its stop again. Called after
/// the flags it looks at are set.
fn wake_waits() {
    let waiting = std::mem::take(&mut *WAITS.lock().unwrap_or_else(PoisonError::into_inner));
    waiting.into_iter().for_each(|(_, waker)| waker.wake());
}

/// Takes a wait's waker out of [`WAITS`] when the wait ends, however it ends.
struct WaitSlot(u64);

impl Drop for WaitSlot {
    fn drop(&mut self) {
        WAITS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(id, _)| *id != self.0);
    }
}

/// `work`'s output, or `None` as soon as `stopped` holds: looked at before
/// `work` is polled and again whenever a stop wakes the wait, so a request
/// that receives nothing more still ends at once. `work` is dropped then,
/// which ends its request.
pub(super) async fn until_stopped<T>(
    work: impl Future<Output = T>,
    stopped: impl Fn() -> bool,
) -> Option<T> {
    let slot = WaitSlot(WAIT_IDS.fetch_add(1, Ordering::Relaxed));
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|cx| {
        if stopped() {
            return Poll::Ready(None);
        }
        if let Poll::Ready(done) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(done));
        }
        {
            let mut waits = WAITS.lock().unwrap_or_else(PoisonError::into_inner);
            match waits.iter_mut().find(|(id, _)| *id == slot.0) {
                Some((_, waker)) => waker.clone_from(cx.waker()),
                None => waits.push((slot.0, cx.waker().clone())),
            }
        }
        // Looked at again once the waker is in place: a stop set before it
        // was would find nothing to wake.
        if stopped() {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    })
    .await
}

/// `work` on a tree of `generation`: it ends at once, as the step's stop
/// ([`step_stopped`]), when the launcher closes, the installed tree changes
/// or `cancelled` says so (woken by [`stop_step`]), even while a request
/// receives nothing.
async fn in_step<T>(
    work: impl Future<Output = Result<T, String>>,
    generation: u64,
    cancelled: impl Fn() -> bool,
) -> Result<T, String> {
    let stopped = || {
        cancelled()
            || CANCEL.load(Ordering::SeqCst)
            || GENERATION.load(Ordering::SeqCst) != generation
    };
    until_stopped(work, stopped)
        .await
        .unwrap_or_else(|| Err(error_text(&step_stopped(cancelled()))))
}

/// Folder of the download cache, under the install root's `downloads`.
const CACHE: &str = "downloads/content";

/// Remember the content entry of a manifest just verified (`sequence`,
/// `expires_at`). Called by [`super::fetch_verify`]. An older manifest than
/// the one kept changes nothing. An index the manifest no longer names is
/// dropped: nothing is placed from it again, before Play included.
pub(super) fn note_manifest(content: Option<&Artifact>, sequence: u64, expires_at: DateTime<Utc>) {
    {
        let mut kept = MANIFEST.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.as_ref().is_some_and(|k| k.sequence > sequence) {
            return;
        }
        *kept = Some(Authority {
            sequence,
            expires_at,
            entry: content.cloned(),
        });
    }
    let mut index = INDEX.lock().unwrap_or_else(PoisonError::into_inner);
    if index
        .as_ref()
        .is_some_and(|(_, digest, _)| content.map(|c| c.sha256) != Some(*digest))
    {
        *index = None;
    }
}

/// Whether the newest verified manifest, not expired, names the index with
/// `digest`.
pub(super) fn authorized(digest: &Sha256Digest) -> bool {
    MANIFEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|a| {
            a.expires_at > Utc::now() && a.entry.as_ref().is_some_and(|e| e.sha256 == *digest)
        })
}

/// Stop a running step: called when the launcher closes.
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
    STEP_STOP.store(true, Ordering::SeqCst);
    wake_waits();
}

// ---- texts ---------------------------------------------------------------------

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What the tab says to do after a step that did not get everything.
const TRY_AGAIN: &str = "Click Check for updates to try again.";

/// What an Update or Install says when PG's files are not all in the game
/// after it, or `None` when they are.
pub(super) fn after_update(t: &Totals) -> Option<String> {
    if t.files_missing > 0 {
        let what = if t.maps_missing == t.files_missing {
            plural(t.files_missing, "PG map", "PG maps")
        } else {
            plural(t.files_missing, "PG file", "PG files")
        };
        return Some(format!("{what} couldn't be downloaded. {TRY_AGAIN}"));
    }
    if t.files_ready > 0 {
        return Some(format!(
            "{} downloaded. {} the next time you click Play.",
            plural(t.files_ready, "PG file is", "PG files are"),
            if t.files_ready == 1 {
                "It goes into the game"
            } else {
                "They go into the game"
            }
        ));
    }
    None
}

/// What the tab says when a step stopped on `e`.
fn error_text(e: &ContentError) -> String {
    match e {
        ContentError::Cancelled => "cancelled".into(),
        ContentError::NoSpace { .. } => format!("{e} Free some space, then click Update."),
        ContentError::SwitchPending => format!("{e} {TRY_AGAIN}"),
        other => format!("Couldn't get PG's files: {other}. {TRY_AGAIN}"),
    }
}

/// What the tab says when the index could not be fetched (offline, host
/// down, no answer in time).
fn offline_text(e: ncp_net::NetError) -> String {
    let why = metadata_error(e);
    if why.ends_with(TRY_AGAIN) {
        why
    } else {
        format!("Couldn't get PG's files: {why}. {TRY_AGAIN}")
    }
}

// ---- disk ----------------------------------------------------------------------

/// The download cache folder of `root`.
fn cache_dir(root: &Path) -> PathBuf {
    CACHE.split('/').fold(root.to_path_buf(), |p, c| p.join(c))
}

fn free_space(dir: &Path) -> Option<u64> {
    ncp_host::disk::available_space(dir)
}

/// Whether a switch or going back at `root` was interrupted and is not
/// finished yet: its journal is there, or can't be looked at. Until recovery
/// finishes it, no content goes into `game` and none is taken from
/// `game.old`: recovery expects every file it carries in exactly one of the
/// two trees, and gives up when it finds one in both.
fn switch_pending(root: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(journal_path(root)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// The previous build files may be taken from: `game.old` when it is there
/// and no switch is pending ([`switch_pending`]).
fn previous_tree(root: &Path) -> Option<PathBuf> {
    let old = old_dir(root);
    (old.is_dir() && !switch_pending(root)).then_some(old)
}

/// Run `work` with the layout of `root` for the index with `digest`. Every
/// commit asks whether the newest verified manifest, unexpired, still names
/// that digest ([`authorized`]): a caller's own copy of the index, Play's
/// included, places nothing more once it is withdrawn or expired.
fn with_layout<T>(root: &Path, digest: Sha256Digest, work: impl FnOnce(Layout<'_>) -> T) -> T {
    let game = game_dir(root);
    let old = previous_tree(root);
    let cache = cache_dir(root);
    let list_current = move || authorized(&digest);
    work(Layout {
        game: &game,
        previous: old.as_deref(),
        cache: &cache,
        free_space: &free_space,
        shared_drive: content::same_volume(&game, &cache),
        list_current: &list_current,
    })
}

/// One commit of PG's files into the game at `root` ([`content::Enter`]):
/// inside the boundary (the root the launcher's, the game closed by
/// `probe`, the install slot `slot` held), `still` is asked (the same tree,
/// no switch pending), then `work` runs. `Ok(false)` while the game runs.
fn enter_with(
    root: &Path,
    slot: &dyn SlotHeld,
    probe: &dyn GameProbe,
    still: &dyn Fn() -> Result<(), ContentError>,
    work: &mut dyn FnMut(&Closed<'_>) -> Result<(), ContentError>,
) -> Result<bool, ContentError> {
    match boundary::with_closed_owned_game(root, slot, probe, Ownership::Installed, |inside| {
        still()?;
        work(inside)
    }) {
        Ok(done) => done.map(|()| true),
        Err(Refused::GameRunning) => Ok(false),
        Err(Refused::NotOurs(_)) => Err(ContentError::NotOurs),
    }
}

/// Downloads through the app's resumable downloader, from a blocking thread.
/// Stops on [`STEP_STOP`], at once also while the server sends nothing (the
/// partial download is kept).
struct NetFetch {
    client: ncp_net::Client,
}

impl content::Fetch for NetFetch {
    fn fetch(
        &mut self,
        url: &str,
        size: u64,
        part: &Path,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<(), FetchError> {
        let on_bytes = RefCell::new(on_bytes);
        let run = super::log::scope(ncp_net::download_resumable(
            &self.client,
            url,
            size,
            part,
            &STEP_STOP,
            |d, _| (on_bytes.borrow_mut())(d),
        ));
        let run = until_stopped(run, || STEP_STOP.load(Ordering::SeqCst));
        match tauri::async_runtime::block_on(run).unwrap_or(Err(ncp_net::NetError::Cancelled)) {
            Ok(()) => Ok(()),
            Err(ncp_net::NetError::Cancelled) => Err(FetchError::Cancelled),
            Err(e) => Err(FetchError::Failed(e.to_string())),
        }
    }
}

/// A fetch that starts only while the step's tree is still the installed
/// one (`current`); otherwise it stops the step ([`STEP_STOP`]).
struct WhileCurrent<F, C> {
    inner: F,
    current: C,
}

impl<F: content::Fetch, C: FnMut() -> bool> content::Fetch for WhileCurrent<F, C> {
    fn fetch(
        &mut self,
        url: &str,
        size: u64,
        part: &Path,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<(), FetchError> {
        if STEP_STOP.load(Ordering::SeqCst) || !(self.current)() {
            STEP_STOP.store(true, Ordering::SeqCst);
            return Err(FetchError::Cancelled);
        }
        self.inner.fetch(url, size, part, on_bytes)
    }
}

/// What a step started on `started` asks inside the boundary before each
/// file or mod set goes in, with `current` installed: refused for good when
/// the tree is another one, and while an interrupted switch of its root is
/// not finished ([`switch_pending`]). The boundary itself proves the tree
/// the launcher's and the game closed.
fn still_placing(started: &Tree, current: &Tree) -> Result<(), ContentError> {
    if started != current {
        return Err(ContentError::TreeChanged);
    }
    if started
        .as_ref()
        .is_some_and(|tree| switch_pending(&tree.root))
    {
        return Err(ContentError::SwitchPending);
    }
    Ok(())
}

/// The index cached for `tree` with `digest`, if any.
fn cached_index(tree: &TreeKey, digest: &Sha256Digest) -> Option<ContentIndex> {
    INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(t, d, _)| t == tree && d == digest && authorized(d))
        .map(|(_, _, i)| i.clone())
}

/// The verified index of `entry` for `tree`, downloaded (through `fetch`)
/// only when it is not cached for this tree and digest. It is checked
/// against `tree`'s build and kept only when `tree` is still the one
/// installed once it arrived (`current`); a result that comes back after a
/// switch is dropped. Errors are the tab's text.
async fn load_index<F, Fut>(
    tree: &TreeKey,
    entry: &Artifact,
    fetch: F,
    current: impl Fn() -> Tree,
) -> Result<ContentIndex, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    if let Some(index) = cached_index(tree, &entry.sha256) {
        return Ok(index);
    }
    let (entry, limit) = match content::index_download_limit(Some(entry)) {
        Ok(Some(found)) => found,
        Ok(None) => unreachable!("an entry was passed"),
        Err(e) => return Err(error_text(&e)),
    };
    let record =
        BuildRecord::load(&game_dir(&tree.root)).map_err(|_| error_text(&ContentError::NotOurs))?;
    let bytes = match fetch(entry.url.clone(), limit).await {
        Ok(bytes) => bytes,
        Err(ncp_net::NetError::ResponseTooLarge { .. }) => {
            return Err(error_text(&ContentError::IndexTooLarge { max: limit }))
        }
        Err(e) => return Err(offline_text(e)),
    };
    let index = content::verify_index(entry, &bytes, &record.files).map_err(|e| error_text(&e))?;
    let mut cached = INDEX.lock().unwrap_or_else(PoisonError::into_inner);
    // Kept only for the tree still installed and while the newest manifest
    // still names this index: a slow fetch must not bring back one a newer
    // manifest withdrew.
    if !authorized(&entry.sha256) {
        return Err(error_text(&ContentError::ListChanged));
    }
    if current().as_ref() != Some(tree) {
        return Err(error_text(&ContentError::TreeChanged));
    }
    *cached = Some((tree.clone(), entry.sha256, index.clone()));
    Ok(index)
}

/// Fetch the index over the network, the request ending after
/// [`METADATA_TIMEOUT`].
async fn fetch_index(url: String, limit: u64) -> Result<Vec<u8>, ncp_net::NetError> {
    fetch_index_within(url, limit, METADATA_TIMEOUT).await
}

/// [`fetch_index`], the request ending after `timeout`.
async fn fetch_index_within(
    url: String,
    limit: u64,
    timeout: Duration,
) -> Result<Vec<u8>, ncp_net::NetError> {
    let client = metadata_client(timeout)?;
    super::log::scope(ncp_net::fetch_bytes(&client, &url, limit)).await
}

/// What a fresh install downloads of PG's content: the zip of every file the
/// index names (each [`content::ContentFile::download`]), all of which a new
/// tree lacks. Neither the plain file sizes nor the index itself.
fn zip_bytes(index: &ContentIndex) -> u64 {
    index.files.iter().fold(0, |total: u64, file| {
        total.saturating_add(file.download.size_bytes)
    })
}

/// The bytes of [`zip_bytes`] already known for the index with `digest`,
/// from an earlier sizing or an index a check or Update verified (for any
/// tree).
fn known_fresh_bytes(digest: &Sha256Digest) -> Option<u64> {
    let sized = *FRESH.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, bytes)) = sized.filter(|(d, _)| d == digest) {
        return Some(bytes);
    }
    let bytes = INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(_, d, _)| d == digest)
        .map(|(_, _, index)| zip_bytes(index))?;
    *FRESH.lock().unwrap_or_else(PoisonError::into_inner) = Some((*digest, bytes));
    Some(bytes)
}

/// Download bytes of PG's content for a fresh install from the manifest's
/// content `entry`: `Some(0)` when the manifest names no index, `None` when
/// the size is not known. Answered from what is cached for the index's
/// digest; otherwise, only when `may_fetch`, the index is downloaded
/// (bounded by [`FRESH_TIMEOUT`]) and checked against the signed digest.
/// Every failure is `None`; nothing is retried here, the next check tries
/// again.
///
/// No installed tree is needed, so the index is checked without the stock
/// names of a build (see [`content::verify_index`]): the check of an
/// installed game checks those.
pub(super) async fn fresh_install_bytes(entry: Option<&Artifact>, may_fetch: bool) -> Option<u64> {
    fresh_install_bytes_with(entry, may_fetch, fetch_index_quick).await
}

/// [`fresh_install_bytes`] with the index downloaded through `fetch`.
async fn fresh_install_bytes_with<F, Fut>(
    entry: Option<&Artifact>,
    may_fetch: bool,
    fetch: F,
) -> Option<u64>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    let Some(entry) = entry else {
        return Some(0);
    };
    if let Some(bytes) = known_fresh_bytes(&entry.sha256) {
        return Some(bytes);
    }
    if !may_fetch {
        return None;
    }
    let (entry, limit) = match content::index_download_limit(Some(entry)) {
        Ok(found) => found?,
        Err(e) => {
            tracing::warn!(error = %e, "PG content index not sized");
            return None;
        }
    };
    let index = match fetch(entry.url.clone(), limit).await {
        Ok(bytes) => content::verify_index(entry, &bytes, &BTreeSet::new()),
        Err(e) => {
            tracing::warn!(error = %e, "PG content index not sized");
            return None;
        }
    };
    let index = index
        .inspect_err(|e| tracing::warn!(error = %e, "PG content index not sized"))
        .ok()?;
    let bytes = zip_bytes(&index);
    *FRESH.lock().unwrap_or_else(PoisonError::into_inner) = Some((entry.sha256, bytes));
    Some(bytes)
}

/// Fetch the index over the network with [`FRESH_TIMEOUT`] for the whole
/// request, so a slow host cannot hold the tab's manifest check.
async fn fetch_index_quick(url: String, limit: u64) -> Result<Vec<u8>, ncp_net::NetError> {
    let client = super::net_client(ncp_net::ClientConfig {
        request_timeout: FRESH_TIMEOUT,
        connect_timeout: FRESH_TIMEOUT,
        ..ncp_net::ClientConfig::default()
    })?;
    super::log::scope(ncp_net::fetch_bytes(&client, &url, limit)).await
}

// ---- the check -----------------------------------------------------------------

/// The most paths of differing files the check lists; past it, a count.
const DIFFER_LISTED: usize = 20;

/// What the check found about PG's files in the installed game.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99Files {
    /// Files Update brings: the ones the game lacks, downloaded or not.
    pub files: usize,
    /// Bytes Update still downloads for them.
    pub bytes: u64,
    /// Files the game holds under a PG name with other bytes (changed by
    /// the player, or damaged), which placing leaves as they are; a mod
    /// whose file is one of them is held back whole. Their paths in the
    /// game folder as Windows spells them (`Maps\CTF-Foo.unr`), at most
    /// [`DIFFER_LISTED`].
    pub differ: Vec<String>,
    /// How many more differ than [`Self::differ`] lists.
    pub differ_more: usize,
}

/// [`Ut99Files`] from where the content stands.
fn files_of(t: &Totals) -> Ut99Files {
    Ut99Files {
        files: t.files_missing.saturating_add(t.files_ready),
        bytes: t.bytes_total.saturating_sub(t.bytes_done),
        differ: t
            .other
            .iter()
            .take(DIFFER_LISTED)
            .map(|path| path.replace('/', "\\"))
            .collect(),
        differ_more: t.other.len().saturating_sub(DIFFER_LISTED),
    }
}

/// Where PG's files stand in the installed tree, for the tab's check: the
/// index the verified manifest names (`entry`; fetched only when it is not
/// kept for this tree) and a survey of the tree, read only. `Ok(None)` when
/// no game the launcher built is installed. Errors are the tab's text.
pub(super) async fn check_files(
    state_file: &Path,
    entry: Option<&Artifact>,
) -> Result<Option<Ut99Files>, String> {
    check_files_with(state_file, entry, fetch_index).await
}

/// [`check_files`] with the index downloaded through `fetch`.
async fn check_files_with<F, Fut>(
    state_file: &Path,
    entry: Option<&Artifact>,
    fetch: F,
) -> Result<Option<Ut99Files>, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    Ok(survey_with(state_file, entry, fetch)
        .await?
        .map(|t| files_of(&t)))
}

/// Where PG's files stand in the installed tree, every path included, for
/// Verify: as [`check_files`], read only. `Ok(None)` when no game the
/// launcher built is installed.
pub(super) async fn survey_files(
    state_file: &Path,
    entry: Option<&Artifact>,
) -> Result<Option<Totals>, String> {
    survey_with(state_file, entry, fetch_index).await
}

/// [`survey_files`] with the index downloaded through `fetch`.
async fn survey_with<F, Fut>(
    state_file: &Path,
    entry: Option<&Artifact>,
    fetch: F,
) -> Result<Option<Totals>, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    let Some(tree) = current_tree(state_file).filter(|t| owner::installed(&t.root).is_ok()) else {
        return Ok(None);
    };
    let Some(entry) = entry else {
        return Ok(Some(Totals::default()));
    };
    let index = in_step(
        load_index(&tree, entry, fetch, || current_tree(state_file)),
        tree.generation,
        || false,
    )
    .await?;
    let root = tree.root.clone();
    let digest = entry.sha256;
    tauri::async_runtime::spawn_blocking(move || {
        with_layout(&root, digest, |layout| content::totals(&index, layout))
    })
    .await
    .map_err(|e| format!("the check of PG's files failed to run: {e}"))?
    .map(Some)
    .map_err(|e| error_text(&e))
}

// ---- Repair --------------------------------------------------------------------

/// What the repair of PG's files did, for the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FilesRepaired {
    /// What was put in, what was not and where the player's files are, or
    /// `None` when there is nothing to say.
    pub note: Option<String>,
    /// Every file Verify named holds PG's bytes now.
    pub finished: bool,
    /// Something in the game folder changed: a file went in, or a file of
    /// the player's is in the kept folder now.
    pub changed: bool,
    /// What was put in, when `note` doesn't say so: told when a later step
    /// of the Repair stops.
    pub placed: Option<String>,
}

/// Put PG's copy in place of each file of `differ` (paths of the index, as
/// Verify found them under a PG name with other bytes) that still differs,
/// then bring every file the game lacks, as Update does. This is the one
/// place a file under a PG name gives way, and it is moved, never deleted.
/// `absent` are the paths Verify found missing: with `differ`, what has to
/// hold PG's bytes afterwards for the repair to have finished.
///
/// PG's copy is downloaded and checked first ([`content::replace_differing`];
/// a mod's file with its whole release); only once it is ready, and inside
/// the boundary (the game closed, the root the launcher's, the same tree),
/// is the player's file moved into the install's `kept` folder
/// ([`keep_aside`]) and PG's moved to its name. A failure before that
/// changes nothing in the game folder; one after it puts the player's file
/// back. The caller holds the install slot `slot` for the whole step.
///
/// Returns what was done, also when the step stopped part-way (a cancel,
/// the game started, an error) after it had changed something. Errors are
/// the tab's text, only when nothing in the game folder changed: "cancelled"
/// for a cancel, [`REPAIR_WHILE_OPEN`] while the game runs.
#[allow(clippy::too_many_arguments)]
pub(super) async fn repair_files(
    state_file: &Path,
    root: &Path,
    slot: &InstallSlot,
    entry: Option<&Artifact>,
    differ: &[String],
    absent: &[String],
    on_progress: impl FnMut(&Progress) + Send + 'static,
    cancelled: impl Fn() -> bool + Send + Sync + Copy + 'static,
) -> Result<FilesRepaired, String> {
    let client = super::net_client(ncp_net::ClientConfig::default()).map_err(offline_text)?;
    repair_files_with(
        state_file,
        root,
        (slot.share(), game_running_in),
        entry,
        (differ, absent),
        fetch_index,
        NetFetch { client },
        on_progress,
        cancelled,
    )
    .await
}

/// [`repair_files`] with the index downloaded through `fetch_list`, the
/// files through `fetch_files`, `held`: the install slot and the probe
/// asked whether the game runs from `root` right before each commit, and
/// `asked`: the differing and the missing paths Verify found. One index and
/// one blocking worker for the player's files and the missing ones.
#[allow(clippy::too_many_arguments)]
async fn repair_files_with<F, Fut, R, S, P>(
    state_file: &Path,
    root: &Path,
    held: (S, P),
    entry: Option<&Artifact>,
    asked: (&[String], &[String]),
    fetch_list: F,
    fetch_files: R,
    on_progress: impl FnMut(&Progress) + Send + 'static,
    cancelled: impl Fn() -> bool + Send + Sync + Copy + 'static,
) -> Result<FilesRepaired, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
    R: content::Fetch + Send + 'static,
    S: SlotHeld + Send + 'static,
    P: GameProbe + Send + 'static,
{
    let (differ, absent) = asked;
    let Some(tree) = current_tree(state_file).filter(|t| owner::installed(&t.root).is_ok()) else {
        return Err(error_text(&ContentError::NotOurs));
    };
    let Some(entry) = entry else {
        return Ok(FilesRepaired {
            note: None,
            finished: differ.is_empty() && absent.is_empty(),
            changed: false,
            placed: None,
        });
    };
    if !begin_step(tree.generation) || cancelled() {
        return Err(error_text(&step_stopped(cancelled())));
    }
    let index = in_step(
        load_index(&tree, entry, fetch_list, || current_tree(state_file)),
        tree.generation,
        cancelled,
    )
    .await?;
    if switch_pending(root) {
        return Err(error_text(&ContentError::SwitchPending));
    }
    let digest = entry.sha256;
    let root_p = root.to_path_buf();
    let state_p = state_file.to_path_buf();
    let requested: Vec<String> = differ.iter().chain(absent).cloned().collect();
    let differ = differ.to_vec();
    let (slot, probe) = held;
    let (replaced, end, downloaded, totals) = tauri::async_runtime::spawn_blocking(move || {
        let state_t = state_p.clone();
        let tree_t = Some(tree.clone());
        let mut fetch = WhileCurrent {
            inner: fetch_files,
            current: move || !cancelled() && current_tree(&state_t) == tree_t,
        };
        let mut progress = on_progress;
        let started = Some(tree);
        let still = || still_placing(&started, &current_tree(&state_p));
        let enter = |work: &mut dyn FnMut(&Closed<'_>) -> Result<(), ContentError>| {
            enter_with(&root_p, &slot, &probe, &still, work)
        };
        let mut keep = |inside: &Closed<'_>, relative: &str| -> Result<PathBuf, String> {
            keep_aside(inside, &[relative.to_string()])
                .map(|kept| kept.into_iter().map(|k| k.kept_at).collect::<Vec<_>>())
                .map_err(|e| e.to_string())?
                .pop()
                .ok_or_else(|| "nothing was moved".to_string())
        };
        with_layout(&root_p, digest, |layout| {
            let (replaced, end) = content::replace_differing(
                &index,
                layout,
                &enter,
                &differ,
                &mut fetch,
                &STEP_STOP,
                &mut progress,
                &mut keep,
            );
            // Then every file the game lacks, as Update brings them; after
            // a stop nothing more is fetched or placed. What went in before
            // a stop is counted all the same.
            let mut downloaded = content::Downloaded::default();
            let end = end.and_then(|()| {
                content::download_into(
                    &index,
                    layout,
                    &mut fetch,
                    &STEP_STOP,
                    &mut progress,
                    &enter,
                    &mut downloaded,
                )
            });
            super::log::content_downloaded(&downloaded);
            let totals = content::totals(&index, layout).ok();
            (replaced, end, downloaded, totals)
        })
    })
    .await
    .map_err(|e| format!("the repair of PG's files failed to run: {e}"))?;
    tracing::info!(
        replaced = replaced.replaced.len(),
        failed = replaced.failed.len(),
        stranded = replaced.stranded.len(),
        untouched = replaced.untouched.len(),
        placed = downloaded.placed.len(),
        updated = downloaded.updated.len(),
        stopped = end.is_err(),
        "UT99 repair: PG files"
    );
    let stop = end.err().map(|e| match e {
        ContentError::GameRunning => REPAIR_WHILE_OPEN.to_string(),
        ContentError::Cancelled => error_text(&step_stopped(cancelled())),
        other => error_text(&other),
    });
    let out = repair_outcome(
        &replaced,
        stop.as_deref(),
        totals.as_ref(),
        &downloaded,
        &requested,
    );
    // A stop before anything in the game changed is the step's error, as
    // before a Repair started.
    match stop {
        Some(stop) if !out.changed => Err(stop),
        _ => Ok(out),
    }
}

/// What the tab says after a Repair of PG's files that did `r` and moved
/// the files of `d` into the game, stopped with the tab's text `stop`
/// (`"cancelled"` for a cancel), leaving PG's files as `totals` says: what
/// was put in and where the player's file of it is, what was not, and what
/// to do next; whether every path of `requested` (what Verify named) holds
/// PG's bytes now; and whether anything in the game folder changed. The
/// files moved in are named whenever the Repair did not finish, whatever
/// Verify had named.
fn repair_outcome(
    r: &content::Replaced,
    stop: Option<&str>,
    totals: Option<&Totals>,
    d: &content::Downloaded,
    requested: &[String],
) -> FilesRepaired {
    let shown = |p: &str| p.replace('/', "\\");
    // What Verify named and is still not PG's: a file of the player's that
    // was not named is not a failure.
    let unresolved: Vec<&String> = match totals {
        Some(t) => requested
            .iter()
            .filter(|p| {
                let is = |list: &[String]| list.iter().any(|q| q.eq_ignore_ascii_case(p));
                is(&t.other) || is(&t.absent) || is(&t.linked) || is(&t.held)
            })
            .collect(),
        None => requested.iter().collect(),
    };
    let finished = stop.is_none()
        && r.failed.is_empty()
        && r.untouched.is_empty()
        && r.stranded.is_empty()
        && totals.is_some()
        && unresolved.is_empty();
    let mut parts = Vec::new();
    match stop {
        Some("cancelled") => parts.push("Repair was cancelled.".to_string()),
        Some(why) => parts.push(why.to_string()),
        None => {}
    }
    let told = !finished || d.incomplete();
    if told {
        parts.extend(committed_text(
            "Repair",
            stop.is_some(),
            &with_release(r, d),
        ));
    }
    for (path, at) in &r.kept {
        parts.push(format!(
            "PG's copy of {} is in the game now; your file is in {}.",
            shown(path),
            at.display()
        ));
    }
    if !r.failed.is_empty() {
        let paths: Vec<String> = r.failed.iter().map(|(p, _)| shown(p)).collect();
        parts.push(format!(
            "PG's copy of {} couldn't be put in, so your {} stayed in the game folder.",
            paths.join(", "),
            if paths.len() == 1 { "file" } else { "files" }
        ));
    }
    if !r.untouched.is_empty() {
        let paths: Vec<String> = r.untouched.iter().map(|p| shown(p)).collect();
        parts.push(format!(
            "Repair stopped before {}, so your {} still in the game folder.",
            paths.join(", "),
            if paths.len() == 1 {
                "file is"
            } else {
                "files are"
            }
        ));
    }
    for (path, at) in &r.stranded {
        parts.push(format!(
            "Your copy of {} couldn't go back after PG's copy failed to go in; it is in {}.",
            shown(path),
            at.display()
        ));
    }
    let linked = r
        .linked
        .iter()
        .chain(totals.into_iter().flat_map(|t| &t.linked))
        .fold(Vec::<&String>::new(), |mut seen, p| {
            if !seen.contains(&p) {
                seen.push(p);
            }
            seen
        });
    for path in &linked {
        parts.push(format!(
            "Repair left {} as it is: it is a link to a file somewhere else.",
            shown(path)
        ));
    }
    let missing = totals.and_then(after_update);
    let named = |p: &str| {
        r.failed.iter().any(|(q, _)| q == p)
            || r.untouched.iter().any(|q| q == p)
            || r.stranded.iter().any(|(q, _)| q == p)
            || linked.iter().any(|q| *q == p)
    };
    let unexplained: Vec<String> = unresolved
        .iter()
        .filter(|p| !named(p))
        .map(|p| shown(p))
        .collect();
    match missing {
        Some(m) => parts.push(m),
        None if stop.is_none() && !unexplained.is_empty() => parts.push(format!(
            "Repair couldn't put PG's copy of {} into the game.",
            unexplained.join(", ")
        )),
        None => {}
    }
    if !finished {
        parts.push(TRY_AGAIN_REPAIR.to_string());
    }
    let placed = if told {
        Vec::new()
    } else {
        committed_text("Repair", true, &with_release(r, d))
    };
    FilesRepaired {
        note: (!parts.is_empty()).then(|| parts.join(" ")),
        placed: (!placed.is_empty()).then(|| placed.join(" ")),
        finished,
        changed: !r.replaced.is_empty()
            || !r.stranded.is_empty()
            || !r.placed.is_empty()
            || !r.updated.is_empty()
            || !d.placed.is_empty()
            || !d.updated.is_empty(),
    }
}

/// `d` with the rest of each mod release `r` repaired (its files other
/// than the player's), each path once.
fn with_release(r: &content::Replaced, d: &content::Downloaded) -> content::Downloaded {
    let join = |first: &[String], then: &[String]| -> Vec<String> {
        first.iter().chain(then).fold(Vec::new(), |mut all, p| {
            if !all.contains(p) {
                all.push(p.clone());
            }
            all
        })
    };
    content::Downloaded {
        placed: join(&r.placed, &d.placed),
        updated: join(&r.updated, &d.updated),
        ..d.clone()
    }
}

/// The sentences naming what a step (`step`: "Repair", "Update") moved into
/// the game, `d`: PG's files put where none was, and PG's older copies
/// replaced with the new ones; `stopped` when the step stopped part-way.
/// Then the files of a mod's release it kept out because another file of
/// the release changed while it ran. None when it did neither.
pub(super) fn committed_text(step: &str, stopped: bool, d: &content::Downloaded) -> Vec<String> {
    let lead = if stopped {
        format!("Before it stopped, {step}")
    } else {
        step.to_string()
    };
    let mut parts = Vec::new();
    if !d.placed.is_empty() {
        parts.push(format!(
            "{lead} put PG's copy of {} into the game.",
            listed(&d.placed)
        ));
    }
    if !d.updated.is_empty() {
        parts.push(format!(
            "{lead} replaced PG's older copy of {} with the new one.",
            listed(&d.updated)
        ));
    }
    if !d.held_back.is_empty() {
        parts.push(format!(
            "{lead} didn't put PG's copy of {} into the game, because another file of the \
             same mod changed while it downloaded. That file was left as it is.",
            listed(&d.held_back)
        ));
    }
    parts
}

/// `paths` as Windows spells them, at most [`DIFFER_LISTED`], then a count.
fn listed(paths: &[String]) -> String {
    let names: Vec<String> = paths
        .iter()
        .take(DIFFER_LISTED)
        .map(|p| p.replace('/', "\\"))
        .collect();
    match paths.len().saturating_sub(DIFFER_LISTED) {
        0 => names.join(", "),
        more => format!("{} and {more} more", names.join(", ")),
    }
}

/// What a Repair that could not finish says to do.
const TRY_AGAIN_REPAIR: &str = "Click Verify to check again.";

/// What Repair says while the game runs.
pub(super) const REPAIR_WHILE_OPEN: &str =
    "Close Unreal Tournament first — Repair puts files into the game folder.";

// ---- Update --------------------------------------------------------------------

/// Bring PG's files into the installed game at `root` for the manifest's
/// content `entry`: the index (kept for the tree, else fetched and verified),
/// then every file the game lacks, downloaded into the cache and placed
/// while the game is closed, each file inside the boundary. The caller holds
/// the install slot `slot` for the whole step and reports `on_progress`
/// (download bytes of the whole list) on the tab's progress bar.
/// `cancelled` is the player's cancel of the Update or Install, which also
/// calls [`stop_step`].
///
/// Returns where the content stands afterwards ([`after_update`] says what
/// is still missing) or why it stopped, as the tab's text ("cancelled" for
/// a cancel), and on every outcome what the step moved into the game
/// ([`committed_text`] names it).
pub(super) async fn update_files(
    state_file: &Path,
    root: &Path,
    slot: &InstallSlot,
    entry: Option<&Artifact>,
    on_progress: impl FnMut(&Progress) + Send + 'static,
    cancelled: impl Fn() -> bool + Send + Sync + Copy + 'static,
) -> (Result<Totals, String>, content::Downloaded) {
    let client = match super::net_client(ncp_net::ClientConfig::default()) {
        Ok(client) => client,
        Err(e) => return (Err(offline_text(e)), content::Downloaded::default()),
    };
    update_files_with(
        state_file,
        root,
        (slot.share(), game_running_in),
        entry,
        fetch_index,
        NetFetch { client },
        on_progress,
        cancelled,
    )
    .await
}

/// [`update_files`] with the index downloaded through `fetch_list`, the
/// files through `fetch_files`, and `held`: the install slot and the probe
/// asked whether the game runs right before each commit.
#[allow(clippy::too_many_arguments)]
async fn update_files_with<F, Fut, S, P>(
    state_file: &Path,
    root: &Path,
    held: (S, P),
    entry: Option<&Artifact>,
    fetch_list: F,
    fetch_files: impl content::Fetch + Send + 'static,
    on_progress: impl FnMut(&Progress) + Send + 'static,
    cancelled: impl Fn() -> bool + Send + Sync + Copy + 'static,
) -> (Result<Totals, String>, content::Downloaded)
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
    S: SlotHeld + Send + 'static,
    P: GameProbe + Send + 'static,
{
    let nothing = |why: String| -> (Result<Totals, String>, content::Downloaded) {
        (Err(why), content::Downloaded::default())
    };
    let key = tree_key(root, GENERATION.load(Ordering::Acquire));
    let tree = Some(key.clone());
    if !begin_step(key.generation) || cancelled() {
        return nothing(error_text(&step_stopped(cancelled())));
    }
    if owner::installed(root).is_err() {
        return nothing(error_text(&ContentError::NotOurs));
    }
    // Checked again before each file goes in.
    if switch_pending(root) {
        return nothing(error_text(&ContentError::SwitchPending));
    }
    let Some(entry) = entry else {
        return (Ok(Totals::default()), content::Downloaded::default());
    };
    let index = match in_step(
        load_index(&key, entry, fetch_list, || current_tree(state_file)),
        key.generation,
        cancelled,
    )
    .await
    {
        Ok(index) => index,
        Err(why) => return nothing(why),
    };
    let digest = entry.sha256;
    let state_p = state_file.to_path_buf();
    let root_p = root.to_path_buf();
    let mut on_progress = on_progress;
    let (slot, probe) = held;
    tauri::async_runtime::spawn_blocking(move || {
        let state_t = state_p.clone();
        let tree_t = tree.clone();
        let mut fetch = WhileCurrent {
            inner: fetch_files,
            current: move || !cancelled() && current_tree(&state_t) == tree_t,
        };
        let still = || still_placing(&tree, &current_tree(&state_p));
        let enter = |work: &mut dyn FnMut(&Closed<'_>) -> Result<(), ContentError>| {
            enter_with(&root_p, &slot, &probe, &still, work)
        };
        let mut done = content::Downloaded::default();
        let end = with_layout(&root_p, digest, |layout| {
            content::download_into(
                &index,
                layout,
                &mut fetch,
                &STEP_STOP,
                &mut on_progress,
                &enter,
                &mut done,
            )
            .and_then(|()| content::totals(&index, layout))
        });
        super::log::content_downloaded(&done);
        let end = end.map_err(|e| match e {
            // The step's own stop: a cancel, the launcher closes or the tree
            // changed.
            ContentError::Cancelled => error_text(&step_stopped(cancelled())),
            other => error_text(&other),
        });
        (end, done)
    })
    .await
    .unwrap_or_else(|e| nothing(format!("the PG files step failed to run: {e}")))
}

/// Place what an earlier Update downloaded right before Play starts the
/// game, with the index already verified: no network. The caller holds the
/// install slot `slot`; each file goes in inside the boundary, the game
/// looked for by `probe`. Never fails the start: a problem is only logged.
/// When nothing can be waiting ([`nothing_waits`]) no file of PG's is read.
pub(super) fn place_before_play(root: &Path, slot: &dyn SlotHeld, probe: &dyn GameProbe) {
    place_before_play_with(root, slot, probe, &content::place);
}

/// How Play places PG's files: [`content::place`] outside tests.
type Placer<'a> = dyn Fn(
        &ContentIndex,
        Layout<'_>,
        &content::Enter<'_>,
        &AtomicBool,
    ) -> Result<content::Placed, ContentError>
    + 'a;

/// [`place_before_play`] with `place` doing the placing.
fn place_before_play_with(
    root: &Path,
    slot: &dyn SlotHeld,
    probe: &dyn GameProbe,
    place: &Placer<'_>,
) {
    let tree = tree_key(root, GENERATION.load(Ordering::Acquire));
    // Only an index checked against the tree installed now (compared under
    // the slot the caller holds).
    let Some((_, digest, index)) = INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .filter(|(t, d, _)| *t == tree && authorized(d))
    else {
        return;
    };
    let still = || {
        if switch_pending(root) {
            Err(ContentError::SwitchPending)
        } else {
            Ok(())
        }
    };
    let enter = |work: &mut dyn FnMut(&Closed<'_>) -> Result<(), ContentError>| {
        enter_with(root, slot, probe, &still, work)
    };
    if let Err(e) = with_layout(root, digest, |layout| {
        if nothing_waits(&index, layout) {
            return Ok(());
        }
        place(&index, layout, &enter, &CANCEL).map(|p| super::log::content_placed(&p))
    }) {
        tracing::warn!(error = %e, "PG content not placed before Play");
    }
}

/// The marks of the names [`content::place`] gives a file while it puts
/// it in, and an earlier copy a mod's update moved aside, compared in
/// lower case.
const OWN_MARKS: [&str; 2] = [".ncp-new-", ".ncp-old-"];

/// Whether [`content::place`] would find nothing to do for `index` in
/// `layout`, told from folder listings and sizes only, never from what a
/// file holds. `false` when anything could be waiting or can't be looked
/// at, and the placing then runs as it always did:
///
/// - a zip in the download cache with its full size (an Update downloaded
///   it and the game was running);
/// - a file the game lacks that the previous build holds with PG's size
///   (an Update takes it from there instead of downloading it), or a mod
///   file with earlier releases that the game has and the previous build
///   holds with PG's size (only its bytes tell an earlier copy, which the
///   placing replaces, from PG's own);
/// - a name of a file being put in or moved aside in an index folder of
///   the game (an interrupted placing, settled first);
/// - a folder of PG's files or of the previous build that is a link or
///   can't be listed.
fn nothing_waits(index: &ContentIndex, layout: Layout<'_>) -> bool {
    let mut game = Folders::default();
    let mut previous = Folders::default();
    index.files.iter().all(|file| {
        let (folder, name) = file.path.split_once('/').unwrap_or(("", &file.path));
        let name = name.to_ascii_lowercase();
        let zip = layout.cache.join(format!("{}.zip", file.download.sha256));
        if std::fs::metadata(&zip).is_ok_and(|m| m.len() == file.download.size_bytes) {
            return false;
        }
        let Some(in_game) = game.names(layout.game, folder) else {
            return false;
        };
        if in_game
            .keys()
            .any(|n| OWN_MARKS.iter().any(|m| n.contains(m)))
        {
            return false;
        }
        let in_game = in_game.contains_key(&name);
        let Some(old) = layout.previous else {
            return true;
        };
        let Some(in_old) = previous.names(old, folder) else {
            return false;
        };
        let reusable = in_old.get(&name).is_some_and(|path| {
            std::fs::symlink_metadata(path)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.len() == file.size_bytes)
        });
        !reusable || (in_game && file.replaces.is_empty())
    })
}

/// Names of one folder, in lower case, with their paths.
type Names = std::collections::HashMap<String, PathBuf>;

/// The names in the folders of one tree, each folder listed once; a folder
/// that is not there has none.
#[derive(Default)]
struct Folders {
    listed: std::collections::HashMap<String, Option<Names>>,
}

impl Folders {
    /// The names in `folder` of `tree` under any spelling of it; `None` when
    /// it is a link, not a folder, or can't be listed.
    fn names(&mut self, tree: &Path, folder: &str) -> Option<&Names> {
        self.listed
            .entry(folder.to_ascii_lowercase())
            .or_insert_with(|| list_folder(tree, folder))
            .as_ref()
    }
}

/// The names in `folder` of `tree` ([`Folders::names`]), read without
/// following a link.
fn list_folder(tree: &Path, folder: &str) -> Option<Names> {
    let top = match std::fs::read_dir(tree) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Names::new()),
        Err(_) => return None,
    };
    for entry in top {
        let entry = entry.ok()?;
        if !entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(folder)
        {
            continue;
        }
        // A link or a file under the folder's name: the placing says why.
        if !entry.file_type().ok()?.is_dir() {
            return None;
        }
        return std::fs::read_dir(entry.path())
            .ok()?
            .map(|e| {
                e.ok().map(|e| {
                    (
                        e.file_name().to_string_lossy().to_ascii_lowercase(),
                        e.path(),
                    )
                })
            })
            .collect();
    }
    Some(Names::new())
}

/// `read` with the last verified index of the tree whose game folder is
/// `game` (`None` before one is loaded for it).
pub(super) fn with_index<T>(game: &Path, read: impl FnOnce(Option<&ContentIndex>) -> T) -> T {
    let tree = tree_of_game(game);
    read(
        INDEX
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(t, d, _)| *t == tree && authorized(d))
            .map(|(_, _, i)| i),
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::time::Instant;

    use crate::ut99::stalled;

    fn totals() -> Totals {
        Totals {
            files: 103,
            maps: 61,
            files_in_game: 103,
            maps_in_game: 61,
            ..Totals::default()
        }
    }

    fn digest(b: u8) -> Sha256Digest {
        Sha256Digest::from_bytes([b; 32])
    }

    // ---- which tree ----

    fn tree_at(dir: &Path) -> PathBuf {
        let root = dir.to_path_buf();
        std::fs::create_dir_all(game_dir(&root)).unwrap();
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: digest(1),
            files: BTreeSet::new(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&game_dir(&root))
        .unwrap();
        root
    }

    fn stamp(root: &Path, secs: u64) {
        let f = std::fs::File::options()
            .write(true)
            .open(game_dir(root).join(RECORD_FILE))
            .unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn the_tree_key_changes_with_the_tree_and_the_generation() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        stamp(&root, 1_000);
        let before = tree_key(&root, 3);
        assert_eq!(
            tree_key(&root, 3),
            before,
            "an untouched tree keeps its key"
        );
        // A Reinstall or an update writes a new record.
        stamp(&root, 2_000);
        assert_ne!(tree_key(&root, 3), before);
        // Going back swaps in another folder with its own record.
        let other = tree_at(&dir.path().join("elsewhere"));
        stamp(&other, 1_000);
        assert_ne!(tree_key(&other, 3), tree_key(&root, 3));
        // The tab said the tree changed.
        assert_ne!(tree_key(&root, 4), tree_key(&root, 3));
    }

    #[test]
    fn a_tree_change_forgets_the_index_checked_against_the_old_tree() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, bytes) = tree_with_index(dir.path());
        *MANIFEST.lock().unwrap() = None;
        note_manifest(Some(&entry), 5, Utc::now() + chrono::Duration::days(30));
        let index = content::verify_index(&entry, &bytes, &BTreeSet::new()).unwrap();
        *INDEX.lock().unwrap() = Some((tree.clone(), entry.sha256, index));
        assert!(cached_index(&tree, &entry.sha256).is_some());
        // A Reinstall whose record looks the same on disk: the switch's own
        // call still drops it.
        tree_changed();
        assert!(cached_index(&tree, &entry.sha256).is_none());
        *MANIFEST.lock().unwrap() = None;
    }

    #[test]
    fn a_tree_change_stops_the_running_round_and_an_old_tree_never_begins_one() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let generation = GENERATION.load(Ordering::SeqCst);
        assert!(begin_step(generation));
        assert!(!STEP_STOP.load(Ordering::SeqCst));
        let now = tree_changed();
        // The running round's download and its next file both stop.
        assert!(STEP_STOP.load(Ordering::SeqCst));
        assert!(matches!(step_stopped(false), ContentError::TreeChanged));
        // A round taken for the tree before never starts; one for the new
        // tree does.
        assert!(!begin_step(generation));
        assert!(STEP_STOP.load(Ordering::SeqCst));
        assert!(begin_step(now));
        assert!(!STEP_STOP.load(Ordering::SeqCst));
    }

    /// Counts the files it is asked for.
    struct Counting(usize);

    impl content::Fetch for Counting {
        fn fetch(
            &mut self,
            _url: &str,
            _size: u64,
            _part: &Path,
            _on_bytes: &mut dyn FnMut(u64),
        ) -> Result<(), FetchError> {
            self.0 += 1;
            Ok(())
        }
    }

    #[test]
    fn no_file_is_fetched_once_the_rounds_tree_is_not_installed() {
        use content::Fetch as _;
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(begin_step(GENERATION.load(Ordering::SeqCst)));
        let installed = std::cell::Cell::new(true);
        let mut fetch = WhileCurrent {
            inner: Counting(0),
            current: || installed.get(),
        };
        let part = Path::new("unused.part");
        assert!(fetch
            .fetch("https://x.test/a", 1, part, &mut |_| {})
            .is_ok());
        // Replaced while the placing gate is not even asked (the game runs).
        installed.set(false);
        assert!(matches!(
            fetch.fetch("https://x.test/b", 1, part, &mut |_| {}),
            Err(FetchError::Cancelled)
        ));
        assert!(STEP_STOP.load(Ordering::SeqCst));
        // It stays stopped for the rest of the round.
        installed.set(true);
        assert!(matches!(
            fetch.fetch("https://x.test/c", 1, part, &mut |_| {}),
            Err(FetchError::Cancelled)
        ));
        assert_eq!(fetch.inner.0, 1);
    }

    /// Serialises the tests that use the module's statics, and those of
    /// other modules that change the installed tree (a recovered switch).
    pub(in crate::ut99) static GLOBALS: Mutex<()> = Mutex::new(());

    /// A stop (Cancel) ends a file download at once while its server sends
    /// nothing, before the headers and after the first bytes: the install
    /// slot the step holds is free again right away, the bytes that came
    /// stay, and the next try finishes from them.
    #[test]
    fn a_stop_ends_a_stalled_file_download_at_once_and_the_next_try_finishes() {
        use crate::ut99::install::InstallSlot;
        use content::Fetch as _;
        use stalled::BODY;
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let _turn = crate::ut99::install::slot_turn();
        for (stall, kept) in stalled::STALLS {
            let dir = tempfile::TempDir::new().unwrap();
            let part = dir.path().join("CTF-Test.unr.part");
            let (base, served) = stall();
            STEP_STOP.store(false, Ordering::SeqCst);
            let into = part.clone();
            let waiting = stalled::started(move || {
                let slot = InstallSlot::claim().unwrap();
                let mut fetch = NetFetch {
                    client: ncp_net::Client::new().unwrap(),
                };
                let done = fetch.fetch(&format!("{base}/CTF-Test.unr"), 40, &into, &mut |_| {});
                drop(slot);
                done
            });
            stalled::until_served(&served, 1, Duration::from_secs(10));
            stalled::until_len(&part, kept, Duration::from_secs(10));
            let asked = Instant::now();
            stop_step();
            let (done, _) = waiting
                .recv_timeout(Duration::from_secs(1))
                .expect("the stop did not end the download");
            assert!(asked.elapsed() < Duration::from_secs(1));
            assert!(matches!(done, Err(FetchError::Cancelled)));
            drop(InstallSlot::claim().expect("the slot is free after the stop"));
            assert_eq!(std::fs::metadata(&part).map_or(0, |m| m.len()), kept);

            STEP_STOP.store(false, Ordering::SeqCst);
            let (base, _) = stalled::resuming(kept as usize);
            let mut fetch = NetFetch {
                client: ncp_net::Client::new().unwrap(),
            };
            fetch
                .fetch(&format!("{base}/CTF-Test.unr"), 40, &part, &mut |_| {})
                .unwrap();
            assert_eq!(std::fs::read(&part).unwrap(), BODY);
        }
    }

    /// SHA-256 of `bytes`, through the downloader's own hasher.
    fn digest_of(dir: &Path, bytes: &[u8]) -> Sha256Digest {
        let path = dir.join("index.json");
        std::fs::write(&path, bytes).unwrap();
        tauri::async_runtime::block_on(ncp_net::hash_file(&path, |_, _| {})).unwrap()
    }

    /// A tree with a real build record, and an index for it with its entry.
    fn tree_with_index(dir: &Path) -> (TreeKey, Artifact, Vec<u8>) {
        let root = dir.to_path_buf();
        std::fs::create_dir_all(game_dir(&root)).unwrap();
        BuildRecord {
            tag: "v469f-rc7".into(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: digest(9),
            files: ["System/Botpack.u".to_string()].into_iter().collect(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&game_dir(&root))
        .unwrap();
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-18T09:00:00Z",
            "groups": [],
            "files": []
        }))
        .unwrap();
        let entry = Artifact {
            url: "https://launcher.test/ut99/content/index/0.json".into(),
            sha256: digest_of(dir, &bytes),
            size_bytes: bytes.len() as u64,
        };
        (tree_key(&root, 0), entry, bytes)
    }

    #[test]
    fn an_index_that_arrives_after_a_tree_change_is_dropped() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, bytes) = tree_with_index(dir.path());
        *INDEX.lock().unwrap() = None;

        // The fetch is slow; the tree is replaced while it runs.
        let changed = AtomicBool::new(false);
        let replaced = tree_key(&tree.root, 1);
        let current = || {
            Some(if changed.load(Ordering::Acquire) {
                replaced.clone()
            } else {
                tree.clone()
            })
        };
        let slow = |_url: String, _limit: u64| {
            let body = bytes.clone();
            let changed = &changed;
            async move {
                changed.store(true, Ordering::Release);
                Ok(body)
            }
        };
        let late = tauri::async_runtime::block_on(load_index(&tree, &entry, slow, current));
        let Err(stop) = late else {
            panic!("the late index is not used");
        };
        assert!(stop.starts_with("Couldn't get PG's files: "), "{stop}");
        assert!(
            INDEX.lock().unwrap().is_none(),
            "the late index is not kept"
        );
        assert!(cached_index(&tree, &entry.sha256).is_none());
        assert!(cached_index(&replaced, &entry.sha256).is_none());

        // The same fetch without a change is kept, for that tree only, while
        // the newest manifest names it.
        let future = Utc::now() + chrono::Duration::days(30);
        *MANIFEST.lock().unwrap() = None;
        note_manifest(Some(&entry), 5, future);
        let quick = |_url: String, _limit: u64| {
            let body = bytes.clone();
            async move { Ok(body) }
        };
        let kept =
            tauri::async_runtime::block_on(load_index(&tree, &entry, quick, || Some(tree.clone())));
        assert!(kept.is_ok());
        assert!(cached_index(&tree, &entry.sha256).is_some());
        assert!(cached_index(&replaced, &entry.sha256).is_none());

        // An older manifest changes nothing; a newer one without the index
        // drops it.
        note_manifest(None, 4, future);
        assert!(cached_index(&tree, &entry.sha256).is_some());
        note_manifest(None, 6, future);
        assert!(INDEX.lock().unwrap().is_none());
        assert!(!authorized(&entry.sha256));

        // An expired manifest authorises nothing.
        note_manifest(Some(&entry), 7, Utc::now() - chrono::Duration::seconds(1));
        assert!(!authorized(&entry.sha256));
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    /// Waits, at most a few seconds, until a wait is pending on a stop, or a
    /// tree change from another test (the install tests make some) already
    /// ended the round of `generation`.
    fn until_waiting(generation: u64) {
        let start = Instant::now();
        while WAITS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
            && GENERATION.load(Ordering::SeqCst) == generation
        {
            assert!(start.elapsed() < Duration::from_secs(10), "nothing waits");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_index_request_that_stops_sending_gives_up_at_the_deadline() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, _) = tree_with_index(dir.path());
        *INDEX.lock().unwrap() = None;
        let (base, served) = stalled::server();
        let deadline = Duration::from_millis(300);
        let (result, took) = stalled::within(Duration::from_secs(10), move || {
            let fetch = |_url: String, limit: u64| {
                fetch_index_within(format!("{base}/index.json"), limit, deadline)
            };
            tauri::async_runtime::block_on(load_index(&tree, &entry, fetch, || Some(tree.clone())))
        });
        let Err(stop) = result else {
            panic!("a stalled index is not used");
        };
        println!("after {took:?}: {stop}");
        assert!(took >= deadline, "gave up after {took:?}");
        assert_eq!(served.load(Ordering::SeqCst), 1);
        // No answer in time: one plain sentence, not the client's words.
        assert_eq!(stop, crate::ut99::TIMED_OUT);
        assert!(INDEX.lock().unwrap().is_none());
    }

    #[test]
    fn a_tree_change_ends_a_stalled_index_request_at_once() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, _) = tree_with_index(dir.path());
        *INDEX.lock().unwrap() = None;
        let (base, served) = stalled::server();
        let generation = GENERATION.load(Ordering::SeqCst);
        let waiting = stalled::started(move || {
            // A deadline far past the test's limits: only the tree change can
            // end this wait.
            let fetch = |_url: String, limit: u64| {
                fetch_index_within(
                    format!("{base}/index.json"),
                    limit,
                    Duration::from_secs(600),
                )
            };
            let load = load_index(&tree, &entry, fetch, || Some(tree.clone()));
            tauri::async_runtime::block_on(in_step(load, generation, || false))
        });
        stalled::until_served(&served, 1, Duration::from_secs(10));
        until_waiting(generation);
        tree_changed();
        let (result, took) = waiting
            .recv_timeout(Duration::from_secs(5))
            .expect("the wait did not end on the tree change");
        let Err(stop) = result else {
            panic!("an index for the old tree is not used");
        };
        println!("ended after {took:?}: {stop}");
        assert_eq!(stop, error_text(&ContentError::TreeChanged));
        // Nothing of the old tree's wait is left.
        assert!(WAITS.lock().unwrap().is_empty());
    }

    #[test]
    fn a_closing_launcher_ends_a_wait_that_receives_nothing() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let generation = GENERATION.load(Ordering::SeqCst);
        let waiting = stalled::started(move || {
            let nothing = std::future::pending::<Result<(), String>>();
            tauri::async_runtime::block_on(in_step(nothing, generation, || false))
        });
        until_waiting(generation);
        cancel();
        let ended = waiting.recv_timeout(Duration::from_secs(5));
        // The flags are the whole test binary's: cleared for the other tests.
        CANCEL.store(false, Ordering::SeqCst);
        STEP_STOP.store(false, Ordering::SeqCst);
        let (result, _) = ended.expect("the wait did not end on closing");
        let Err(stop) = result else {
            panic!("the wait ended without a stop");
        };
        // A tree change from another test may have ended it first.
        assert!(stop == "cancelled" || GENERATION.load(Ordering::SeqCst) != generation);
        assert!(WAITS.lock().unwrap().is_empty());
    }

    #[test]
    fn every_commit_asks_whether_the_list_is_still_approved_now() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, _) = tree_with_index(dir.path());
        let ask = || with_layout(&tree.root, entry.sha256, |l| (l.list_current)());
        let future = Utc::now() + chrono::Duration::days(30);
        *MANIFEST.lock().unwrap() = None;
        assert!(!ask(), "no verified manifest names it");
        note_manifest(Some(&entry), 5, future);
        assert!(ask());
        // Withdrawn by a newer manifest.
        note_manifest(None, 6, future);
        assert!(!ask());
        // Named again, but expired.
        note_manifest(Some(&entry), 7, Utc::now() - chrono::Duration::seconds(1));
        assert!(!ask());
        // A batch that holds its own copy of the list, as Play does: the
        // answer is the one of the moment each commit asks, not of the
        // moment the batch began.
        note_manifest(Some(&entry), 8, future);
        let answers = with_layout(&tree.root, entry.sha256, |l| {
            let first = (l.list_current)();
            note_manifest(None, 9, future);
            (first, (l.list_current)())
        });
        assert_eq!(answers, (true, false));
        // Expired between two commits: the clock passes the manifest's
        // expiry, stood for by moving the expiry behind the clock.
        note_manifest(Some(&entry), 10, future);
        let answers = with_layout(&tree.root, entry.sha256, |l| {
            let first = (l.list_current)();
            if let Some(kept) = MANIFEST.lock().unwrap().as_mut() {
                kept.expires_at = Utc::now() - chrono::Duration::seconds(1);
            }
            (first, (l.list_current)())
        });
        assert_eq!(answers, (true, false));
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    /// Whether a step started on `started` may place now, with `current`
    /// installed and the game running or not: one entry of the boundary as
    /// the steps make it ([`enter_with`]).
    fn may_place(started: &Tree, current: &Tree, running: bool) -> Result<bool, ContentError> {
        let root = started
            .as_ref()
            .map_or_else(PathBuf::new, |t| t.root.clone());
        let probe = move |_: &Path| running;
        let still = || still_placing(started, current);
        enter_with(
            &root,
            &crate::ut99::boundary_tests::Slot,
            &probe,
            &still,
            &mut |_| Ok(()),
        )
    }

    #[test]
    fn placing_stops_for_good_once_the_tree_is_another_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        stamp(&root, 1_000);
        let started = Some(tree_key(&root, 0));
        assert!(may_place(&started, &started, false).unwrap());
        assert!(!may_place(&started, &started, true).unwrap());
        // A Reinstall wrote a new record; or the tab said the tree changed.
        stamp(&root, 2_000);
        let now = Some(tree_key(&root, 0));
        for current in [
            now,
            Some(tree_key(&root, 0)).map(|t| TreeKey { generation: 5, ..t }),
            None,
        ] {
            assert!(matches!(
                may_place(&started, &current, false),
                Err(ContentError::TreeChanged)
            ));
        }
    }

    #[test]
    fn nothing_is_placed_or_taken_from_the_old_build_while_a_switch_is_pending() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        std::fs::create_dir_all(old_dir(&root)).unwrap();
        stamp(&root, 1_000);
        let started = Some(tree_key(&root, 0));
        let listed = digest(0);
        let previous =
            |root: &Path| with_layout(root, listed, |l| l.previous.map(Path::to_path_buf));
        assert!(!switch_pending(&root));
        assert_eq!(previous(&root), Some(old_dir(&root)));
        assert!(may_place(&started, &started, false).unwrap());
        // A switch stopped after the new build became `game` and before the
        // player's files were carried over from `game.old`: its journal is
        // still there. Placing a file from `game.old` now would leave it in
        // both trees, which recovery refuses to sort out.
        std::fs::write(journal_path(&root), b"{}").unwrap();
        assert!(switch_pending(&root));
        assert_eq!(previous(&root), None, "game.old is not a source");
        assert!(matches!(
            may_place(&started, &started, false),
            Err(ContentError::SwitchPending)
        ));
        // While the game runs nothing goes in either way.
        assert!(!may_place(&started, &started, true).unwrap());
        assert_eq!(
            error_text(&ContentError::SwitchPending),
            "PG maps wait until the interrupted game update is finished. Click Check for updates to try again."
        );
        // Recovery finished and removed the journal: placing goes on.
        std::fs::remove_file(journal_path(&root)).unwrap();
        assert!(may_place(&started, &started, false).unwrap());
        assert_eq!(previous(&root), Some(old_dir(&root)));
    }

    #[test]
    fn nothing_is_placed_into_a_game_the_launcher_did_not_build() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        let started = Some(tree_key(&root, 0));
        assert!(may_place(&started, &started, false).unwrap());
        // Someone else's tree in its place: no record of the launcher's.
        std::fs::write(game_dir(&root).join(RECORD_FILE), b"{}").unwrap();
        let started = Some(tree_key(&root, 0));
        for running in [false, true] {
            assert!(matches!(
                may_place(&started, &started, running),
                Err(ContentError::NotOurs)
            ));
        }
        std::fs::remove_file(game_dir(&root).join(RECORD_FILE)).unwrap();
        let started = Some(tree_key(&root, 0));
        assert!(matches!(
            may_place(&started, &started, false),
            Err(ContentError::NotOurs)
        ));
    }

    // ---- texts ----

    #[test]
    fn the_check_counts_what_update_brings() {
        assert_eq!(files_of(&totals()), Ut99Files::default());
        let mut t = totals();
        t.files_in_game = 60;
        t.files_missing = 42;
        t.files_ready = 1;
        t.bytes_total = 351 * 1024 * 1024;
        t.bytes_done = 231 * 1024 * 1024;
        t.other = vec!["Maps/CTF-Mine.unr".into()];
        let files = files_of(&t);
        assert_eq!(files.files, 43);
        assert_eq!(files.bytes, 120 * 1024 * 1024);
        assert_eq!(files.differ, vec![r"Maps\CTF-Mine.unr".to_string()]);
        assert_eq!(files.differ_more, 0);
    }

    #[test]
    fn differing_files_are_listed_up_to_the_cap_and_counted_past_it() {
        let mut t = totals();
        t.other = (0..DIFFER_LISTED + 3)
            .map(|i| format!("Maps/CTF-{i}.unr"))
            .collect();
        let files = files_of(&t);
        assert_eq!(files.differ.len(), DIFFER_LISTED);
        assert_eq!(files.differ[0], r"Maps\CTF-0.unr");
        assert_eq!(files.differ_more, 3);
    }

    #[test]
    fn an_update_says_what_is_still_missing_and_what_to_click() {
        assert_eq!(after_update(&totals()), None);
        let mut t = totals();
        t.files_in_game = 100;
        t.files_ready = 3;
        assert_eq!(
            after_update(&t).unwrap(),
            "3 PG files are downloaded. They go into the game the next time you click Play."
        );
        t.files_ready = 0;
        t.files_missing = 1;
        t.maps_missing = 1;
        assert_eq!(
            after_update(&t).unwrap(),
            "1 PG map couldn't be downloaded. Click Check for updates to try again."
        );
        t.files_missing = 3;
        assert_eq!(
            after_update(&t).unwrap(),
            "3 PG files couldn't be downloaded. Click Check for updates to try again."
        );
        assert_eq!(
            error_text(&ContentError::IndexDigestMismatch),
            "Couldn't get PG's files: the PG maps list does not match the signed manifest. Click Check for updates to try again."
        );
    }

    #[test]
    fn low_space_is_one_plain_line() {
        let e = ContentError::NoSpace {
            needed: 600 * 1024 * 1024,
            free: 100 * 1024 * 1024,
        };
        assert_eq!(
            error_text(&e),
            "Not enough free disk space for PG maps: about 600 MB needed, 100 MB free. Free some space, then click Update."
        );
    }

    // ---- the check and Update ----

    /// An installed tree at `dir/root` named by the state file `dir/state`,
    /// and an index of one map (`MAP`, not in the game) with its entry,
    /// noted as the newest verified manifest's.
    fn installed_with_map(dir: &Path) -> (PathBuf, PathBuf, Artifact, Vec<u8>) {
        let root = tree_at(&dir.join("root"));
        let state_file = dir.join("state").join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| s.install_path = Some(root.clone())).unwrap();
        let map = MAP.as_bytes();
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-18T09:00:00Z",
            "groups": [{ "id": "ctf", "label": "CTF" }],
            "files": [{
                "path": "Maps/CTF-Test.unr",
                "guid": "0123456789abcdef0123456789abcdef",
                "sha256": digest_of(dir, map).to_string(),
                "size_bytes": map.len(),
                "download": {
                    "url": "https://launcher.test/ut99/content/1.zip",
                    "sha256": digest(101).to_string(),
                    "size_bytes": 3_000_000
                },
                "groups": ["ctf"]
            }]
        }))
        .unwrap();
        let entry = Artifact {
            url: "https://launcher.test/ut99/content/index/2.json".into(),
            sha256: digest_of(dir, &bytes),
            size_bytes: bytes.len() as u64,
        };
        *MANIFEST.lock().unwrap() = None;
        note_manifest(Some(&entry), 5, Utc::now() + chrono::Duration::days(30));
        (root, state_file, entry, bytes)
    }

    /// The map's bytes.
    const MAP: &str = "a map";

    /// A list fetch that counts its calls in `n` and answers `body`.
    fn counting<'a>(
        n: &'a std::sync::atomic::AtomicUsize,
        body: &'a [u8],
    ) -> impl FnOnce(String, u64) -> std::future::Ready<Result<Vec<u8>, ncp_net::NetError>> + 'a
    {
        move |_url, _limit| {
            n.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok(body.to_vec()))
        }
    }

    /// `run` again until no tree change from another test (the install
    /// tests make some) came in while it ran: such a change stops a step and
    /// drops the kept list, as it should.
    fn steady<T>(mut run: impl FnMut() -> T) -> T {
        loop {
            let generation = GENERATION.load(Ordering::SeqCst);
            let out = run();
            if GENERATION.load(Ordering::SeqCst) == generation {
                return out;
            }
        }
    }

    #[test]
    fn the_check_fetches_the_list_once_and_reads_the_installed_tree() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (root, state_file, entry, bytes) = installed_with_map(dir.path());
        let fetched = std::sync::atomic::AtomicUsize::new(0);
        let maps = game_dir(&root).join("Maps");
        std::fs::create_dir_all(&maps).unwrap();
        let map = maps.join("CTF-Test.unr");
        let check = || {
            tauri::async_runtime::block_on(check_files_with(
                &state_file,
                Some(&entry),
                counting(&fetched, &bytes),
            ))
        };
        let (missing, placed) = steady(|| {
            fetched.store(0, Ordering::SeqCst);
            *INDEX.lock().unwrap() = None;
            let _ = std::fs::remove_file(&map);
            let missing = check();
            // The map is in the game now; the list is the one kept for the
            // tree, not fetched again.
            std::fs::write(&map, MAP).unwrap();
            (missing, check())
        });
        let missing = missing.unwrap().unwrap();
        assert_eq!((missing.files, missing.bytes), (1, 3_000_000));
        assert_eq!(placed, Ok(Some(Ut99Files::default())));
        assert_eq!(fetched.load(Ordering::SeqCst), 1);
        // The player's own bytes under the map's name: nothing to bring, but
        // not the clean answer either: the file is named.
        std::fs::write(&map, "the player's map").unwrap();
        let differs = steady(check).unwrap().unwrap();
        assert_eq!(differs.files, 0);
        assert_eq!(differs.differ, vec![r"Maps\CTF-Test.unr".to_string()]);
        assert_ne!(differs, Ut99Files::default());
        // No content in the manifest: nothing to bring. No install: no answer.
        assert_eq!(
            tauri::async_runtime::block_on(check_files_with(&state_file, None, never)),
            Ok(Some(Ut99Files::default()))
        );
        let none = dir
            .path()
            .join("none")
            .join(ncp_host::ut99::state::STATE_FILE);
        assert_eq!(
            tauri::async_runtime::block_on(check_files_with(&none, Some(&entry), never)),
            Ok(None)
        );
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    #[test]
    fn update_uses_the_kept_list_and_says_what_is_still_missing() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (root, state_file, entry, bytes) = installed_with_map(dir.path());
        let listed = std::sync::atomic::AtomicUsize::new(0);
        /// Every file download fails, as offline.
        struct Offline(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl content::Fetch for Offline {
            fn fetch(
                &mut self,
                _url: &str,
                _size: u64,
                _part: &Path,
                _on_bytes: &mut dyn FnMut(u64),
            ) -> Result<(), FetchError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(FetchError::Failed("offline".into()))
            }
        }
        let tries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let update = |cancelled: bool| {
            tauri::async_runtime::block_on(update_files_with(
                &state_file,
                &root,
                (crate::ut99::boundary_tests::Slot, |_: &Path| false),
                Some(&entry),
                counting(&listed, &bytes),
                Offline(std::sync::Arc::clone(&tries)),
                |_| {},
                move || cancelled,
            ))
            .0
        };
        // Another test's cancel (the install tests take some) also stops a
        // running step; such a stop is tried again, a few times at most.
        let stopped = error_text(&ContentError::TreeChanged);
        let after = (0..50)
            .map(|_| steady(|| update(false)))
            .find(|r| r.as_ref().err() != Some(&stopped))
            .expect("stopped by other tests every time")
            .unwrap();
        assert!(tries.load(Ordering::SeqCst) > 0);
        assert_eq!(
            after_update(&after).unwrap(),
            "1 PG map couldn't be downloaded. Click Check for updates to try again."
        );
        // A cancel taken before the step began: nothing is fetched.
        tries.store(0, Ordering::SeqCst);
        let cancelled = update(true);
        assert_eq!(cancelled, Err("cancelled".to_string()));
        assert_eq!(tries.load(Ordering::SeqCst), 0);
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    /// Hands out the same zip for every file asked for; with none, every
    /// download fails, as offline.
    struct Serves(Option<Vec<u8>>);

    impl content::Fetch for Serves {
        fn fetch(
            &mut self,
            _url: &str,
            _size: u64,
            part: &Path,
            on_bytes: &mut dyn FnMut(u64),
        ) -> Result<(), FetchError> {
            let Some(zip) = &self.0 else {
                return Err(FetchError::Failed("offline".into()));
            };
            std::fs::write(part, zip).map_err(|e| FetchError::Failed(e.to_string()))?;
            on_bytes(zip.len() as u64);
            Ok(())
        }
    }

    /// A map package of 64 bytes with the GUID 1-2-3-4, and that GUID.
    fn map_package() -> (Vec<u8>, String) {
        let mut map = vec![0x5A_u8; 64];
        map[..4].copy_from_slice(&0x9E2A_83C1_u32.to_le_bytes());
        map[4..6].copy_from_slice(&69u16.to_le_bytes());
        map[6..36].fill(0);
        for (i, w) in [1u32, 2, 3, 4].iter().enumerate() {
            map[36 + i * 4..40 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        (map, "00000001000000020000000300000004".into())
    }

    /// Repair moves the player's file under a PG name into the kept folder
    /// and places PG's bytes there; a differing file Verify did not name is
    /// left as it is.
    #[test]
    fn repair_moves_the_players_copy_to_kept_and_places_pg_s() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(&dir.path().join("root"));
        let state_file = dir
            .path()
            .join("state")
            .join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| s.install_path = Some(root.clone())).unwrap();
        let (map, guid) = map_package();
        let zip = {
            use std::io::Write as _;
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("CTF-Test.unr", opts).unwrap();
            w.write_all(&map).unwrap();
            w.finish().unwrap().into_inner()
        };
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-18T09:00:00Z",
            "groups": [{ "id": "ctf", "label": "CTF" }],
            "files": [{
                "path": "Maps/CTF-Test.unr",
                "guid": guid,
                "sha256": digest_of(dir.path(), &map).to_string(),
                "size_bytes": map.len(),
                "download": {
                    "url": "https://launcher.test/ut99/content/1.zip",
                    "sha256": digest_of(dir.path(), &zip).to_string(),
                    "size_bytes": zip.len()
                },
                "groups": ["ctf"]
            }]
        }))
        .unwrap();
        let entry = Artifact {
            url: "https://launcher.test/ut99/content/index/3.json".into(),
            sha256: digest_of(dir.path(), &bytes),
            size_bytes: bytes.len() as u64,
        };
        *MANIFEST.lock().unwrap() = None;
        note_manifest(Some(&entry), 5, Utc::now() + chrono::Duration::days(30));
        let maps = game_dir(&root).join("Maps");
        std::fs::create_dir_all(&maps).unwrap();
        let in_game = maps.join("CTF-Test.unr");
        let listed = std::sync::atomic::AtomicUsize::new(0);
        // The process probe: the game is started by hand while the list is
        // fetched when `starts_game`.
        let running = std::sync::Arc::new(AtomicBool::new(false));
        let repair = |differ: &[String], starts_game: bool, online: bool| {
            let probe = std::sync::Arc::clone(&running);
            tauri::async_runtime::block_on(repair_files_with(
                &state_file,
                &root,
                (crate::ut99::boundary_tests::Slot, move |_: &Path| {
                    probe.load(Ordering::SeqCst)
                }),
                Some(&entry),
                (differ, &[]),
                |_url: String, _limit: u64| {
                    listed.fetch_add(1, Ordering::SeqCst);
                    if starts_game {
                        running.store(true, Ordering::SeqCst);
                    }
                    std::future::ready(Ok(bytes.clone()))
                },
                Serves(online.then(|| zip.clone())),
                |_| {},
                || false,
            ))
        };

        // Verify did not name it: left alone.
        *INDEX.lock().unwrap() = None;
        std::fs::write(&in_game, b"my own map").unwrap();
        let left = steady(|| repair(&[], false, true)).unwrap();
        assert_eq!(
            left,
            FilesRepaired {
                note: None,
                finished: true,
                changed: false,
                placed: None,
            }
        );
        assert_eq!(std::fs::read(&in_game).unwrap(), b"my own map");
        assert!(!kept_dir_of(&root).exists());

        let differ = ["Maps/CTF-Test.unr".to_string()];
        // Started between the survey and the move: nothing moves.
        *INDEX.lock().unwrap() = None;
        listed.store(0, Ordering::SeqCst);
        let refused = steady(|| repair(&differ, true, true));
        assert!(listed.load(Ordering::SeqCst) >= 1, "the list was fetched");
        assert_eq!(refused.unwrap_err(), REPAIR_WHILE_OPEN);
        assert_eq!(std::fs::read(&in_game).unwrap(), b"my own map");
        assert!(!kept_dir_of(&root).exists());
        running.store(false, Ordering::SeqCst);

        // PG's copy can't be downloaded: the player's map stays playable
        // where it was, nothing goes into kept, and the tab says so.
        let cache = root.join("downloads").join("content");
        let _ = std::fs::remove_dir_all(&cache);
        let failed = steady(|| repair(&differ, false, false)).unwrap();
        assert_eq!(std::fs::read(&in_game).unwrap(), b"my own map");
        assert!(!kept_dir_of(&root).exists());
        assert_eq!(
            failed,
            FilesRepaired {
                note: Some("PG's copy of Maps\\CTF-Test.unr couldn't be put in, so your file stayed in the game folder. Click Verify to check again.".into()),
                finished: false,
                changed: false,
                placed: None,
            }
        );

        // Online again: moved and placed.
        let done = steady(|| repair(&differ, false, true)).unwrap();
        assert_eq!(std::fs::read(&in_game).unwrap(), map);
        let kept = kept_dir_of(&root)
            .join("v469f-rc7-1")
            .join("Maps")
            .join("CTF-Test.unr");
        assert_eq!(std::fs::read(&kept).unwrap(), b"my own map");
        assert_eq!(
            done,
            FilesRepaired {
                note: Some(format!(
                    "PG's copy of Maps\\CTF-Test.unr is in the game now; your file is in {}.",
                    kept.display()
                )),
                finished: true,
                changed: true,
                placed: None,
            }
        );
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    /// A cancel on the second of two maps after the first was replaced: the
    /// tab says what went in, where the player's file of it is, which file
    /// was not tried, and never that nothing changed; it is not a success.
    #[test]
    fn a_repair_cancelled_part_way_says_what_changed_and_what_did_not() {
        let asked = ["Maps/CTF-A.unr".to_string(), "Maps/CTF-B.unr".to_string()];
        let r = content::Replaced {
            replaced: vec!["Maps/CTF-A.unr".into()],
            kept: vec![(
                "Maps/CTF-A.unr".into(),
                PathBuf::from("/kept/Maps/CTF-A.unr"),
            )],
            untouched: vec!["Maps/CTF-B.unr".into()],
            ..content::Replaced::default()
        };
        let left = Totals {
            other: vec!["Maps/CTF-B.unr".into()],
            ..Totals::default()
        };
        let out = repair_outcome(&r, Some("cancelled"), Some(&left), &nothing(), &asked);
        assert!(!out.finished);
        assert!(out.changed);
        assert_eq!(
            out.note.as_deref(),
            Some(
                "Repair was cancelled. PG's copy of Maps\\CTF-A.unr is in the game now; your file is in /kept/Maps/CTF-A.unr. Repair stopped before Maps\\CTF-B.unr, so your file is still in the game folder. Click Verify to check again."
            )
        );
        // Everything in, nothing left: a success, the kept file named. A
        // file of the player's Verify did not name is not a failure.
        let all = content::Replaced {
            untouched: vec![],
            ..r
        };
        let mine = Totals {
            other: vec!["Maps/CTF-Mine.unr".into()],
            ..Totals::default()
        };
        let out = repair_outcome(&all, None, Some(&mine), &nothing(), &asked[..1]);
        assert!(out.finished);
        // A missing file that could not be downloaded is not a success.
        let short = Totals {
            files_missing: 1,
            absent: vec!["Maps/CTF-B.unr".into()],
            ..Totals::default()
        };
        assert!(!repair_outcome(&all, None, Some(&short), &nothing(), &asked).finished);
    }

    /// A Repair that moved nothing.
    fn nothing() -> content::Downloaded {
        content::Downloaded::default()
    }

    /// What a Repair moved in: `placed` where no file was, `updated` over
    /// PG's older copies, and `failed` downloads.
    fn moved(placed: &[&str], updated: &[&str], failed: &[&str]) -> content::Downloaded {
        let paths = |p: &[&str]| p.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        content::Downloaded {
            placed: paths(placed),
            updated: paths(updated),
            failed: failed
                .iter()
                .map(|p| ((*p).to_string(), "404".to_string()))
                .collect(),
            ..content::Downloaded::default()
        }
    }

    /// A finished Repair of PG's files says nothing about the files it put
    /// in, but keeps the sentence for a later step that stops; when its own
    /// note names them already, there is nothing to keep.
    #[test]
    fn a_finished_repair_keeps_what_it_put_in_for_a_later_stop() {
        let asked = ["Maps/CTF-New.unr".to_string()];
        let out = repair_outcome(
            &content::Replaced::default(),
            None,
            Some(&Totals::default()),
            &moved(&["Maps/CTF-New.unr"], &[], &[]),
            &asked,
        );
        assert!(out.finished);
        assert_eq!(out.note, None);
        assert_eq!(
            out.placed.as_deref(),
            Some("Before it stopped, Repair put PG's copy of Maps\\CTF-New.unr into the game.")
        );
        let out = repair_outcome(
            &content::Replaced::default(),
            Some("cancelled"),
            None,
            &moved(&["Maps/CTF-New.unr"], &[], &[]),
            &asked,
        );
        assert!(out.note.is_some_and(|n| n.contains("CTF-New")));
        assert_eq!(out.placed, None);
    }

    /// Cancelled on the second of two missing maps after the first went in:
    /// the first is named in the result and the step changed the game
    /// folder. A cancel that moved nothing changed nothing.
    #[test]
    fn a_cancel_after_one_missing_map_went_in_keeps_it_in_the_result() {
        let asked = ["Maps/CTF-A.unr".to_string(), "Maps/CTF-B.unr".to_string()];
        let left = Totals {
            files_missing: 1,
            maps_missing: 1,
            absent: vec!["Maps/CTF-B.unr".into()],
            ..Totals::default()
        };
        let out = repair_outcome(
            &content::Replaced::default(),
            Some("cancelled"),
            Some(&left),
            &moved(&["Maps/CTF-A.unr"], &[], &[]),
            &asked,
        );
        assert!(out.changed && !out.finished);
        assert_eq!(
            out.note.as_deref(),
            Some("Repair was cancelled. Before it stopped, Repair put PG's copy of Maps\\CTF-A.unr into the game. 1 PG map couldn't be downloaded. Click Check for updates to try again. Click Verify to check again.")
        );
        let both = Totals {
            files_missing: 2,
            maps_missing: 2,
            absent: asked.to_vec(),
            ..Totals::default()
        };
        let out = repair_outcome(
            &content::Replaced::default(),
            Some("cancelled"),
            Some(&both),
            &nothing(),
            &asked,
        );
        assert!(!out.changed);
        assert!(!out.note.unwrap().contains("put PG's copy"));
    }

    /// One map went in and the other failed every download try: no stop,
    /// but not finished, and the map that went in is named, also when
    /// Verify named only the other one.
    #[test]
    fn a_map_in_beside_one_that_failed_every_try_is_named() {
        let left = Totals {
            files_missing: 1,
            maps_missing: 1,
            absent: vec!["Maps/CTF-B.unr".into()],
            ..Totals::default()
        };
        let done = moved(&["Maps/CTF-A.unr"], &[], &["Maps/CTF-B.unr"]);
        for asked in [
            vec!["Maps/CTF-A.unr".to_string(), "Maps/CTF-B.unr".to_string()],
            vec!["Maps/CTF-B.unr".to_string()],
            vec![],
        ] {
            let out = repair_outcome(
                &content::Replaced::default(),
                None,
                Some(&left),
                &done,
                &asked,
            );
            assert!(out.changed, "{asked:?}");
            let note = out.note.unwrap();
            assert!(
                note.starts_with("Repair put PG's copy of Maps\\CTF-A.unr into the game. "),
                "{note}"
            );
        }
    }

    /// A mod's file whose older copy of PG's was replaced is said to be
    /// replaced, never to have been missing.
    #[test]
    fn an_updated_trainer_file_is_never_called_missing() {
        let asked = ["Maps/DM-AimRange.unr".to_string()];
        let left = Totals {
            other: vec!["Maps/CTF-Mine.unr".into()],
            ..Totals::default()
        };
        let out = repair_outcome(
            &content::Replaced::default(),
            Some("cancelled"),
            Some(&left),
            &moved(&["Maps/DM-AimRange.unr"], &["System/AimTrainer.u"], &[]),
            &asked,
        );
        assert_eq!(
            out.note.as_deref(),
            Some("Repair was cancelled. Before it stopped, Repair put PG's copy of Maps\\DM-AimRange.unr into the game. Before it stopped, Repair replaced PG's older copy of System\\AimTrainer.u with the new one. Click Verify to check again.")
        );
    }

    /// A Repair of the player's trainer file put the trainer's missing map
    /// in with the release, then an unrelated download was cancelled: the
    /// map that went in is named once, beside the player's kept file.
    #[test]
    fn a_repaired_release_s_other_files_are_named_once_after_a_cancel() {
        let asked = [
            "System/AimTrainerMoves.ini".to_string(),
            "Maps/DM-AimRange.unr".to_string(),
            "Maps/CTF-B.unr".to_string(),
        ];
        let r = content::Replaced {
            replaced: vec!["System/AimTrainerMoves.ini".into()],
            kept: vec![(
                "System/AimTrainerMoves.ini".into(),
                PathBuf::from("/kept/System/AimTrainerMoves.ini"),
            )],
            placed: vec!["Maps/DM-AimRange.unr".into()],
            ..content::Replaced::default()
        };
        let left = Totals {
            files_missing: 1,
            maps_missing: 1,
            absent: vec!["Maps/CTF-B.unr".into()],
            ..Totals::default()
        };
        // The round itself names the map again: still once.
        let out = repair_outcome(
            &r,
            Some("cancelled"),
            Some(&left),
            &moved(&["Maps/DM-AimRange.unr"], &[], &[]),
            &asked,
        );
        assert!(out.changed && !out.finished);
        assert_eq!(
            out.note.as_deref(),
            Some("Repair was cancelled. Before it stopped, Repair put PG's copy of Maps\\DM-AimRange.unr into the game. PG's copy of System\\AimTrainerMoves.ini is in the game now; your file is in /kept/System/AimTrainerMoves.ini. 1 PG map couldn't be downloaded. Click Check for updates to try again. Click Verify to check again.")
        );
        let out = repair_outcome(&r, Some("cancelled"), Some(&left), &nothing(), &asked);
        assert_eq!(out.note.unwrap().matches("DM-AimRange").count(), 1);
    }

    /// A mod's release kept out this round because another of its files
    /// changed while it downloaded is said, never a quiet success.
    #[test]
    fn a_release_held_back_this_round_is_said() {
        let d = content::Downloaded {
            held_back: vec!["Maps/DM-AimRange.unr".into()],
            ..content::Downloaded::default()
        };
        assert_eq!(
            committed_text("Update", false, &d),
            ["Update didn't put PG's copy of Maps\\DM-AimRange.unr into the game, because another file of the same mod changed while it downloaded. That file was left as it is."]
        );
        let out = repair_outcome(
            &content::Replaced::default(),
            None,
            Some(&Totals::default()),
            &d,
            &[],
        );
        assert!(out
            .note
            .unwrap()
            .contains("didn't put PG's copy of Maps\\DM-AimRange.unr"));
    }

    /// What an Update moved in is named apart from why it stopped.
    #[test]
    fn the_files_an_update_moved_in_are_named_apart_from_why_it_stopped() {
        let done = moved(&["Maps/CTF-A.unr"], &["System/AimTrainer.u"], &[]);
        assert_eq!(
            committed_text("Update", true, &done),
            [
                "Before it stopped, Update put PG's copy of Maps\\CTF-A.unr into the game.",
                "Before it stopped, Update replaced PG's older copy of System\\AimTrainer.u with the new one.",
            ]
        );
        assert!(committed_text("Update", true, &nothing()).is_empty());
    }

    /// Set by a test download to stop its Update as the player's cancel
    /// does.
    static STOP_UPDATE: AtomicBool = AtomicBool::new(false);

    /// A zip holding `bytes` under `name`.
    fn stored_zip(name: &str, bytes: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        w.start_file(name, opts).unwrap();
        w.write_all(bytes).unwrap();
        w.finish().unwrap().into_inner()
    }

    /// An installed tree the launcher built and the newest verified
    /// manifest's index of two maps the game lacks, `Maps/CTF-A.unr` and
    /// `Maps/CTF-B.unr`: the root, the state file, the index entry and its
    /// bytes, each map's download URL with its zip, and the map's bytes.
    #[allow(clippy::type_complexity)]
    fn two_maps(
        dir: &Path,
    ) -> (
        PathBuf,
        PathBuf,
        Artifact,
        Vec<u8>,
        Vec<(String, Vec<u8>)>,
        Vec<u8>,
    ) {
        let root = tree_at(&dir.join("root"));
        let state_file = dir.join("state").join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| s.install_path = Some(root.clone())).unwrap();
        let (map, guid) = map_package();
        let zips: Vec<(String, Vec<u8>)> = ["CTF-A", "CTF-B"]
            .iter()
            .map(|name| {
                (
                    format!("https://launcher.test/ut99/content/{name}.zip"),
                    stored_zip(&format!("{name}.unr"), &map),
                )
            })
            .collect();
        let file = |name: &str, (url, zip): &(String, Vec<u8>)| {
            serde_json::json!({
                "path": format!("Maps/{name}.unr"),
                "guid": guid,
                "sha256": digest_of(dir, &map).to_string(),
                "size_bytes": map.len(),
                "download": {
                    "url": url,
                    "sha256": digest_of(dir, zip).to_string(),
                    "size_bytes": zip.len()
                },
                "groups": ["ctf"]
            })
        };
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-18T09:00:00Z",
            "groups": [{ "id": "ctf", "label": "CTF" }],
            "files": [file("CTF-A", &zips[0]), file("CTF-B", &zips[1])]
        }))
        .unwrap();
        let entry = Artifact {
            url: "https://launcher.test/ut99/content/index/4.json".into(),
            sha256: digest_of(dir, &bytes),
            size_bytes: bytes.len() as u64,
        };
        *MANIFEST.lock().unwrap() = None;
        note_manifest(Some(&entry), 5, Utc::now() + chrono::Duration::days(30));
        (root, state_file, entry, bytes, zips, map)
    }

    /// Serves each URL its zip; `act` runs first with the URL and the game
    /// folder, and may end that download with an error.
    struct ByUrl<A> {
        zips: Vec<(String, Vec<u8>)>,
        game: PathBuf,
        act: A,
    }

    impl<A: FnMut(&str, &Path) -> Option<FetchError>> content::Fetch for ByUrl<A> {
        fn fetch(
            &mut self,
            url: &str,
            _size: u64,
            part: &Path,
            on_bytes: &mut dyn FnMut(u64),
        ) -> Result<(), FetchError> {
            if let Some(e) = (self.act)(url, &self.game) {
                return Err(e);
            }
            let (_, zip) = self.zips.iter().find(|(u, _)| u == url).unwrap();
            std::fs::write(part, zip).map_err(|e| FetchError::Failed(e.to_string()))?;
            on_bytes(zip.len() as u64);
            Ok(())
        }
    }

    /// An Update of [`two_maps`] whose downloads do `act`, from an empty
    /// cache and a game without the maps, again until no other test's tree
    /// change came in ([`steady`]). Returns its result, what it moved in,
    /// the bytes at `Maps/CTF-A.unr` afterwards and the map's bytes.
    fn update_two_maps(
        act: impl FnMut(&str, &Path) -> Option<FetchError> + Clone + Send + 'static,
    ) -> (
        Result<Totals, String>,
        content::Downloaded,
        Vec<u8>,
        Vec<u8>,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let (root, state_file, entry, bytes, zips, map) = two_maps(dir.path());
        let game = game_dir(&root);
        let (end, done) = steady(|| {
            *INDEX.lock().unwrap() = None;
            STOP_UPDATE.store(false, Ordering::SeqCst);
            let _ = std::fs::remove_dir_all(game.join("Maps"));
            let _ = std::fs::remove_dir_all(root.join("downloads"));
            tauri::async_runtime::block_on(update_files_with(
                &state_file,
                &root,
                (crate::ut99::boundary_tests::Slot, |_: &Path| false),
                Some(&entry),
                |_url: String, _limit: u64| std::future::ready(Ok(bytes.clone())),
                ByUrl {
                    zips: zips.clone(),
                    game: game.clone(),
                    act: act.clone(),
                },
                |_| {},
                || STOP_UPDATE.load(Ordering::SeqCst),
            ))
        });
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
        // Read before the temporary folder goes with `dir`.
        let a = std::fs::read(game.join("Maps").join("CTF-A.unr")).unwrap_or_default();
        drop(dir);
        (end, done, a, map)
    }

    /// Map A goes in, then the player cancels during B: the result says
    /// cancelled and still names A, which is in the game.
    #[test]
    fn an_update_cancelled_after_one_map_still_names_it() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let (end, done, a, map) = update_two_maps(|url, _| {
            url.ends_with("CTF-B.zip").then(|| {
                STOP_UPDATE.store(true, Ordering::SeqCst);
                FetchError::Cancelled
            })
        });
        assert_eq!(end, Err("cancelled".to_string()));
        assert_eq!(done.placed, ["Maps/CTF-A.unr"]);
        assert_eq!(a, map);
    }

    /// Map A goes in and B fails every download try: the step ends, says
    /// what is missing, and names A; B's failure is in the result.
    #[test]
    fn an_update_whose_second_map_fails_every_try_still_names_the_first() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let (end, done, a, map) = update_two_maps(|url, _| {
            url.ends_with("CTF-B.zip")
                .then(|| FetchError::Failed("offline".into()))
        });
        let totals = end.unwrap();
        assert_eq!(totals.absent, ["Maps/CTF-B.unr"]);
        assert_eq!(done.placed, ["Maps/CTF-A.unr"]);
        assert_eq!(done.failed.len(), 1);
        assert_eq!(done.failed[0].0, "Maps/CTF-B.unr");
        assert_eq!(a, map);
        assert_eq!(
            committed_text("Update", false, &done),
            ["Update put PG's copy of Maps\\CTF-A.unr into the game."]
        );
    }

    /// The player puts map A in while it downloads: A is not among the
    /// files the Update moved in, and the player's file stays.
    #[test]
    fn a_map_the_player_puts_in_during_an_update_is_not_named() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let (end, done, a, _) = update_two_maps(|url, game| {
            if url.ends_with("CTF-A.zip") {
                let maps = game.join("Maps");
                std::fs::create_dir_all(&maps).unwrap();
                std::fs::write(maps.join("CTF-A.unr"), b"the player's map").unwrap();
            }
            None
        });
        end.unwrap();
        assert_eq!(done.placed, ["Maps/CTF-B.unr"]);
        assert_eq!(a, b"the player's map");
    }

    /// More files than the tab lists are counted past the list.
    #[test]
    fn many_files_moved_in_are_listed_up_to_the_cap() {
        let paths: Vec<String> = (0..DIFFER_LISTED + 3)
            .map(|k| format!("Maps/CTF-{k}.unr"))
            .collect();
        let text = listed(&paths);
        assert!(text.ends_with(" and 3 more"), "{text}");
        assert!(text.starts_with("Maps\\CTF-0.unr, "), "{text}");
    }

    /// Nothing went in and one file failed: not finished, and nothing in
    /// the game folder changed.
    #[test]
    fn a_failure_with_nothing_placed_changed_nothing() {
        let asked = ["Maps/CTF-A.unr".to_string()];
        let r = content::Replaced {
            failed: vec![("Maps/CTF-A.unr".into(), "offline".into())],
            ..content::Replaced::default()
        };
        let left = Totals {
            other: vec!["Maps/CTF-A.unr".into()],
            ..Totals::default()
        };
        let out = repair_outcome(&r, None, Some(&left), &nothing(), &asked);
        assert!(!out.finished && !out.changed);
    }

    /// PG's copy failed to go in and the player's file could not go back:
    /// the game folder changed, the file is named in the kept folder, and
    /// nothing claims PG's copy went in. A later Verify finds the name
    /// missing, which the next Repair downloads.
    #[test]
    fn a_stranded_file_is_named_and_never_called_replaced() {
        let asked = ["Maps/CTF-A.unr".to_string()];
        let r = content::Replaced {
            stranded: vec![(
                "Maps/CTF-A.unr".into(),
                PathBuf::from("/kept/Maps/CTF-A.unr"),
            )],
            ..content::Replaced::default()
        };
        let left = Totals {
            files_missing: 1,
            maps_missing: 1,
            absent: vec!["Maps/CTF-A.unr".into()],
            ..Totals::default()
        };
        let out = repair_outcome(&r, None, Some(&left), &nothing(), &asked);
        assert!(out.changed && !out.finished);
        let note = out.note.unwrap();
        assert!(note.contains("Your copy of Maps\\CTF-A.unr couldn't go back after PG's copy failed to go in; it is in /kept/Maps/CTF-A.unr."), "{note}");
        assert!(!note.contains("is in the game now"), "{note}");
    }

    /// A missing trainer file held back with its mod (another of its files
    /// is the player's) is not in the game: not a success.
    #[test]
    fn a_held_missing_file_verify_named_is_not_a_success() {
        let asked = ["System/AimTrainer.int".to_string()];
        let held = Totals {
            other: vec!["System/AimTrainerMoves.ini".into()],
            absent: vec!["System/AimTrainer.int".into()],
            ..Totals::default()
        };
        let out = repair_outcome(
            &content::Replaced::default(),
            None,
            Some(&held),
            &nothing(),
            &asked,
        );
        assert!(!out.finished);
        assert_eq!(
            out.note.as_deref(),
            Some("Repair couldn't put PG's copy of System\\AimTrainer.int into the game. Click Verify to check again.")
        );
    }

    fn kept_dir_of(root: &Path) -> PathBuf {
        ncp_host::ut99::switch::kept_dir(root)
    }

    // ---- sizing a fresh install ----

    /// An index of one map and one add-on, its entry, and its bytes. Plain
    /// sizes, zip sizes and the index's own size all differ.
    fn sized_index(dir: &Path) -> (Artifact, Vec<u8>) {
        let file = |path: &str, plain: u64, zip: u64, n: u8| {
            serde_json::json!({
                "path": path,
                "guid": "0123456789abcdef0123456789abcdef",
                "sha256": digest(n).to_string(),
                "size_bytes": plain,
                "download": {
                    "url": format!("https://launcher.test/ut99/content/{n}.zip"),
                    "sha256": digest(n + 100).to_string(),
                    "size_bytes": zip
                },
                "groups": ["ctf"]
            })
        };
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-18T09:00:00Z",
            "groups": [{ "id": "ctf", "label": "CTF" }],
            "files": [
                file("Maps/CTF-Test.unr", 9_000_000, 3_000_000, 1),
                // A package named like a stock file of some build: sizing
                // has no tree to check it against, so it still counts.
                file("System/Botpack.u", 2_000_000, 700_000, 2)
            ]
        }))
        .unwrap();
        let entry = Artifact {
            url: "https://launcher.test/ut99/content/index/1.json".into(),
            sha256: digest_of(dir, &bytes),
            size_bytes: bytes.len() as u64,
        };
        (entry, bytes)
    }

    fn clear_sizes() {
        *FRESH.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    fn never(_url: String, _limit: u64) -> std::future::Ready<Result<Vec<u8>, ncp_net::NetError>> {
        panic!("no fetch expected")
    }

    #[test]
    fn fresh_content_is_the_zips_of_every_file_fetched_once() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, bytes) = sized_index(dir.path());
        let limit_seen = Mutex::new(0);
        let fetch = |_url: String, limit: u64| {
            *limit_seen.lock().unwrap() = limit;
            let body = bytes.clone();
            async move { Ok(body) }
        };
        let sized =
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, fetch));
        assert_eq!(
            sized,
            Some(3_700_000),
            "zip sizes, not plain or index sizes"
        );
        assert_eq!(*limit_seen.lock().unwrap(), entry.size_bytes);
        // Known now: no second fetch, even where fetching is not allowed.
        for may_fetch in [true, false] {
            assert_eq!(
                tauri::async_runtime::block_on(fresh_install_bytes_with(
                    Some(&entry),
                    may_fetch,
                    never
                )),
                Some(3_700_000)
            );
        }
        // Another index is not answered from it.
        let other = Artifact {
            sha256: digest(7),
            ..entry
        };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&other), false, never)),
            None
        );
        clear_sizes();
    }

    #[test]
    fn fresh_content_without_an_index_is_zero_and_unknown_without_a_fetch() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, _) = sized_index(dir.path());
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(None, true, never)),
            Some(0)
        );
        // An installed tab's refresh: nothing cached, nothing fetched.
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), false, never)),
            None
        );
    }

    #[test]
    fn fresh_content_is_unknown_when_the_index_fails_and_is_tried_again() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, bytes) = sized_index(dir.path());
        let offline = |_url: String, _limit: u64| async { Err(ncp_net::NetError::Cancelled) };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, offline)),
            None
        );
        // Bytes that are not the signed index.
        let mut tampered = bytes.clone();
        let last = tampered.len() - 2;
        tampered[last] = b' ';
        let wrong = |_url: String, _limit: u64| async move { Ok(tampered) };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, wrong)),
            None
        );
        // An entry over the index cap is never fetched.
        let huge = Artifact {
            size_bytes: content::MAX_INDEX_BYTES + 1,
            ..entry.clone()
        };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&huge), true, never)),
            None
        );
        // No failure is remembered: the next check fetches again.
        assert!(FRESH.lock().unwrap().is_none());
        let good = |_url: String, _limit: u64| async move { Ok(bytes) };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, good)),
            Some(3_700_000)
        );
        clear_sizes();
    }

    #[test]
    fn fresh_content_reuses_the_index_a_round_verified() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, bytes) = sized_index(dir.path());
        let index = content::verify_index(&entry, &bytes, &BTreeSet::new()).unwrap();
        *INDEX.lock().unwrap() = Some((tree_key(dir.path(), 3), entry.sha256, index));
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), false, never)),
            Some(3_700_000)
        );
        clear_sizes();
    }

    // ---- Play places only what waits ----

    /// A file of ours beside `name`: `<name><mark>` and 16 letters, as
    /// placing names it.
    fn own_name(name: &str, mark: &str) -> String {
        format!("{name}{mark}a1B2c3D4e5F6g7H8")
    }

    /// Play's placing in [`two_maps`] after `prepare` set up the root (with
    /// the zips and the map's bytes): how often the placing ran, and the
    /// game's `Maps` folder afterwards (name, bytes), sorted.
    fn play_two_maps(
        prepare: impl Fn(&Path, &[(String, Vec<u8>)], &[u8]),
    ) -> (usize, Vec<(String, Vec<u8>)>) {
        let dir = tempfile::TempDir::new().unwrap();
        let (root, _state, entry, bytes, zips, map) = two_maps(dir.path());
        let maps = game_dir(&root).join("Maps");
        let index = content::verify_index(&entry, &bytes, &BTreeSet::new()).unwrap();
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let counted = |index: &ContentIndex,
                       layout: Layout<'_>,
                       enter: &content::Enter<'_>,
                       cancel: &AtomicBool| {
            runs.fetch_add(1, Ordering::SeqCst);
            content::place(index, layout, enter, cancel)
        };
        steady(|| {
            runs.store(0, Ordering::SeqCst);
            let _ = std::fs::remove_dir_all(&maps);
            let _ = std::fs::remove_dir_all(old_dir(&root));
            let _ = std::fs::remove_dir_all(root.join("downloads"));
            std::fs::create_dir_all(&maps).unwrap();
            prepare(&root, &zips, &map);
            *INDEX.lock().unwrap() = Some((
                tree_key(&root, GENERATION.load(Ordering::SeqCst)),
                entry.sha256,
                index.clone(),
            ));
            place_before_play_with(
                &root,
                &crate::ut99::boundary_tests::Slot,
                &|_: &Path| false,
                &counted,
            );
        });
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
        let mut left: Vec<(String, Vec<u8>)> = std::fs::read_dir(&maps)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        left.sort();
        (runs.load(Ordering::SeqCst), left)
    }

    /// Both maps in the game as PG's.
    fn both_in(root: &Path, map: &[u8]) {
        let maps = game_dir(root).join("Maps");
        std::fs::write(maps.join("CTF-A.unr"), map).unwrap();
        std::fs::write(maps.join("CTF-B.unr"), map).unwrap();
    }

    /// The game's maps when both are in as PG's.
    fn in_game(map: &[u8]) -> Vec<(String, Vec<u8>)> {
        vec![
            ("CTF-A.unr".to_string(), map.to_vec()),
            ("CTF-B.unr".to_string(), map.to_vec()),
        ]
    }

    /// A normal Play: everything in, nothing downloaded and left, no
    /// previous build holding a file the game lacks, nothing interrupted.
    /// The placing, which reads every PG file, does not run.
    #[test]
    fn play_with_nothing_waiting_reads_no_pg_file() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let (runs, _) = play_two_maps(|root, _, map| both_in(root, map));
        assert_eq!(runs, 0);
        // The same with a previous build that holds the same maps, and with
        // one that holds none.
        let (runs, _) = play_two_maps(|root, _, map| {
            both_in(root, map);
            let old = old_dir(root).join("Maps");
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("CTF-A.unr"), map).unwrap();
        });
        assert_eq!(runs, 0);
        let (runs, _) = play_two_maps(|root, _, map| {
            both_in(root, map);
            std::fs::create_dir_all(old_dir(root).join("System")).unwrap();
        });
        assert_eq!(runs, 0);
        // A map the game lacks with nothing here for it waits for Update.
        let (runs, _) = play_two_maps(|root, _, map| {
            std::fs::write(game_dir(root).join("Maps").join("CTF-A.unr"), map).unwrap();
        });
        assert_eq!(runs, 0);
    }

    /// A map an Update downloaded while the game ran goes in at Play, as
    /// before.
    #[test]
    fn play_places_a_map_an_update_downloaded_and_left() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let (runs, left) = play_two_maps(|root, zips, map| {
            std::fs::write(game_dir(root).join("Maps").join("CTF-B.unr"), map).unwrap();
            let cache = cache_dir(root);
            std::fs::create_dir_all(&cache).unwrap();
            let (_, zip) = &zips[0];
            let name = format!("{}.zip", digest_of(root.parent().unwrap(), zip));
            std::fs::write(cache.join(name), zip).unwrap();
        });
        assert_eq!(runs, 1);
        let (map, _) = map_package();
        assert_eq!(left, in_game(&map));
    }

    /// A map the game lacks and the previous build holds goes in at Play
    /// from there, as before.
    #[test]
    fn play_places_a_map_the_previous_build_holds() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let (runs, left) = play_two_maps(|root, _, map| {
            std::fs::write(game_dir(root).join("Maps").join("CTF-B.unr"), map).unwrap();
            let old = old_dir(root).join("Maps");
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("ctf-a.UNR"), map).unwrap();
        });
        assert_eq!(runs, 1);
        let (map, _) = map_package();
        assert_eq!(left, in_game(&map));
    }

    /// What an interrupted placing left is settled at Play, as before: a
    /// file being put in is deleted, an earlier copy moved aside goes back
    /// to its free name.
    #[test]
    fn play_settles_what_an_interrupted_placing_left() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let (map, _) = map_package();
        let (runs, left) = play_two_maps(|root, _, map| {
            both_in(root, map);
            let maps = game_dir(root).join("Maps");
            std::fs::write(maps.join(own_name("CTF-A.unr", ".ncp-new-")), b"half").unwrap();
        });
        assert_eq!(runs, 1);
        assert_eq!(left, in_game(&map));
        let (runs, left) = play_two_maps(|root, _, map| {
            let maps = game_dir(root).join("Maps");
            std::fs::write(maps.join("CTF-A.unr"), map).unwrap();
            std::fs::write(maps.join(own_name("CTF-B.unr", ".ncp-old-")), map).unwrap();
        });
        assert_eq!(runs, 1);
        assert_eq!(left, in_game(&map));
    }

    /// A mod file with earlier releases that the game has and the previous
    /// build holds with PG's size may be an earlier copy the placing
    /// replaces: only its bytes tell, so the placing runs. A folder that is
    /// a link is never listed through: the placing runs and says why.
    #[test]
    fn play_places_when_only_a_files_bytes_can_tell() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (root, _state, entry, bytes, _zips, map) = two_maps(dir.path());
        *MANIFEST.lock().unwrap() = None;
        let mut index = content::verify_index(&entry, &bytes, &BTreeSet::new()).unwrap();
        std::fs::create_dir_all(game_dir(&root).join("Maps")).unwrap();
        both_in(&root, &map);
        let old = old_dir(&root);
        std::fs::create_dir_all(old.join("Maps")).unwrap();
        std::fs::write(old.join("Maps").join("CTF-A.unr"), &map).unwrap();
        let game = game_dir(&root);
        let cache = cache_dir(&root);
        let waits = |index: &ContentIndex| {
            nothing_waits(
                index,
                Layout {
                    game: &game,
                    previous: Some(&old),
                    cache: &cache,
                    free_space: &|_| None,
                    shared_drive: true,
                    list_current: &|| true,
                },
            )
        };
        assert!(waits(&index));
        index.files[0].replaces.push(content::Earlier {
            sha256: digest(7),
            version: Some("1".into()),
            versions: Vec::new(),
        });
        assert!(!waits(&index));
        index.files[0].replaces.clear();
        #[cfg(unix)]
        {
            std::fs::rename(old.join("Maps"), dir.path().join("elsewhere")).unwrap();
            std::os::unix::fs::symlink(dir.path().join("elsewhere"), old.join("Maps")).unwrap();
            assert!(!waits(&index));
        }
    }
}
