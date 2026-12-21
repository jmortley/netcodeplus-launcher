//! The UT99 tab's "Settings check" and the settings the launcher keeps at PG's value.
//!
//! - The check ([`ncp_host::ut99::check`]): which of the settings PG checks
//!   (vertical sync, how the mouse is read) differ in the installed game's
//!   ini files from PG's preset. The settings index the signed manifest names
//!   for the installed build is downloaded once per digest in a session (size
//!   cap and SHA-256 checked first) and kept until a newer verified manifest
//!   withdraws or replaces it; the player's ini files are read again on every
//!   call. Nothing changes unless the player asks: "Use PG's value" on one
//!   setting, or on all of them ([`ut99_settings_use_pg`],
//!   [`ut99_settings_use_pg_all`]), written like a renderer change: install
//!   slot held, game closed. Everything a write depends on (which tree and
//!   build are installed, their index, the ini files) is read under the
//!   slot; when the tree, build or index is not the one the tab's flags came
//!   from, or the flags are not the ones it showed
//!   ([`Ut99SettingsCheck::basis`]), nothing is written.
//! - The required settings ([`ncp_host::ut99::force`]): kept by the launcher
//!   itself, with the game closed, right before Play starts the game
//!   ([`enforce_installed`], called by Play) and whenever the tab checks the
//!   settings. Built into the launcher; no network and no index needed. What
//!   it changed is logged and shown once in the tab.

use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use ncp_host::ut99::boundary::{self, Closed, Ownership, Refused};
use ncp_host::ut99::check::{self, Client, Flag, Index, IndexError, PlayerFiles};
use ncp_host::ut99::force::{self, Fix};
use ncp_host::ut99::owner;
use ncp_host::ut99::practice;
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::record::RECORD_FILE;
use ncp_host::ut99::switch::game_dir;
use ncp_host::ut99::tune::{Edit, TuneError, When};
use ncp_manifest::ut99::Ut99Manifest;
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use super::fetch_verify;
use super::install::{
    installed_root, linked_settings, write_installed, write_installed_backed, AsStep, CallerHolds,
    InstallSlot, NOT_INSTALLED,
};
use super::process::game_running_in;
use super::state;

/// What the tab's "Settings check" shows.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99SettingsCheck {
    /// What differs from PG's settings; empty when everything checked
    /// matches.
    pub flags: Vec<Flag>,
    /// Why nothing was checked, for the player; `None` when the check ran.
    pub unavailable: Option<String>,
    /// What the launcher set since the tab last asked, to keep the settings
    /// it keeps at PG's value; `None` when it set nothing.
    pub enforced: Option<Ut99Enforced>,
    /// What was added to the settings new in the build in use since the
    /// tab last asked, or why nothing was ([`super::fill`]); `None` when
    /// there is nothing to say.
    pub filled: Option<super::fill::Ut99Filled>,
    /// What the flags were worked out for and what they are: the installed
    /// tree, its build and the index ([`basis`]), and every flag as shown
    /// ([`shown_basis`]). The tab sends it back with "Use PG's value",
    /// which writes nothing when it no longer matches. `None` when nothing
    /// was checked.
    pub basis: Option<String>,
    /// A short note for the player about a "Use PG's value" that wrote
    /// nothing.
    pub note: Option<String>,
    /// When the files this answer was worked out from began to be read:
    /// every check takes a higher one than any check before it. The tab
    /// never shows an answer older than the one it shows.
    pub revision: u64,
}

/// What the tab's check without the network gives: the check, `None` when
/// the session holds no settings list (the tab keeps its last answer), and
/// what the launcher set to keep the required settings, which needs no list.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99LocalCheck {
    pub check: Option<Ut99SettingsCheck>,
    pub enforced: Option<Ut99Enforced>,
    /// What was added to the settings new in the build in use since the
    /// tab last asked, or why nothing was ([`super::fill`]).
    pub filled: Option<super::fill::Ut99Filled>,
}

/// What the launcher set to keep the settings it keeps at PG's value.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99Enforced {
    /// How many settings it set.
    pub count: usize,
    /// One sentence per rule it kept, for the player.
    pub reasons: Vec<String>,
}

impl Ut99SettingsCheck {
    /// This answer, stamped with the revision taken when its read began.
    fn at(self, revision: u64) -> Self {
        Self { revision, ..self }
    }

    fn unavailable(why: impl Into<String>) -> Self {
        Self {
            flags: Vec::new(),
            unavailable: Some(why.into()),
            enforced: None,
            filled: None,
            basis: None,
            note: None,
            revision: 0,
        }
    }
}

/// The note when the install changed between the flags and "Use PG's value".
const INSTALL_CHANGED: &str = "Your install changed. Check again.";

/// The note when the settings differ from the list the tab showed (the
/// game saved its settings, a renderer was picked, a file was edited).
const SETTINGS_CHANGED: &str = "Your settings changed since the check. Check again.";

/// The refusal when a newer manifest withdrew or replaced the settings list
/// while it was downloading.
pub(super) const OVERTAKEN: &str =
    "PG's settings list changed while it was downloading. Try again.";

/// A settings list a manifest names: the index digest, the build tag and
/// the digest of the preset it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct List {
    digest: Sha256Digest,
    tag: String,
    preset: Option<Sha256Digest>,
}

impl List {
    /// The list `manifest` names for each of its builds, the way
    /// [`Ut99Manifest::build_by_tag`] finds a build.
    fn named_by(manifest: &Ut99Manifest) -> Vec<Self> {
        [Some(&manifest.stable), manifest.testing.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|b| manifest.build_by_tag(&b.tag))
            .filter_map(|build| {
                build.preset_settings.as_ref().map(|entry| Self {
                    digest: entry.sha256,
                    tag: build.tag.clone(),
                    preset: build.preset.as_ref().map(|p| p.sha256),
                })
            })
            .collect()
    }

    fn is(&self, digest: &Sha256Digest, tag: &str, preset: Option<&Sha256Digest>) -> bool {
        self.digest == *digest && self.tag == tag && self.preset.as_ref() == preset
    }
}

/// The settings index this session read and what the launcher reads from
/// it.
struct Kept {
    list: List,
    index: Arc<Index>,
}

/// The settings index this session read, and the newest verified manifest
/// seen: its sequence and the lists it names.
///
/// The index is kept only while the newest manifest still names it for its
/// build with the same preset: a newer manifest that names another index or
/// preset for that build, or none, or drops the build, drops it at once
/// ([`IndexCache::note`]). Every verified manifest is noted, whichever
/// command fetched it ([`note_manifest`]). A download the newest manifest no
/// longer names is neither kept nor used ([`IndexCache::put`]). Without a
/// newer manifest (offline) the kept index stays usable.
struct IndexCache {
    kept: Option<Kept>,
    newest: Option<(u64, Vec<List>)>,
}

impl IndexCache {
    const fn new() -> Self {
        Self {
            kept: None,
            newest: None,
        }
    }

    /// The index with `digest`, if that is the one kept and it was checked
    /// against the build `tag` and the preset `preset`: a manifest that
    /// names the same index for another build or preset gets it checked
    /// again, as a launcher that never read it would.
    fn get(
        &self,
        digest: &Sha256Digest,
        tag: &str,
        preset: Option<&Sha256Digest>,
    ) -> Option<Arc<Index>> {
        self.kept
            .as_ref()
            .filter(|k| k.list.is(digest, tag, preset))
            .map(|k| Arc::clone(&k.index))
    }

    /// The index kept for the build `tag`, with its digest.
    fn for_tag(&self, tag: &str) -> Option<(Sha256Digest, Arc<Index>)> {
        self.kept
            .as_ref()
            .filter(|k| k.list.tag == tag)
            .map(|k| (k.list.digest, Arc::clone(&k.index)))
    }

    /// A verified manifest was read. One older than the newest seen changes
    /// nothing. Otherwise it is the newest, and the kept index is dropped
    /// unless this manifest names it, with the same preset, for the build it
    /// was read for.
    fn note(&mut self, manifest: &Ut99Manifest) {
        if self
            .newest
            .as_ref()
            .is_some_and(|(newest, _)| *newest > manifest.sequence)
        {
            return;
        }
        let named = List::named_by(manifest);
        if self.kept.as_ref().is_some_and(|k| !named.contains(&k.list)) {
            self.kept = None;
        }
        self.newest = Some((manifest.sequence, named));
    }

    /// Keep `index`, read from `list`, in place of any other, and return it.
    /// `None`, nothing kept, when the newest manifest seen no longer names
    /// `list`: it was withdrawn or replaced while it downloaded. A newer
    /// manifest that still names it changes nothing.
    fn put(&mut self, list: List, index: Index) -> Option<Arc<Index>> {
        if self
            .newest
            .as_ref()
            .is_some_and(|(_, named)| !named.contains(&list))
        {
            return None;
        }
        let index = Arc::new(index);
        self.kept = Some(Kept {
            list,
            index: Arc::clone(&index),
        });
        Some(index)
    }
}

static INDEX: Mutex<IndexCache> = Mutex::new(IndexCache::new());

/// Note a manifest just verified, by any command ([`super::fetch_verify`]):
/// a newer one that withdraws or replaces the session's settings list drops
/// it ([`IndexCache::note`]).
pub(super) fn note_manifest(manifest: &Ut99Manifest) {
    INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .note(manifest);
}

/// The revision of the last check begun ([`Ut99SettingsCheck::revision`]).
static REVISION: AtomicU64 = AtomicU64::new(0);

/// A revision higher than that of every check begun before.
fn next_revision() -> u64 {
    REVISION.fetch_add(1, AtomicOrdering::SeqCst) + 1
}

/// What the launcher set to keep the required settings and the tab has not
/// shown yet, with the tree it was set in: shown only while that tree is
/// installed.
static NOTICE: Mutex<Option<(TreeStamp, Ut99Enforced)>> = Mutex::new(None);

/// A tree as it is on disk ([`tree_stamp`]).
type TreeStamp = (PathBuf, Option<(u64, Option<SystemTime>, u64)>);

/// The tree whose game folder is `game`, as it is on disk.
fn tree_of_game(game: &Path) -> TreeStamp {
    tree_stamp(game.parent().unwrap_or(game))
}

/// Add `fixes`, set in the game in `game`, to the notice the tab shows
/// next. A notice about another tree is dropped.
fn note(game: &Path, fixes: &[Fix]) {
    let tree = tree_of_game(game);
    let mut notice = NOTICE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut merged = notice.take().filter(|(kept, _)| *kept == tree).map_or(
        Ut99Enforced {
            count: 0,
            reasons: Vec::new(),
        },
        |(_, n)| n,
    );
    merged.count += fixes.len();
    for fix in fixes {
        if !merged.reasons.iter().any(|r| r == fix.rule.sentence) {
            merged.reasons.push(fix.rule.sentence.to_string());
        }
    }
    *notice = Some((tree, merged));
}

/// The notice the tab has not shown yet about the game in `game`, the one
/// installed now; it is then shown. A notice about another tree is dropped.
fn take_notice(game: Option<&Path>) -> Option<Ut99Enforced> {
    let kept = NOTICE.lock().unwrap_or_else(PoisonError::into_inner).take();
    kept.filter(|(tree, _)| game.is_some_and(|g| *tree == tree_of_game(g)))
        .map(|(_, n)| n)
}

/// The game folder of the install the state file at `state_file` names.
fn installed_game(state_file: &Path) -> Option<PathBuf> {
    state::read(state_file)
        .ok()?
        .install_path
        .map(|root| game_dir(&root))
}

/// `result` with the notice the tab has not shown yet about the game
/// installed now (`game`).
fn with_notice(
    game: Option<&Path>,
    result: Result<Ut99SettingsCheck, String>,
) -> Result<Ut99SettingsCheck, String> {
    result.map(|check| Ut99SettingsCheck {
        enforced: take_notice(game),
        filled: super::fill::take_notice(game),
        ..check
    })
}

/// What the tab says about a damaged settings file `file` (one whose text
/// does not decode): what it stops, and the Restore button that replaces it.
fn damaged_text(file: &str, stops: &str) -> String {
    format!(
        "Your {file} is damaged, so {stops}. Replace it with PG's: Advanced options, Restore PG settings, {file}. Your settings are saved as a backup first."
    )
}

/// Keep the settings the launcher keeps at PG's value in the game in use
/// ([`force::enforce`]), read and written inside the boundary (`inside`):
/// the root proved the launcher's and the game closed at the entry, and the
/// game looked for again right before a file is replaced. A damaged file the
/// rules cover is one error: it would read as having nothing to change,
/// so the call fails with a message naming the file, and Play stops on it;
/// the file keeps its bytes. A settings file that is a link or junction is
/// the other: nothing is read through it, and the call fails with the
/// sentence naming it. Any other error is only logged, so Play goes on.
/// `when` names the moment for the log.
pub(super) fn enforce_installed(inside: &Closed<'_>, when: &'static str) -> Result<(), String> {
    let game = inside.game();
    match force::enforce(inside) {
        Ok(fixes) if fixes.is_empty() => {
            tracing::info!(when, "required settings: nothing to change");
        }
        Ok(fixes) => {
            for fix in &fixes {
                tracing::info!(
                    when,
                    file = fix.rule.file.name(),
                    section = %fix.section,
                    key = fix.rule.key,
                    old = ?fix.old,
                    new = fix.rule.value,
                    "required setting set"
                );
            }
            note(&game, &fixes);
        }
        Err(TuneError::Damaged { file }) => {
            tracing::warn!(
                when,
                file,
                "required settings not kept: the file is damaged"
            );
            return Err(damaged_text(
                file,
                "the launcher can't set the settings it keeps at PG's value, and the game won't start",
            ));
        }
        Err(TuneError::Refused(Refused::GameRunning)) => {
            tracing::info!(when, "required settings not checked: the game is running");
        }
        Err(e) => {
            if let Some(why) = linked_settings(&game) {
                tracing::warn!(when, error = %e, "required settings not kept: a settings file is a link");
                return Err(why);
            }
            tracing::warn!(when, error = %e, "couldn't set the required settings");
        }
    }
    Ok(())
}

/// Right before a normal Play (never before the aim trainer's own start):
/// put the game type the game's Practice Session window opens on back to
/// PG's when the aim trainer left its own there
/// ([`ncp_host::ut99::practice`]), inside Play's boundary entry (`inside`,
/// `None` while the game runs). Never fails: with the game running nothing
/// is written, and an error is only logged.
pub(super) fn reset_practice_session(inside: Option<&Closed<'_>>) {
    let Some(inside) = inside else {
        tracing::info!("practice session not checked: the game is running");
        return;
    };
    match practice::reset(inside) {
        Ok(None) => tracing::info!("practice session: nothing to change"),
        Ok(Some(saved)) => tracing::info!(
            saved = ?saved,
            game_type = practice::GAME_TYPE,
            map = practice::MAP,
            "practice session game type put back"
        ),
        Err(TuneError::Refused(Refused::GameRunning)) => {
            tracing::info!("practice session not checked: the game is running");
        }
        Err(e) => tracing::warn!(error = %e, "couldn't put the practice session game type back"),
    }
}

/// The installed game's root and build tag, when a build is installed in a
/// game the launcher built ([`owner::installed`]). Reads nothing else.
fn installed(state_file: &Path) -> Result<Option<(PathBuf, String)>, String> {
    let ut99 = state::read(state_file)?;
    Ok(ut99
        .install_path
        .filter(|root| owner::installed(root).is_ok())
        .zip(ut99.installed_build.map(|b| b.tag)))
}

/// The tree at `root` as it is on disk: the root and its build record's
/// size, time of change and file number (every tree the launcher builds or
/// switches in has its own record, as `content` keys its trees).
fn tree_stamp(root: &Path) -> TreeStamp {
    let record = std::fs::metadata(game_dir(root).join(RECORD_FILE)).ok();
    let stamp = record.map(|m| (m.len(), m.modified().ok(), file_id(&m)));
    (root.to_path_buf(), stamp)
}

/// What a check of the tree at `root`, on build `tag`, against the index
/// with `digest` is about ([`Ut99SettingsCheck::basis`]): the tree as it is
/// on disk ([`tree_stamp`]), the tag and the index.
fn basis(root: &Path, tag: &str, digest: &Sha256Digest) -> String {
    let mut hasher = DefaultHasher::new();
    (tree_stamp(root), tag, digest.to_string()).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> u64 {
    0
}

/// The basis of a check about `about` ([`basis`]) that found `flags`: a
/// "Use PG's value" is bound to exactly the list the tab showed.
fn shown_basis(about: &str, flags: &[Flag]) -> String {
    let mut hasher = DefaultHasher::new();
    flags.hash(&mut hasher);
    format!("{about}-{:016x}", hasher.finish())
}

/// The check of the game in `root` against `index`, files read now; `about`
/// is what it is about ([`basis`]).
fn check_now(root: &Path, index: &Index, about: String) -> Result<Ut99SettingsCheck, String> {
    let files = PlayerFiles::load(&game_dir(root).join("System"))
        .map_err(|e| format!("couldn't read your settings files ({e})"))?;
    // A damaged file reads as empty: it would look like it matches.
    if let Some(file) = files.damaged().first() {
        tracing::warn!(file = file.name(), "settings check: the file is damaged");
        return Ok(Ut99SettingsCheck::unavailable(damaged_text(
            file.name(),
            "your settings weren't checked",
        )));
    }
    // An index published before settings were marked for checking names
    // none: saying "your settings match" would be wrong.
    if index.checked.is_empty() {
        return Ok(Ut99SettingsCheck::unavailable(
            "PG's settings list doesn't name any settings to check yet, so your settings weren't checked.",
        ));
    }
    let flags = check::check(&index.checked, &files, Client::this_system());
    tracing::info!(
        checked = index.checked.len(),
        flags = flags.len(),
        "settings check"
    );
    let basis = shown_basis(&about, &flags);
    Ok(Ut99SettingsCheck {
        flags,
        unavailable: None,
        enforced: None,
        filled: None,
        basis: Some(basis),
        note: None,
        revision: 0,
    })
}

/// Keep the required settings in the installed game for the settings check,
/// once it is put in order and proved the launcher's ([`installed_root`]);
/// a game the launcher did not build is not written. The caller holds the
/// install slot. Never fails: what stops it is only logged, and a damaged
/// file is then reported by the check itself ([`check_now`]).
fn enforce_held(state_file: &Path, game_running: impl Fn(&Path) -> bool) {
    let kept = installed_root(state_file).and_then(|(root, _)| {
        match boundary::with_closed_owned_game(
            &root,
            &CallerHolds,
            &game_running,
            Ownership::Installed,
            |inside| enforce_installed(inside, "settings check"),
        ) {
            Ok(kept) => kept,
            Err(Refused::GameRunning) => {
                tracing::info!(
                    when = "settings check",
                    "required settings not checked: the game is running"
                );
                Ok(())
            }
            Err(e @ Refused::NotOurs(_)) => Err(e.to_string()),
        }
    });
    if let Err(e) = kept {
        tracing::info!(error = %e, "required settings not checked");
    }
    super::fill::settle_held(state_file, super::fill::session_list, &game_running);
}

/// Keep the required settings under the install slot, so the tree written
/// to is the one installed while the slot is held; skipped while an install,
/// update or Play holds it.
fn enforce_now(state_file: &Path) {
    match InstallSlot::claim() {
        Ok(_slot) => enforce_held(state_file, game_running_in),
        Err(_) => {
            tracing::info!("required settings not checked: an install, update or Play is running")
        }
    }
}

/// Keep the required settings (when no install, update or Play is running
/// and the game is closed), then compare the installed game's ini files with
/// the settings PG checks, for the tab's refresh.
///
/// `manifest` is the one the refresh has just verified
/// ([`super::ut99_manifest_status`]): it names the settings index of the
/// installed build's tag, which is the one this session read or is
/// downloaded now. No second manifest request.
pub(super) async fn settings_check(
    state_file: &Path,
    manifest: &Ut99Manifest,
) -> Result<Ut99SettingsCheck, String> {
    enforce_now(state_file);
    let checked = check_against(&INDEX, state_file, manifest, fetch_list).await;
    with_notice(installed_game(state_file).as_deref(), checked)
}

/// [`settings_check`] after the required settings are kept, with the
/// session's `cache` and `fetch` to download a URL with a byte limit.
async fn check_against<F, Fut>(
    cache: &Mutex<IndexCache>,
    state_file: &Path,
    manifest: &Ut99Manifest,
    fetch: F,
) -> Result<Ut99SettingsCheck, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let revision = next_revision();
    let checked = async {
        let Some((root, tag)) = installed(state_file)? else {
            return Ok(Ut99SettingsCheck::unavailable("UT99 isn't installed."));
        };
        let Some((digest, index)) = index_from(cache, manifest, &tag, fetch).await? else {
            super::fill::settle_now(state_file, |t| {
                if t == tag {
                    super::fill::List::Unpublished
                } else {
                    super::fill::session_list(t)
                }
            });
            return Ok(Ut99SettingsCheck::unavailable(
            "PG's settings list for your game version isn't out yet, so your settings weren't checked.",
        ));
        };
        state::remember_keys(state_file, &tag, &index);
        super::fill::settle_now(state_file, |t| {
            if t == tag {
                super::fill::List::Held(Arc::clone(&index))
            } else {
                super::fill::session_list(t)
            }
        });
        check_now(&root, &index, basis(&root, &tag, &digest))
    };
    checked.await.map(|c| c.at(revision))
}

/// [`settings_check`] without any network, for the tab's refresh when
/// the game closes: the required settings are kept, and the ini files are
/// compared with the settings list this session already holds for the
/// installed build ([`session_index`]). `None` when it holds none: the tab
/// keeps the last answer until the next check.
#[tauri::command]
pub fn ut99_settings_check_local(app: AppHandle) -> Result<Ut99LocalCheck, String> {
    let state_file = state::path(&app)?;
    let checked = settings_check_local(&state_file, session_index)?;
    Ok(local_answer(
        installed_game(&state_file).as_deref(),
        checked,
    ))
}

/// The local answer for the game installed in `game`, with `checked`: the
/// notice of what the launcher set comes with it also when the session
/// holds no settings list.
fn local_answer(game: Option<&Path>, checked: Option<Ut99SettingsCheck>) -> Ut99LocalCheck {
    Ut99LocalCheck {
        check: checked,
        enforced: take_notice(game),
        filled: super::fill::take_notice(game),
    }
}

/// [`ut99_settings_check_local`] with the tab's state file at `state_file`
/// and the session's list for a build tag from `index_for`.
pub(super) fn settings_check_local(
    state_file: &Path,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
) -> Result<Option<Ut99SettingsCheck>, String> {
    let revision = next_revision();
    enforce_now(state_file);
    let Some((root, tag)) = installed(state_file)? else {
        return Ok(Some(
            Ut99SettingsCheck::unavailable("UT99 isn't installed.").at(revision),
        ));
    };
    let Some((digest, index)) = index_for(&tag) else {
        return Ok(None);
    };
    check_now(&root, &index, basis(&root, &tag, &digest)).map(|c| Some(c.at(revision)))
}

/// The settings index the signed manifest names for the build `tag`, with
/// its digest: the one this session read, or downloaded now (size cap and
/// SHA-256 checked first). `None` when the manifest names none. The
/// manifest read here also drops a kept index it withdraws or replaces
/// ([`IndexCache::note`]).
///
/// # Errors
///
/// The manifest or the index can't be fetched or verified, or a newer
/// manifest withdrew or replaced the index while it downloaded
/// ([`OVERTAKEN`]).
pub(super) async fn index_for_build(
    app: &AppHandle,
    tag: &str,
) -> Result<Option<(Sha256Digest, Arc<Index>)>, String> {
    let (manifest, _) = fetch_verify(app).await?;
    let found = index_from(&INDEX, &manifest, tag, fetch_list).await?;
    if let Some((_, index)) = &found {
        state::remember_keys(&state::path(app)?, tag, index);
    }
    Ok(found)
}

/// Download the settings index at `url`, at most `limit` bytes.
async fn fetch_list(url: String, limit: u64) -> Result<Vec<u8>, String> {
    let client = super::metadata_client(super::METADATA_TIMEOUT).map_err(|e| e.to_string())?;
    match super::log::scope(ncp_net::fetch_bytes(&client, &url, limit)).await {
        Ok(bytes) => Ok(bytes),
        Err(ncp_net::NetError::ResponseTooLarge { .. }) => {
            Err(IndexError::TooLarge { max: limit }.to_string())
        }
        Err(e) => Err(super::metadata_error(e)),
    }
}

/// [`index_for_build`] with the verified `manifest`, the session's `cache`
/// and `fetch` to download a URL with a byte limit.
async fn index_from<F, Fut>(
    cache: &Mutex<IndexCache>,
    manifest: &Ut99Manifest,
    tag: &str,
    fetch: F,
) -> Result<Option<(Sha256Digest, Arc<Index>)>, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .note(manifest);
    let build = manifest.build_by_tag(tag);
    let (entry, limit) = match check::download_limit(build.and_then(|b| b.preset_settings.as_ref()))
    {
        Ok(found) => found,
        Err(IndexError::NotPublished) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let preset = build.and_then(|b| b.preset.as_ref()).map(|p| p.sha256);
    let cached = cache.lock().unwrap_or_else(PoisonError::into_inner).get(
        &entry.sha256,
        tag,
        preset.as_ref(),
    );
    let index = match cached {
        Some(index) => index,
        None => {
            let bytes = fetch(entry.url.clone(), limit).await?;
            check::verify(entry, &bytes).map_err(|e| e.to_string())?;
            let index =
                check::parse_index(&bytes, tag, preset.as_ref()).map_err(|e| e.to_string())?;
            let list = List {
                digest: entry.sha256,
                tag: tag.to_string(),
                preset,
            };
            let kept = cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(list, index);
            kept.ok_or_else(|| {
                tracing::info!("settings list withdrawn or replaced while it downloaded");
                OVERTAKEN.to_string()
            })?
        }
    };
    Ok(Some((entry.sha256, index)))
}

/// One setting to set to PG's value.
struct UsePg<'a> {
    file: SettingsFile,
    section: &'a str,
    key: &'a str,
    value: &'a str,
}

/// The flags of `flags` a "Use PG's value" can fix (not the renderer lines).
fn fixable(flags: &[Flag]) -> Vec<UsePg<'_>> {
    flags
        .iter()
        .filter_map(|flag| match flag {
            Flag::Differs {
                file,
                section,
                key,
                pg,
                ..
            }
            | Flag::NotSet {
                file,
                section,
                key,
                pg,
                ..
            } => SettingsFile::from_name(file).map(|file| UsePg {
                file,
                section,
                key,
                value: pg,
            }),
            Flag::Renderer { .. } => None,
        })
        .collect()
}

/// Which settings "Use PG's value" sets.
enum Pick<'a> {
    /// The one listed setting in this file, section and key.
    One {
        file: &'a str,
        section: &'a str,
        key: &'a str,
    },
    /// Every setting the check listed.
    All,
}

/// "Use PG's value" for `pick`, all of it under the install slot the caller
/// holds: finish an interrupted switch, read which tree and build are
/// installed, take the index this session read for that build (`index_for`),
/// check the ini files again and compare with `asked`, the basis of the
/// flags the tab showed. When the tree, the build, the index or any flag is
/// not what the tab showed, nothing is written: the answer is the fresh
/// check with [`INSTALL_CHANGED`] or [`SETTINGS_CHANGED`]. Otherwise the
/// listed settings are written with the game closed (a key the file lacks
/// is added to its section, a section it lacks too) and each write logged;
/// the answer is the check after it. A write that is refused or stops part
/// way (a file another program holds) answers with the check of what the
/// files hold then, the error as its note; when those files can't be read
/// again, with [`NOT_READ_AFTER`] and the error. Every answer carries a
/// revision taken right before the read it shows, so a check that read
/// the files before the write ended is older than the write's answer
/// ([`Ut99SettingsCheck::revision`]).
fn use_pg_held(
    state_file: &Path,
    asked: &str,
    pick: &Pick<'_>,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    game_running: impl Fn(&Path) -> bool,
) -> Result<Ut99SettingsCheck, String> {
    let write = |edits: &[Edit<'_>]| write_installed(state_file, edits, &game_running);
    use_pg_files(state_file, asked, pick, index_for, write)
}

/// Why "Use PG's value" shows no list after writing: the files couldn't be
/// read again.
const NOT_READ_AFTER: &str =
    "Your settings weren't checked after the change because a settings file couldn't be read. Click Check for updates to check them again.";

/// [`use_pg_held`] with the settings written by `write`.
fn use_pg_files(
    state_file: &Path,
    asked: &str,
    pick: &Pick<'_>,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    write: impl FnOnce(&[Edit<'_>]) -> Result<(), String>,
) -> Result<Ut99SettingsCheck, String> {
    let (root, _) = installed_root(state_file)?;
    let tag = state::read(state_file)?
        .installed_build
        .ok_or(NOT_INSTALLED)?
        .tag;
    let (digest, index) = index_for(&tag).ok_or("Check your settings again first.")?;
    let about = basis(&root, &tag, &digest);
    // Each answer is stamped with a revision taken right before its read.
    let read = |about: String| {
        let revision = next_revision();
        (revision, check_now(&root, &index, about))
    };
    let (revision, check) = read(about.clone());
    let check = check?.at(revision);
    // A damaged file: nothing is written, the check says why.
    if check.unavailable.is_some() {
        return Ok(check);
    }
    let asked_about = asked.split_once('-').map_or(asked, |(a, _)| a);
    let changed = if asked_about != about {
        Some(INSTALL_CHANGED)
    } else if check.basis.as_deref() != Some(asked) {
        Some(SETTINGS_CHANGED)
    } else {
        None
    };
    if let Some(note) = changed {
        tracing::info!(
            note,
            "settings check: not what the tab showed; nothing written"
        );
        return Ok(Ut99SettingsCheck {
            note: Some(note.to_string()),
            ..check
        });
    }
    let listed = fixable(&check.flags);
    let settings: Vec<&UsePg<'_>> = match pick {
        Pick::All => listed.iter().collect(),
        Pick::One { file, section, key } => vec![listed
            .iter()
            .find(|s| {
                s.file.name() == *file
                    && s.section.eq_ignore_ascii_case(section)
                    && s.key.eq_ignore_ascii_case(key)
            })
            .ok_or("That setting isn't on the list. Check again.")?],
    };
    if settings.is_empty() {
        return Ok(check);
    }
    let system = game_dir(&root).join("System");
    let before = PlayerFiles::load(&system)
        .map_err(|e| format!("couldn't read your settings files ({e})"))?;
    let edits: Vec<Edit<'_>> = settings
        .iter()
        .map(|s| Edit {
            file: s.file,
            section: s.section,
            when: When::AddSection,
            key: s.key,
            value: s.value.to_string(),
        })
        .collect();
    // A write that failed may have changed some files before it stopped (a
    // file another program holds): the answer is the check of what the
    // files hold now, with the error. When they can't be read, the answer
    // says so and keeps the error: the list shown before is not what the
    // files hold any more.
    let written = write(&edits);
    let (revision, now) = read(about);
    if let Err(e) = written {
        tracing::warn!(error = %e, "settings check: PG's values not all set");
        return Ok(match now {
            Ok(now) => Ut99SettingsCheck {
                note: Some(e),
                ..now.at(revision)
            },
            Err(why) => {
                tracing::warn!(error = %why, "settings check: not read after the write");
                Ut99SettingsCheck {
                    note: Some(e),
                    ..Ut99SettingsCheck::unavailable(NOT_READ_AFTER).at(revision)
                }
            }
        });
    }
    for s in &settings {
        let old = before
            .doc(s.file)
            .map(|doc| doc.get_all(s.section, s.key))
            .unwrap_or_default();
        tracing::info!(
            file = s.file.name(),
            section = s.section,
            key = s.key,
            old = ?old,
            new = s.value,
            "settings check: PG's value set"
        );
    }
    match now {
        Ok(now) => Ok(now.at(revision)),
        Err(why) => {
            tracing::warn!(error = %why, "settings check: not read after the write");
            Ok(Ut99SettingsCheck::unavailable(NOT_READ_AFTER).at(revision))
        }
    }
}

/// The index this session read for the build `tag`, with its digest: none
/// once a newer verified manifest withdrew or replaced it
/// ([`IndexCache::note`]). Needs no network, so a list still valid works
/// offline.
pub(super) fn session_index(tag: &str) -> Option<(Sha256Digest, Arc<Index>)> {
    INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .for_tag(tag)
}

/// Set one setting PG checks to PG's value: the one the index names in
/// `file`, `section` and `key` (the value comes from the index, never from
/// the tab). `basis` is the one of the flags the tab showed. Refused while
/// the game runs.
#[tauri::command]
pub fn ut99_settings_use_pg(
    app: AppHandle,
    basis: String,
    file: String,
    section: String,
    key: String,
) -> Result<Ut99SettingsCheck, String> {
    let state_file = state::path(&app)?;
    let _slot = InstallSlot::claim()?;
    let pick = Pick::One {
        file: &file,
        section: &section,
        key: &key,
    };
    let answer = use_pg_held(&state_file, &basis, &pick, session_index, game_running_in);
    with_notice(installed_game(&state_file).as_deref(), answer)
}

/// The backup "Use PG's value for all" took first, and the older backups
/// deleted after it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ut99UsePgBackup {
    /// The backup's folder name; `None` when the request said no backup or
    /// nothing was written.
    pub backup: Option<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
}

/// What "Use PG's value for all" answers: the check after it, the backup it
/// took and the settings files it wrote.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99UsedPgAll {
    #[serde(flatten)]
    pub check: Ut99SettingsCheck,
    #[serde(flatten)]
    pub taken: Ut99UsePgBackup,
    /// The settings files that got PG's values, in the order written; none
    /// when nothing was saved, some when it stopped part-way.
    pub written: Vec<String>,
}

/// Set every setting the check lists now to PG's value (the renderer lines
/// are the renderer picker's), after a settings backup when `backup`.
/// `basis` is the one of the flags the tab showed. Refused while the game
/// runs.
#[tauri::command]
pub fn ut99_settings_use_pg_all(
    app: AppHandle,
    basis: String,
    backup: bool,
) -> Result<Ut99UsedPgAll, String> {
    let state_file = state::path(&app)?;
    let _slot = InstallSlot::claim()?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let limit = || state::backups_limit(&state_file);
    let keys = super::backup::session_keys(&state_file);
    let plan = ncp_host::ut99::backup::Plan::new(chrono::Utc::now(), &stamp, &limit, keys.as_ref());
    let answer = use_pg_all_held(
        &state_file,
        &basis,
        backup.then_some(&plan),
        session_index,
        game_running_in,
    );
    let done = answer?;
    let check = with_notice(installed_game(&state_file).as_deref(), Ok(done.check))?;
    Ok(Ut99UsedPgAll { check, ..done })
}

/// [`ut99_settings_use_pg_all`] under the install slot the caller holds,
/// with a backup as `plan` says first: one settings step, recorded right
/// before the first write and settled with the files written.
fn use_pg_all_held(
    state_file: &Path,
    asked: &str,
    plan: Option<&ncp_host::ut99::backup::Plan<'_>>,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    game_running: impl Fn(&Path) -> bool,
) -> Result<Ut99UsedPgAll, String> {
    let backed = std::cell::RefCell::new(None);
    let write = |edits: &[Edit<'_>]| {
        let step = match plan {
            Some(p) => AsStep::Backed(p, ncp_host::ut99::backup::Reason::UsePgAll),
            None => AsStep::Unbacked,
        };
        let done = write_installed_backed(state_file, edits, &game_running, step);
        let result = done.result.clone();
        *backed.borrow_mut() = Some(done);
        result
    };
    let check = use_pg_files(state_file, asked, &Pick::All, index_for, write)?;
    let mut taken = Ut99UsePgBackup::default();
    let mut written = Vec::new();
    if let Some(done) = backed.into_inner() {
        written = done.written.iter().map(|f| (*f).to_string()).collect();
        if let Some(t) = done.taken {
            taken = Ut99UsePgBackup {
                backup: Some(t.id),
                pruned: t.pruned,
                notes: t.notes,
            };
        }
        taken.notes.extend(done.unrecorded);
    }
    Ok(Ut99UsedPgAll {
        check,
        taken,
        written,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ncp_host::ut99::check::Checked;
    use ncp_host::ut99::record::BuildRecord;
    use ncp_host::ut99::state::STATE_FILE;
    use ncp_manifest::ut99::{Arch, Artifact, Build};

    use super::*;

    /// [`enforce_installed`] in Play's boundary entry for the install whose
    /// game folder is `game`, the game `running` or not.
    fn enforce_at(game: &Path, running: bool) -> Result<(), String> {
        let probe = move |_: &Path| running;
        match boundary::with_closed_owned_game(
            game.parent().unwrap(),
            &crate::ut99::boundary_tests::Slot,
            &probe,
            Ownership::Installed,
            |inside| enforce_installed(inside, "test"),
        ) {
            Ok(kept) => kept,
            Err(Refused::GameRunning) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// [`reset_practice_session`] as Play calls it for the install at
    /// `root`, the game `running` or not.
    fn practice_at(root: &Path, running: bool) {
        let probe = move |_: &Path| running;
        match boundary::with_closed_owned_game(
            root,
            &crate::ut99::boundary_tests::Slot,
            &probe,
            Ownership::Installed,
            |inside| reset_practice_session(Some(inside)),
        ) {
            Ok(()) => {}
            Err(Refused::GameRunning) => reset_practice_session(None),
            Err(e) => panic!("{e}"),
        }
    }

    fn index(key: &str) -> Index {
        Index {
            checked: vec![Checked {
                file: SettingsFile::User,
                section: "Engine.PlayerPawn".into(),
                key: key.into(),
                value: "True".into(),
                comment: vec![],
                game_default: None,
            }],
            forced: vec![],
            known: vec![],
        }
    }

    #[test]
    fn the_cache_answers_for_its_digest_build_and_preset() {
        let (a, b) = (
            Sha256Digest::from_bytes([1; 32]),
            Sha256Digest::from_bytes([2; 32]),
        );
        let (p, q) = (
            Sha256Digest::from_bytes([3; 32]),
            Sha256Digest::from_bytes([4; 32]),
        );
        let tag = "v469f-rc7";
        let mut cache = IndexCache::new();
        assert!(cache.get(&a, tag, Some(&p)).is_none() && cache.for_tag(tag).is_none());
        let list = |digest, preset| List {
            digest,
            tag: tag.to_string(),
            preset,
        };
        cache
            .put(list(a, Some(p)), index("bNoMouseSmoothing"))
            .unwrap();
        assert_eq!(
            cache.get(&a, tag, Some(&p)).unwrap().checked[0].key,
            "bNoMouseSmoothing"
        );
        assert!(cache.get(&b, tag, Some(&p)).is_none());
        // The same index named for another build or another preset (or
        // none) is read and checked again.
        assert!(cache.get(&a, "v469f-rc8", Some(&p)).is_none());
        assert!(cache.get(&a, tag, Some(&q)).is_none());
        assert!(cache.get(&a, tag, None).is_none());
        assert_eq!(cache.for_tag(tag).unwrap().0, a);
        assert!(cache.for_tag("v469e").is_none());
        // A new index replaces the old one.
        cache.put(list(b, None), index("bAlwaysMouseLook")).unwrap();
        assert!(cache.get(&a, tag, Some(&p)).is_none());
        assert_eq!(
            cache.get(&b, tag, None).unwrap().checked[0].key,
            "bAlwaysMouseLook"
        );
    }

    /// A manifest with `sequence` whose stable build [`TAG`] names the
    /// settings index `settings` and a preset with digest `preset`.
    fn manifest(
        sequence: u64,
        settings: Option<&Artifact>,
        preset: Option<Sha256Digest>,
    ) -> Ut99Manifest {
        let artifact = |name: &str, sha256| Artifact {
            url: format!("https://example.test/{name}"),
            sha256,
            size_bytes: 1,
        };
        let stable = Build {
            tag: TAG.to_string(),
            windows_amd64: Some(artifact("patch", Sha256Digest::from_bytes([1; 32]))),
            windows_x86: None,
            preset: preset.map(|p| artifact("preset.zip", p)),
            preset_settings: settings.cloned(),
            windows_amd64_tree: None,
            windows_x86_tree: None,
        };
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-17T00:00:00Z",
            "expires_at": "2027-03-17T00:00:00Z",
            "sequence": sequence,
            "min_launcher_version": "1.0.0",
            "base_game": {
                "urls": ["https://example.test/iso"],
                "sha256": Sha256Digest::from_bytes([9; 32]).to_string(),
                "size_bytes": 1
            },
            "stable": stable,
        }))
        .unwrap()
    }

    /// A settings index for [`TAG`] and the preset `preset` that checks
    /// `key` in `User.ini`, written in `dir`: its bytes and its manifest
    /// entry, with the digest from the downloader's own hasher.
    fn published(dir: &Path, preset: &Sha256Digest, key: &str) -> (Vec<u8>, Artifact) {
        let bytes = serde_json::json!({
            "schema": 1,
            "build": TAG,
            "preset_sha256": preset.to_string(),
            "files": [{ "file": "User.ini", "sections": [{ "section": "Engine.PlayerPawn", "settings": [
                { "key": key, "value": "True", "comment": [], "group": 1, "disabled": false,
                  "visible": true, "check": true }
            ]}]}]
        })
        .to_string()
        .into_bytes();
        let path = dir.join(format!("{key}.json"));
        fs::write(&path, &bytes).unwrap();
        let sha256 = tauri::async_runtime::block_on(ncp_net::hash_file(&path, |_, _| {})).unwrap();
        let entry = Artifact {
            url: format!("https://example.test/{key}.json"),
            sha256,
            size_bytes: bytes.len() as u64,
        };
        (bytes, entry)
    }

    /// A cold lookup: the manifest `m` just verified, `fetch` for the
    /// download.
    fn cold<F, Fut>(
        cache: &Mutex<IndexCache>,
        m: &Ut99Manifest,
        fetch: F,
    ) -> Result<Option<(Sha256Digest, Arc<Index>)>, String>
    where
        F: FnOnce(String, u64) -> Fut,
        Fut: Future<Output = Result<Vec<u8>, String>>,
    {
        tauri::async_runtime::block_on(index_from(cache, m, TAG, fetch))
    }

    /// A warm lookup, as [`session_index`] makes it: no manifest, no
    /// network.
    fn warm(cache: &Mutex<IndexCache>) -> Option<(Sha256Digest, Arc<Index>)> {
        cache.lock().unwrap().for_tag(TAG)
    }

    /// A download that serves `bytes`, counted in `calls`.
    fn serve<'a>(
        bytes: &'a [u8],
        calls: &'a AtomicUsize,
    ) -> impl FnOnce(String, u64) -> std::future::Ready<Result<Vec<u8>, String>> + 'a {
        move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok(bytes.to_vec()))
        }
    }

    /// The first key the index checks.
    fn key_of(found: &(Sha256Digest, Arc<Index>)) -> &str {
        &found.1.checked[0].key
    }

    /// A newer manifest that names no index for the build drops the kept
    /// one: a warm lookup finds nothing, as a cold one does. An older
    /// manifest changes nothing, and with no newer manifest at all
    /// (offline) the list read before stays usable.
    #[test]
    fn a_withdrawn_list_is_gone_warm_and_cold() {
        let dir = tempfile::tempdir().unwrap();
        let p = Sha256Digest::from_bytes([3; 32]);
        let (bytes, entry) = published(dir.path(), &p, "bNoMouseSmoothing");
        let cache = Mutex::new(IndexCache::new());
        let calls = AtomicUsize::new(0);
        let named = manifest(5, Some(&entry), Some(p));

        let found = cold(&cache, &named, serve(&bytes, &calls))
            .unwrap()
            .unwrap();
        assert_eq!(
            (found.0, key_of(&found)),
            (entry.sha256, "bNoMouseSmoothing")
        );
        // Offline: the same list, no download.
        assert_eq!(warm(&cache).unwrap().0, entry.sha256);
        // The same manifest again: read from the session, not downloaded.
        assert!(cold(&cache, &named, serve(&bytes, &calls))
            .unwrap()
            .is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // An older manifest without it (a stale copy) changes nothing.
        assert!(
            cold(&cache, &manifest(4, None, Some(p)), serve(&bytes, &calls))
                .unwrap()
                .is_none()
        );
        assert_eq!(warm(&cache).unwrap().0, entry.sha256);

        // The newer one withdraws it: warm and cold agree there is none.
        let withdrawn = manifest(6, None, Some(p));
        assert!(cold(&cache, &withdrawn, serve(&bytes, &calls))
            .unwrap()
            .is_none());
        assert!(warm(&cache).is_none());
        // The build itself gone from the manifest withdraws it too.
        let cache = Mutex::new(IndexCache::new());
        cold(&cache, &named, serve(&bytes, &calls))
            .unwrap()
            .unwrap();
        let mut other = manifest(7, Some(&entry), Some(p));
        other.stable.tag = "v469g".to_string();
        assert!(cold(&cache, &other, serve(&bytes, &calls))
            .unwrap()
            .is_none());
        assert!(warm(&cache).is_none());
    }

    /// A newer manifest that names another preset or another index for the
    /// same build drops the kept list at once, even when the new one can't
    /// be downloaded; a cold lookup then reads only what the new manifest
    /// names.
    #[test]
    fn a_replaced_list_or_preset_drops_the_old_list_warm_and_cold() {
        let dir = tempfile::tempdir().unwrap();
        let (p, q) = (
            Sha256Digest::from_bytes([3; 32]),
            Sha256Digest::from_bytes([4; 32]),
        );
        let (bytes, entry) = published(dir.path(), &p, "bNoMouseSmoothing");
        let (new_bytes, new_entry) = published(dir.path(), &q, "bAlwaysMouseLook");
        let cache = Mutex::new(IndexCache::new());
        let calls = AtomicUsize::new(0);
        cold(
            &cache,
            &manifest(5, Some(&entry), Some(p)),
            serve(&bytes, &calls),
        )
        .unwrap()
        .unwrap();

        // Same tag, same index, another preset: the old list belongs to the
        // old preset, so it is dropped and read again, and refused.
        let err = cold(
            &cache,
            &manifest(6, Some(&entry), Some(q)),
            serve(&bytes, &calls),
        )
        .unwrap_err();
        assert_eq!(err, IndexError::OtherPreset.to_string());
        assert!(warm(&cache).is_none());

        // The list for the new preset: read and kept.
        let found = cold(
            &cache,
            &manifest(7, Some(&new_entry), Some(q)),
            serve(&new_bytes, &calls),
        )
        .unwrap()
        .unwrap();
        assert_eq!(key_of(&found), "bAlwaysMouseLook");
        assert_eq!(key_of(&warm(&cache).unwrap()), "bAlwaysMouseLook");

        // Another index for the same build and preset, not downloadable
        // now: the kept one is dropped all the same.
        let (_, newer_entry) = published(dir.path(), &q, "bMaxMouseSmoothing");
        let offline =
            |_: String, _: u64| std::future::ready(Err::<Vec<u8>, String>("offline".to_string()));
        let err = cold(&cache, &manifest(8, Some(&newer_entry), Some(q)), offline).unwrap_err();
        assert_eq!(err, "offline");
        assert!(warm(&cache).is_none());
    }

    /// A download that ends after a newer manifest withdrew or replaced its
    /// list fails for the call that started it and is not kept. A newer
    /// manifest that still names the same list changes nothing: the
    /// download is used and kept.
    #[test]
    fn a_download_overtaken_by_a_newer_manifest_fails_and_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (p, q) = (
            Sha256Digest::from_bytes([3; 32]),
            Sha256Digest::from_bytes([4; 32]),
        );
        let (bytes, entry) = published(dir.path(), &p, "bNoMouseSmoothing");
        let (_, other_entry) = published(dir.path(), &p, "bAlwaysMouseLook");
        let started = manifest(5, Some(&entry), Some(p));
        for (newer, kept) in [
            (manifest(6, None, Some(p)), false),
            (manifest(6, Some(&entry), Some(q)), false),
            (manifest(6, Some(&other_entry), Some(p)), false),
            (manifest(6, Some(&entry), Some(p)), true),
        ] {
            let cache = Mutex::new(IndexCache::new());
            let late = |_: String, _: u64| {
                // Another command verifies the newer manifest meanwhile.
                cache.lock().unwrap().note(&newer);
                std::future::ready(Ok(bytes.clone()))
            };
            let answer = cold(&cache, &started, late);
            if kept {
                assert_eq!(answer.unwrap().unwrap().0, entry.sha256);
                assert_eq!(warm(&cache).unwrap().0, entry.sha256);
            } else {
                assert_eq!(answer.unwrap_err(), OVERTAKEN);
                assert!(warm(&cache).is_none());
            }
        }
    }

    /// Serialises the tests that use the session's index ([`INDEX`]).
    static SESSION: Mutex<()> = Mutex::new(());

    /// "Use PG's value" after a newer manifest, verified by any command
    /// ([`note_manifest`], as `fetch_verify` calls it), withdrew or replaced
    /// the list the tab showed writes nothing: the session's index (the one
    /// the import's Apply also takes) is gone. A newer manifest that names
    /// the same list keeps it, and the write goes through.
    #[test]
    fn a_stale_apply_after_a_newer_manifest_writes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serial = SESSION.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (p, q) = (
            Sha256Digest::from_bytes([3; 32]),
            Sha256Digest::from_bytes([4; 32]),
        );
        let (bytes, entry) = published(dir.path(), &p, "bNoMouseSmoothing");
        let calls = AtomicUsize::new(0);
        for (newer, writes) in [
            (manifest(6, None, Some(p)), false),
            (manifest(6, Some(&entry), Some(q)), false),
            (manifest(6, Some(&entry), Some(p)), true),
        ] {
            *INDEX.lock().unwrap_or_else(PoisonError::into_inner) = IndexCache::new();
            let (_game, state_file, root) = installed_game(GAME, USER, None);
            let (digest, index) = cold(
                &INDEX,
                &manifest(5, Some(&entry), Some(p)),
                serve(&bytes, &calls),
            )
            .unwrap()
            .unwrap();
            let shown = check_now(&root, &index, basis(&root, TAG, &digest)).unwrap();
            assert_eq!(shown.flags.len(), 1);
            let asked = shown.basis.unwrap();

            note_manifest(&newer);
            assert_eq!(session_index(TAG).is_some(), writes);
            let one = Pick::One {
                file: "User.ini",
                section: "Engine.PlayerPawn",
                key: "bNoMouseSmoothing",
            };
            if writes {
                let after =
                    use_pg_held(&state_file, &asked, &one, session_index, |_| false).unwrap();
                assert_eq!(after.flags, []);
                assert_eq!(
                    user_ini(&root),
                    USER.replace("bNoMouseSmoothing=False", "bNoMouseSmoothing=True")
                );
            } else {
                for pick in [Pick::All, one] {
                    let err = use_pg_held(&state_file, &asked, &pick, session_index, |_| false)
                        .unwrap_err();
                    assert_eq!(err, "Check your settings again first.");
                }
                assert_eq!(user_ini(&root), USER);
            }
        }
        *INDEX.lock().unwrap_or_else(PoisonError::into_inner) = IndexCache::new();
    }

    /// The tab's refresh checks the settings against the manifest it has
    /// just verified: no manifest request of its own. The list is
    /// downloaded once; the next refresh reads it from the session.
    #[test]
    fn the_settings_check_uses_the_refresh_manifest_and_reads_the_list_once() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (dir, state_file, _root) = installed_game(GAME, USER, None);
        let p = Sha256Digest::from_bytes([3; 32]);
        let (bytes, entry) = published(dir.path(), &p, "bNoMouseSmoothing");
        let m = manifest(5, Some(&entry), Some(p));
        let cache = Mutex::new(IndexCache::new());
        let calls = AtomicUsize::new(0);
        let network = crate::ut99::net_count::now();
        let check = || {
            tauri::async_runtime::block_on(check_against(
                &cache,
                &state_file,
                &m,
                serve(&bytes, &calls),
            ))
            .unwrap()
        };
        let differs = |c: &Ut99SettingsCheck| {
            c.flags
                .iter()
                .map(|f| match f {
                    Flag::Differs { key, .. } | Flag::NotSet { key, .. } => key.clone(),
                    Flag::Renderer { .. } => "renderer".to_string(),
                })
                .collect::<Vec<_>>()
        };
        let first = check();
        assert_eq!(differs(&first), ["bNoMouseSmoothing"]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let again = check();
        assert_eq!(again.flags, first.flags);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the list was downloaded again"
        );
        assert_eq!(
            crate::ut99::net_count::now(),
            network,
            "a request of its own on the way"
        );
    }

    /// An installed game at `<dir>/root/game` with `user_ini` as its
    /// `User.ini`, recorded in the tab's state file in `<dir>`. Returns
    /// (dir, state file, root).
    fn installed_game(
        game_ini: &str,
        user_ini: &str,
        igplus: Option<&str>,
    ) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let system = game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("UnrealTournament.ini"), game_ini).unwrap();
        fs::write(system.join("User.ini"), user_ini).unwrap();
        if let Some(text) = igplus {
            fs::write(system.join("InstaGibPlus.ini"), text).unwrap();
        }
        let record = BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: ["System/UnrealTournament.exe".to_string()]
                .into_iter()
                .collect(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        };
        record.save(&game_dir(&root)).unwrap();
        let state_file = dir.path().join(STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(ncp_host::InstalledBuild {
                tag: "v469f-rc7".to_string(),
                arch: Arch::WindowsAmd64,
                sha256: Sha256Digest::from_bytes([1; 32]),
            });
        })
        .unwrap();
        (dir, state_file, root)
    }

    const GAME: &str = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
        WindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n\
        [D3D11Drv.D3D11RenderDevice]\r\nUseVSync=True\r\nLODBias=0.000000\r\n";

    const USER: &str =
        "[Engine.PlayerPawn]\r\nbNoMouseSmoothing=False\r\nbMaxMouseSmoothing=True\r\nBob=0\r\n";

    fn two_flags() -> Index {
        let mut index = index("bNoMouseSmoothing");
        index.checked.push(Checked {
            key: "bMaxMouseSmoothing".into(),
            value: "False".into(),
            ..index.checked[0].clone()
        });
        index
    }

    const TAG: &str = "v469f-rc7";
    const DIGEST: [u8; 32] = [7; 32];

    /// This session's index for [`TAG`], as the commands look it up.
    fn session(index: &Index) -> impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)> + '_ {
        move |tag| (tag == TAG).then(|| (Sha256Digest::from_bytes(DIGEST), Arc::new(index.clone())))
    }

    /// The flags the tab shows, with their basis.
    fn shown(root: &Path, index: &Index) -> Ut99SettingsCheck {
        check_now(
            root,
            index,
            basis(root, TAG, &Sha256Digest::from_bytes(DIGEST)),
        )
        .unwrap()
    }

    fn user_ini(root: &Path) -> String {
        fs::read_to_string(game_dir(root).join("System/User.ini")).unwrap()
    }

    #[test]
    fn use_pg_changes_exactly_one_line() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let before = shown(&root, &index);
        assert_eq!(before.flags.len(), 2);
        let pick = Pick::One {
            file: "User.ini",
            section: "engine.playerpawn",
            key: "bNoMouseSmoothing",
        };
        let asked = before.basis.unwrap();
        let after = use_pg_held(&state_file, &asked, &pick, session(&index), |_| false).unwrap();
        assert_eq!(after.flags.len(), 1);
        assert_eq!(after.note, None);
        assert_eq!(
            user_ini(&root),
            USER.replace("bNoMouseSmoothing=False", "bNoMouseSmoothing=True")
        );
    }

    /// A game the launcher did not build gets neither the required settings
    /// nor PG's values, and is not checked.
    #[test]
    fn a_game_the_launcher_did_not_build_gets_no_write() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let game_ini = GAME.replace("LODBias=0.000000", "LODBias=2.000000");
        let (_dir, state_file, root) = installed_game(&game_ini, USER, None);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        fs::remove_file(game_dir(&root).join(RECORD_FILE)).unwrap();
        let ini =
            |name: &str| fs::read_to_string(game_dir(&root).join("System").join(name)).unwrap();

        enforce_held(&state_file, |_| false);
        assert_eq!(ini("UnrealTournament.ini"), game_ini);
        let err =
            use_pg_held(&state_file, &asked, &Pick::All, session(&index), |_| false).unwrap_err();
        assert!(err.contains("wasn't made by this launcher"), "{err}");
        assert_eq!(ini("User.ini"), USER);
        assert_eq!(installed(&state_file).unwrap(), None);
    }

    /// A switch (or Reinstall, or going back) that finished between the
    /// flags and the click: the new tree gets no write, the tab a fresh
    /// check and a note.
    #[test]
    fn a_tree_changed_since_the_flags_gets_no_write() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        // The switch: the game folder now holds another tree, with its own
        // build record and its own files.
        let record = BuildRecord::load(&game_dir(&root)).unwrap();
        BuildRecord {
            files: [
                "System/UnrealTournament.exe".to_string(),
                "System/Core.dll".to_string(),
            ]
            .into_iter()
            .collect(),
            ..record
        }
        .save(&game_dir(&root))
        .unwrap();
        let theirs = USER.replace("Bob=0", "Bob=1");
        fs::write(game_dir(&root).join("System/User.ini"), &theirs).unwrap();
        for pick in [
            Pick::All,
            Pick::One {
                file: "User.ini",
                section: "Engine.PlayerPawn",
                key: "bNoMouseSmoothing",
            },
        ] {
            let answer =
                use_pg_held(&state_file, &asked, &pick, session(&index), |_| false).unwrap();
            assert_eq!(answer.note.as_deref(), Some(INSTALL_CHANGED));
            assert_eq!(answer.flags.len(), 2);
            assert_ne!(answer.basis.as_deref(), Some(asked.as_str()));
            assert_eq!(user_ini(&root), theirs);
        }
        // Another build installed: this session has no index for it.
        let record = BuildRecord::load(&game_dir(&root)).unwrap();
        BuildRecord {
            tag: "v469f-rc8".into(),
            ..record
        }
        .save(&game_dir(&root))
        .unwrap();
        let err =
            use_pg_held(&state_file, &asked, &Pick::All, session(&index), |_| false).unwrap_err();
        assert_eq!(err, "Check your settings again first.");
        assert_eq!(user_ini(&root), theirs);
    }

    #[test]
    fn use_pg_for_all_fixes_every_listed_setting_and_adds_a_missing_one() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(
            GAME,
            "[Engine.PlayerPawn]\r\nbMaxMouseSmoothing=True\r\n",
            None,
        );
        let mut index = two_flags();
        index.checked[0].game_default = Some("False".into());
        // And a setting in a section the file lacks.
        index.checked.push(Checked {
            file: SettingsFile::UnrealTournament,
            section: "Engine.Player".into(),
            key: "ConfiguredInternetSpeed".into(),
            value: "100000".into(),
            comment: vec![],
            game_default: Some("10000".into()),
        });
        let asked = shown(&root, &index).basis.unwrap();
        let after =
            use_pg_held(&state_file, &asked, &Pick::All, session(&index), |_| false).unwrap();
        assert_eq!(after.flags, []);
        assert_eq!(
            user_ini(&root),
            "[Engine.PlayerPawn]\r\nbMaxMouseSmoothing=False\r\nbNoMouseSmoothing=True\r\n"
        );
        assert!(
            fs::read_to_string(game_dir(&root).join("System/UnrealTournament.ini"))
                .unwrap()
                .ends_with("[Engine.Player]\r\nConfiguredInternetSpeed=100000\r\n")
        );
    }

    /// The list changed between the check and the click (the game saved its
    /// settings, say): neither "all" nor one setting writes anything, and
    /// the answer is the new list to confirm.
    #[test]
    fn a_list_that_changed_since_the_check_gets_no_write() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let one_flag = USER.replace("bNoMouseSmoothing=False", "bNoMouseSmoothing=True");
        let (_dir, state_file, root) = installed_game(GAME, &one_flag, None);
        let index = two_flags();
        let seen = shown(&root, &index);
        assert_eq!(seen.flags.len(), 1);
        let asked = seen.basis.unwrap();
        fs::write(game_dir(&root).join("System/User.ini"), USER).unwrap();
        let still_listed = Pick::One {
            file: "User.ini",
            section: "Engine.PlayerPawn",
            key: "bMaxMouseSmoothing",
        };
        for pick in [Pick::All, still_listed] {
            let answer =
                use_pg_held(&state_file, &asked, &pick, session(&index), |_| false).unwrap();
            assert_eq!(answer.note.as_deref(), Some(SETTINGS_CHANGED));
            assert_eq!(answer.flags.len(), 2);
            assert_eq!(user_ini(&root), USER);
        }
        // A value that changed, with the same settings listed, is refused too.
        let asked = shown(&root, &index).basis.unwrap();
        fs::write(
            game_dir(&root).join("System/User.ini"),
            USER.replace("bMaxMouseSmoothing=True", "bMaxMouseSmoothing=2"),
        )
        .unwrap();
        let answer =
            use_pg_held(&state_file, &asked, &Pick::All, session(&index), |_| false).unwrap();
        assert_eq!(answer.note.as_deref(), Some(SETTINGS_CHANGED));
        // The list as shown now is written whole.
        let asked = answer.basis.unwrap();
        let after =
            use_pg_held(&state_file, &asked, &Pick::All, session(&index), |_| false).unwrap();
        assert_eq!((after.flags.len(), after.note), (0, None));
    }

    /// One setting is written only while the list the tab showed has it.
    #[test]
    fn a_setting_that_is_not_listed_gets_no_write() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let one_flag = USER.replace("bNoMouseSmoothing=False", "bNoMouseSmoothing=True");
        let (_dir, state_file, root) = installed_game(GAME, &one_flag, None);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        let not_listed = Pick::One {
            file: "User.ini",
            section: "Engine.PlayerPawn",
            key: "bNoMouseSmoothing",
        };
        let err =
            use_pg_held(&state_file, &asked, &not_listed, session(&index), |_| false).unwrap_err();
        assert_eq!(err, "That setting isn't on the list. Check again.");
        assert_eq!(user_ini(&root), one_flag);
    }

    #[test]
    fn use_pg_writes_nothing_while_the_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let before = shown(&root, &index);
        let asked = before.basis.clone().unwrap();
        let after =
            use_pg_held(&state_file, &asked, &Pick::All, session(&index), |_| true).unwrap();
        assert_eq!(
            after.note.as_deref(),
            Some(super::super::install::GAME_RUNNING_CHANGE)
        );
        assert_eq!(after.flags, before.flags);
        assert_eq!(user_ini(&root), USER);
    }

    #[test]
    fn the_renderer_lines_are_not_fixed_here() {
        let flags = [Flag::Renderer {
            game: None,
            windowed: None,
            render: None,
        }];
        assert!(fixable(&flags).is_empty());
    }

    /// Play with no network and no index: the required settings are kept
    /// from the built-in rules, and shown once in the tab.
    #[test]
    fn required_settings_are_kept_offline_and_shown_once() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serial = NOTICES.lock().unwrap_or_else(PoisonError::into_inner);
        let game = GAME.replace("LODBias=0.000000", "LODBias=2.0")
            + "\r\n[VulkanDrv.VulkanRenderDevice]\r\nLODBias=1\r\n";
        // Every key a rule adds when missing is there; netspeed is off.
        let igplus_kept: String = std::iter::once("[ClientSettings]\r\n".to_string())
            .chain(
                force::RULES
                    .iter()
                    .filter(|r| {
                        r.file == ncp_host::ut99::preset::SettingsFile::InstaGibPlus
                            && (!r.add_to.is_empty() || r.key == "bUseOldMouseInput")
                    })
                    .map(|r| format!("{}={}\r\n", r.key, r.value)),
            )
            .collect();
        let igplus = igplus_kept
            .replace("bUseOldMouseInput=False", "bUseOldMouseInput=True")
            .replace("DesiredNetspeed=100000", "DesiredNetspeed=20000");
        let (_dir, _state_file, root) = installed_game(&game, USER, Some(&igplus));
        let here = game_dir(&root);
        take_notice(None);
        // With the game running: nothing.
        enforce_at(&here, true).unwrap();
        let system = here.join("System");
        assert_eq!(
            fs::read_to_string(system.join("UnrealTournament.ini")).unwrap(),
            game
        );
        enforce_at(&here, false).unwrap();
        let ut = fs::read_to_string(system.join("UnrealTournament.ini")).unwrap();
        assert_eq!(ut.matches("LODBias=0.000000").count(), 2);
        assert_eq!(
            fs::read_to_string(system.join("InstaGibPlus.ini")).unwrap(),
            igplus_kept
        );
        let shown = with_notice(Some(&here), Ok(shown(&root, &index("bNoMouseSmoothing"))))
            .unwrap()
            .enforced
            .unwrap();
        assert_eq!(shown.count, 5);
        assert_eq!(
            shown.reasons,
            [
                "Our servers don't allow a blurred texture setting (LODBias above 0).",
                "PG keeps Vulkan's low latency on, for low input lag (VkLowLatency).",
                "Our servers don't allow InstaGibPlus's old rounded mouse input (bUseOldMouseInput).",
                "PG keeps InstaGibPlus's netspeed at 100000 (DesiredNetspeed).",
            ]
        );
        assert_eq!(take_notice(Some(&here)), None);
    }

    /// What was set in one tree is never shown for the tree that replaced
    /// it (a Reinstall, an update, going back).
    #[test]
    fn a_notice_about_a_replaced_tree_is_dropped() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serial = NOTICES.lock().unwrap_or_else(PoisonError::into_inner);
        let game = GAME.replace("LODBias=0.000000", "LODBias=2.0");
        let (_dir, _state_file, root) = installed_game(&game, USER, None);
        let here = game_dir(&root);
        take_notice(None);
        enforce_at(&here, false).unwrap();
        assert!(NOTICE.lock().unwrap().is_some());
        // Another tree switched in: its own build record (another size, so
        // it differs on every file system).
        let record = BuildRecord::load(&here).unwrap();
        fs::remove_file(here.join(RECORD_FILE)).unwrap();
        BuildRecord {
            tag: "v469g-rc10".into(),
            ..record
        }
        .save(&here)
        .unwrap();
        assert_eq!(take_notice(Some(&here)), None);
        // Nothing about it is kept for later either.
        assert_eq!(NOTICE.lock().unwrap().clone(), None);
        // No install at all: nothing shown.
        fs::write(here.join("System/UnrealTournament.ini"), &game).unwrap();
        enforce_at(&here, false).unwrap();
        assert_eq!(take_notice(None), None);
    }

    /// Serialises the tests that use the notice.
    static NOTICES: Mutex<()> = Mutex::new(());

    /// A settings file whose text does not decode: a UTF-16 BOM with an
    /// unpaired surrogate after it.
    const DAMAGED: &[u8] = b"\xFF\xFE[\x00A\x00]\x00\r\x00\n\x00X\x00=\x00\x00\xD8\r\x00\n\x00";

    /// A damaged file the required settings cover is never "nothing to
    /// change": Play stops with a message naming the file and its Restore
    /// button, and the file keeps its bytes.
    #[test]
    fn a_damaged_file_stops_play_and_keeps_its_bytes() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for name in ["InstaGibPlus.ini", "UnrealTournament.ini"] {
            let (_dir, _state_file, root) = installed_game(GAME, USER, None);
            let path = game_dir(&root).join("System").join(name);
            fs::write(&path, DAMAGED).unwrap();
            let err = enforce_at(&game_dir(&root), false).unwrap_err();
            assert!(err.contains(name), "{err}");
            assert!(err.contains("Restore PG settings"), "{err}");
            assert!(err.contains("won't start"), "{err}");
            assert_eq!(fs::read(&path).unwrap(), DAMAGED);
        }
    }

    /// A damaged file is never reported as matching, and "Use PG's value"
    /// writes nothing into it.
    #[test]
    fn a_damaged_file_is_never_reported_as_matching() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let path = game_dir(&root).join("System/User.ini");
        fs::write(&path, DAMAGED).unwrap();
        let index = two_flags();
        let check = shown(&root, &index);
        assert!(check.flags.is_empty() && check.basis.is_none());
        let why = check.unavailable.unwrap();
        assert!(
            why.contains("User.ini") && why.contains("weren't checked"),
            "{why}"
        );
        assert!(why.contains("Restore PG settings"), "{why}");

        let asked = basis(&root, TAG, &Sha256Digest::from_bytes(DIGEST));
        let one = Pick::One {
            file: "User.ini",
            section: "Engine.PlayerPawn",
            key: "bNoMouseSmoothing",
        };
        for pick in [Pick::All, one] {
            let answer =
                use_pg_held(&state_file, &asked, &pick, session(&index), |_| false).unwrap();
            assert!(answer.unavailable.is_some());
        }
        assert_eq!(fs::read(&path).unwrap(), DAMAGED);
    }

    /// A value in quotes with blanks after it is read as the game reads it
    /// (blanks off, then the quotes): the required settings keep
    /// `LODBias="-1"`, the check does not flag `UseVSync="True"`, "Use PG's
    /// value" for all has nothing to set, and no byte of the file changes.
    #[test]
    fn a_quoted_value_with_blanks_after_it_is_neither_flagged_nor_rewritten() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serial = NOTICES.lock().unwrap_or_else(PoisonError::into_inner);
        let game = GAME
            .replace("UseVSync=True", "UseVSync=\"True\"  ")
            .replace("LODBias=0.000000", "LODBias=\"-1\"  ");
        let (_dir, state_file, root) = installed_game(&game, USER, None);
        let path = game_dir(&root).join("System/UnrealTournament.ini");
        take_notice(None);

        enforce_held(&state_file, |_| false);
        assert_eq!(take_notice(Some(&game_dir(&root))), None);
        assert_eq!(fs::read_to_string(&path).unwrap(), game);

        let index = Index {
            checked: vec![Checked {
                file: SettingsFile::UnrealTournament,
                section: "D3D11Drv.D3D11RenderDevice".into(),
                key: "UseVSync".into(),
                value: "True".into(),
                comment: vec![],
                game_default: None,
            }],
            forced: vec![],
            known: vec![],
        };
        let check = shown(&root, &index);
        assert_eq!(check.flags, []);
        let asked = check.basis.unwrap();
        let answer =
            use_pg_held(&state_file, &asked, &Pick::All, session(&index), |_| false).unwrap();
        assert_eq!((answer.flags, answer.note), (vec![], None));
        assert_eq!(fs::read_to_string(&path).unwrap(), game);
    }

    #[test]
    fn the_practice_session_is_put_back_only_with_the_game_closed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let game = format!("{GAME}\r\n[UTMenu.UTMenuBotmatchCW]\r\nGameType=AimTrainer.ATGame\r\nMap=DM-Agony.unr\r\n");
        let (_dir, _state_file, root) = installed_game(&game, USER, None);
        let path = game_dir(&root).join("System/UnrealTournament.ini");
        practice_at(&root, true);
        assert_eq!(fs::read_to_string(&path).unwrap(), game);
        practice_at(&root, false);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            game.replace("AimTrainer.ATGame", "Botpack.DeathMatchPlus")
                .replace("DM-Agony.unr", "DM-Deck16][.unr")
        );
    }

    #[test]
    fn only_an_installed_build_in_a_game_the_launcher_built_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let write = |path: Option<PathBuf>, tag: Option<&str>| {
            let state = ncp_host::Ut99State {
                install_path: path,
                installed_build: tag.map(|tag| ncp_host::InstalledBuild {
                    tag: tag.to_string(),
                    arch: Arch::WindowsAmd64,
                    sha256: Sha256Digest::from_bytes([3; 32]),
                }),
                ..ncp_host::Ut99State::default()
            };
            ncp_host::ut99::state::write(&state_file, &state).unwrap();
        };
        let root = dir.path().join("root");
        write(Some(root.clone()), Some("v469f-rc7"));
        assert_eq!(installed(&state_file).unwrap(), None, "no folder");
        fs::create_dir_all(game_dir(&root)).unwrap();
        assert_eq!(installed(&state_file).unwrap(), None, "no record");
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([3; 32]),
            files: Default::default(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(&game_dir(&root))
        .unwrap();
        write(Some(root.clone()), None);
        assert_eq!(installed(&state_file).unwrap(), None, "no build");
        write(Some(root.clone()), Some("v469f-rc7"));
        assert_eq!(
            installed(&state_file).unwrap(),
            Some((root, "v469f-rc7".to_string()))
        );
    }

    /// The launcher kept a required setting with the session holding no
    /// settings list (a cold start offline): the notice still comes with
    /// the local answer, which keeps the last check on screen.
    #[test]
    fn a_cold_offline_correction_is_shown_without_a_list() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serial = NOTICES.lock().unwrap_or_else(PoisonError::into_inner);
        let game = GAME.replace("LODBias=0.000000", "LODBias=2.0");
        let (_dir, _state_file, root) = installed_game(&game, USER, None);
        let here = game_dir(&root);
        take_notice(None);
        enforce_at(&here, false).unwrap();
        let answer = local_answer(Some(&here), None);
        assert_eq!(answer.check, None);
        assert_eq!(
            answer.enforced.map(|e| e.reasons),
            Some(vec![
                "Our servers don't allow a blurred texture setting (LODBias above 0).".to_string()
            ])
        );
        assert_eq!(take_notice(Some(&here)), None);
    }

    /// [`two_flags`] in `User.ini` and D3D11's vertical sync in
    /// `UnrealTournament.ini`, written in that order.
    fn vsync_too() -> Index {
        let mut index = two_flags();
        index.checked.push(Checked {
            file: SettingsFile::UnrealTournament,
            section: "D3D11Drv.D3D11RenderDevice".into(),
            key: "UseVSync".into(),
            value: "False".into(),
            comment: vec![],
            game_default: None,
        });
        index
    }

    /// A check whose answer is late (it ran beside the longer survey of PG's
    /// files) began before a "Use PG's value" that fixed vertical sync: the
    /// write's answer is newer, so the late one never replaces it.
    #[test]
    fn a_check_that_began_before_a_fix_is_older_than_the_fix() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The local check keeps the required settings under the install slot.
        let _turn = super::super::install::slot_turn();
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = vsync_too();
        let late = settings_check_local(&state_file, session(&index))
            .unwrap()
            .unwrap();
        assert_eq!(late.flags.len(), 3);
        let pick = Pick::One {
            file: "UnrealTournament.ini",
            section: "D3D11Drv.D3D11RenderDevice",
            key: "UseVSync",
        };
        let asked = late.basis.clone().unwrap();
        let fixed = use_pg_held(&state_file, &asked, &pick, session(&index), |_| false).unwrap();
        assert_eq!(fixed.flags.len(), 2);
        assert!(fixed.revision > late.revision);
        let again = settings_check_local(&state_file, session(&index))
            .unwrap()
            .unwrap();
        assert!(again.revision > fixed.revision);
        assert!(shown(&root, &index).flags.len() == 2);
    }

    /// "Use PG's value for all" whose second file can't be written (on
    /// Windows, a file the game or another program holds): the answer
    /// keeps the error and lists what is left, so the settings already
    /// written are not shown as still to change.
    #[test]
    fn a_partial_use_pg_for_all_lists_what_is_left_and_keeps_the_error() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = vsync_too();
        let asked = shown(&root, &index).basis.unwrap();
        let locked = "UnrealTournament.ini is in use by another program.";
        // Writes User.ini, then stops at the second file.
        let write = |edits: &[Edit<'_>]| {
            let first: Vec<Edit<'_>> = edits
                .iter()
                .filter(|e| e.file == SettingsFile::User)
                .cloned()
                .collect();
            assert!(first.len() < edits.len());
            write_installed(&state_file, &first, |_| false)?;
            Err(locked.to_string())
        };
        let after = use_pg_files(&state_file, &asked, &Pick::All, session(&index), write).unwrap();
        assert_eq!(after.note.as_deref(), Some(locked));
        let left: Vec<&str> = after
            .flags
            .iter()
            .map(|f| match f {
                Flag::Differs { key, .. } | Flag::NotSet { key, .. } => key.as_str(),
                Flag::Renderer { .. } => "renderer",
            })
            .collect();
        assert_eq!(left, ["UseVSync"]);
        // The fresh list can be used as it is.
        assert_eq!(after.basis, shown(&root, &index).basis);
    }

    /// A check that reads the files while "Use PG's value for all" writes
    /// (a refresh does not wait for the write) reads the old values: the
    /// write's answer, whole or partial, is read after the write and is
    /// newer, so the tab keeps it whichever answer comes first.
    #[test]
    fn a_check_read_during_the_write_is_older_than_the_write_s_answer() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for partial in [false, true] {
            let (_dir, state_file, root) = installed_game(GAME, USER, None);
            let index = vsync_too();
            let asked = shown(&root, &index).basis.unwrap();
            let during = std::cell::RefCell::new(None);
            let write = |edits: &[Edit<'_>]| {
                let revision = next_revision();
                *during.borrow_mut() = Some(shown(&root, &index).at(revision));
                let some: Vec<Edit<'_>> = edits
                    .iter()
                    .filter(|e| !partial || e.file == SettingsFile::User)
                    .cloned()
                    .collect();
                write_installed(&state_file, &some, |_| false)?;
                if partial {
                    Err("UnrealTournament.ini is in use by another program.".to_string())
                } else {
                    Ok(())
                }
            };
            let after =
                use_pg_files(&state_file, &asked, &Pick::All, session(&index), write).unwrap();
            let during = during.into_inner().unwrap();
            let left = usize::from(partial);
            assert_eq!(
                (during.flags.len(), after.flags.len()),
                (3, left),
                "{partial}"
            );
            assert!(after.revision > during.revision, "{partial}");
        }
    }

    /// "Use PG's value for all" writes `User.ini`, stops at the second file
    /// and then can't read it again: the answer says the settings weren't
    /// checked, keeps the error, offers nothing to click and is newer than
    /// any check before it.
    #[test]
    fn a_partial_use_pg_whose_files_cant_be_read_again_says_so_and_keeps_the_error() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = vsync_too();
        let asked = shown(&root, &index).basis.unwrap();
        let locked = "UnrealTournament.ini is in use by another program.";
        let game_ini = game_dir(&root).join("System/UnrealTournament.ini");
        let earlier = next_revision();
        let write = |edits: &[Edit<'_>]| {
            let first: Vec<Edit<'_>> = edits
                .iter()
                .filter(|e| e.file == SettingsFile::User)
                .cloned()
                .collect();
            write_installed(&state_file, &first, |_| false)?;
            // The file now fails to read.
            fs::remove_file(&game_ini).unwrap();
            fs::create_dir(&game_ini).unwrap();
            Err(locked.to_string())
        };
        let after = use_pg_files(&state_file, &asked, &Pick::All, session(&index), write).unwrap();
        assert_eq!(after.unavailable.as_deref(), Some(NOT_READ_AFTER));
        assert_eq!(after.note.as_deref(), Some(locked));
        assert!(after.flags.is_empty());
        assert_eq!(after.basis, None);
        assert!(after.revision > earlier);
        assert_ne!(user_ini(&root), USER);
    }

    /// A backup plan at `stamp` keeping 20, the free space `free`.
    fn backup_plan<'a>(
        stamp: &'a str,
        free: &'a dyn Fn(&Path) -> Option<u64>,
    ) -> ncp_host::ut99::backup::Plan<'a> {
        ncp_host::ut99::backup::Plan {
            now: chrono::Utc::now(),
            stamp,
            limit: &|| 20,
            free,
            keys: None,
        }
    }

    fn step_of(state_file: &Path, root: &Path) -> Option<String> {
        state::read(state_file)
            .unwrap()
            .settings_step(root)
            .map(str::to_string)
    }

    #[test]
    fn use_pg_for_all_backs_up_the_files_as_they_were_and_is_the_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        let room = |_: &Path| None;
        let plan = backup_plan("20261220-120000", &room);
        let done =
            use_pg_all_held(&state_file, &asked, Some(&plan), session(&index), |_| false).unwrap();
        let id = done.taken.backup.clone().expect("a backup");
        assert_ne!(user_ini(&root), USER, "written");
        // The backup holds the files as they were before the first write.
        let copy = ncp_host::ut99::backup::backups_dir(&root)
            .join(&id)
            .join("System/User.ini");
        assert_eq!(fs::read_to_string(copy).unwrap(), USER);
        let listed = ncp_host::ut99::backup::list(&root).unwrap();
        assert_eq!(
            listed[0].meta.reason,
            ncp_host::ut99::backup::Reason::UsePgAll
        );
        assert_eq!(step_of(&state_file, &root), Some(id));
    }

    #[test]
    fn use_pg_for_all_without_a_backup_takes_none_and_clears_the_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        state::update(&state_file, |s| {
            s.set_settings_step(&root, Some("20261219-100000".into()));
        })
        .unwrap();
        let done = use_pg_all_held(&state_file, &asked, None, session(&index), |_| false).unwrap();
        assert_eq!(done.taken.backup, None);
        assert_ne!(user_ini(&root), USER, "written");
        assert!(!ncp_host::ut99::backup::backups_dir(&root).exists());
        assert_eq!(step_of(&state_file, &root), None);
    }

    #[test]
    fn use_pg_for_all_with_too_little_space_writes_nothing_and_keeps_the_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        state::update(&state_file, |s| {
            s.set_settings_step(&root, Some("20261219-100000".into()));
        })
        .unwrap();
        let tight = |_: &Path| Some(512 * 1024);
        let plan = backup_plan("20261220-120000", &tight);
        let done =
            use_pg_all_held(&state_file, &asked, Some(&plan), session(&index), |_| false).unwrap();
        let note = done.check.note.expect("the refusal");
        assert!(
            note.starts_with("There isn't enough free disk space"),
            "{note}"
        );
        assert_eq!(done.taken.backup, None);
        assert_eq!(user_ini(&root), USER);
        assert_eq!(
            step_of(&state_file, &root).as_deref(),
            Some("20261219-100000")
        );
    }

    /// A probe for "Use PG's value for all" that runs `meddle` at its
    /// second look: the boundary's look again right before the first
    /// write, after the backup and the planning.
    fn meddling_at_the_write(meddle: impl Fn()) -> impl Fn(&Path) -> bool {
        let looks = std::cell::Cell::new(0);
        move |_| {
            looks.set(looks.get() + 1);
            if looks.get() == 2 {
                meddle();
            }
            false
        }
    }

    /// The settings file `name` turned into a folder: it can't be replaced.
    fn unwritable(root: &Path, name: &str) {
        let path = game_dir(root).join("System").join(name);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
    }

    const EARLIER: &str = "20261219-100000";

    fn with_earlier_step(state_file: &Path, root: &Path) {
        state::update(state_file, |s| {
            s.set_settings_step(root, Some(EARLIER.into()));
        })
        .unwrap();
    }

    /// A save of a setting the list names, made while old backups are
    /// deleted (after the backup's copy), is not in the backup: it is never
    /// written over, and nothing was saved.
    #[test]
    fn a_save_made_while_old_backups_are_deleted_survives_use_pg_for_all() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        with_earlier_step(&state_file, &root);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        let saved = USER.replace("bMaxMouseSmoothing=True", "bMaxMouseSmoothing=1");
        let user = game_dir(&root).join("System/User.ini");
        let limit = || {
            fs::write(&user, &saved).unwrap();
            20
        };
        let room = |_: &Path| None;
        let plan = ncp_host::ut99::backup::Plan {
            limit: &limit,
            ..backup_plan("20261220-120000", &room)
        };
        let done =
            use_pg_all_held(&state_file, &asked, Some(&plan), session(&index), |_| false).unwrap();
        assert_eq!(user_ini(&root), saved, "the newer save is kept");
        assert!(done.written.is_empty());
        let note = done.check.note.expect("why nothing was saved");
        assert!(note.starts_with("User.ini changed"), "{note}");
        let id = done.taken.backup.expect("the backup stays listed");
        let copy = ncp_host::ut99::backup::backups_dir(&root)
            .join(&id)
            .join("System/User.ini");
        assert_eq!(fs::read_to_string(copy).unwrap(), USER);
        assert_eq!(step_of(&state_file, &root).as_deref(), Some(EARLIER));
    }

    /// The first file can't be written: nothing changed, so the earlier step
    /// stays, with and without a backup.
    #[test]
    fn use_pg_for_all_stopped_at_the_first_file_keeps_the_earlier_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for backed in [true, false] {
            let (_dir, state_file, root) = installed_game(GAME, USER, None);
            with_earlier_step(&state_file, &root);
            let index = vsync_too();
            let asked = shown(&root, &index).basis.unwrap();
            let room = |_: &Path| None;
            let plan = backup_plan("20261220-120000", &room);
            let probe = meddling_at_the_write(|| unwritable(&root, "User.ini"));
            let done = use_pg_all_held(
                &state_file,
                &asked,
                backed.then_some(&plan),
                session(&index),
                probe,
            )
            .unwrap();
            assert!(done.written.is_empty(), "{backed}");
            assert_eq!(done.taken.backup.is_some(), backed);
            assert!(done.check.note.is_some(), "{backed}");
            assert!(
                !fs::read_to_string(game_dir(&root).join("System/UnrealTournament.ini"))
                    .unwrap()
                    .contains("UseVSync=False")
            );
            assert_eq!(
                step_of(&state_file, &root).as_deref(),
                Some(EARLIER),
                "{backed}"
            );
        }
    }

    /// The second file can't be written: the first was, so the answer
    /// names it, the step is this one (its backup, or none), and the
    /// sentence doesn't say nothing was saved.
    #[test]
    fn use_pg_for_all_stopped_at_the_second_file_names_the_first_and_is_the_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for backed in [true, false] {
            let (_dir, state_file, root) = installed_game(GAME, USER, None);
            with_earlier_step(&state_file, &root);
            let index = vsync_too();
            let asked = shown(&root, &index).basis.unwrap();
            let room = |_: &Path| None;
            let plan = backup_plan("20261220-120000", &room);
            let probe = meddling_at_the_write(|| unwritable(&root, "UnrealTournament.ini"));
            let done = use_pg_all_held(
                &state_file,
                &asked,
                backed.then_some(&plan),
                session(&index),
                probe,
            )
            .unwrap();
            assert_eq!(done.written, ["User.ini"], "{backed}");
            assert_ne!(user_ini(&root), USER);
            let note = done.check.note.expect("the error");
            assert!(note.ends_with("User.ini was saved."), "{note}");
            assert!(!note.contains("nothing was saved"), "{note}");
            assert_eq!(
                step_of(&state_file, &root),
                done.taken.backup.clone(),
                "{backed}"
            );
            assert_eq!(done.taken.backup.is_some(), backed);
        }
    }

    /// The step's record can't be written before the first file: nothing
    /// is written and the earlier step stays.
    #[test]
    fn use_pg_for_all_whose_step_cant_be_recorded_writes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        with_earlier_step(&state_file, &root);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        let room = |_: &Path| None;
        let plan = backup_plan("20261220-120000", &room);
        state::refuse_writes(
            &state_file,
            Some(|before, after| before.pending_step.is_none() && after.pending_step.is_some()),
        );
        let done =
            use_pg_all_held(&state_file, &asked, Some(&plan), session(&index), |_| false).unwrap();
        state::refuse_writes(&state_file, None);
        assert_eq!(user_ini(&root), USER);
        assert!(done.written.is_empty());
        let note = done.check.note.expect("why");
        assert!(note.ends_with("so nothing was changed."), "{note}");
        assert_eq!(step_of(&state_file, &root).as_deref(), Some(EARLIER));
    }

    /// The files are written but the step can't be settled (a state file
    /// that can't be written, or the launcher stopping right then): the
    /// answer keeps the files and the backup and adds a note; Undo offers
    /// this step's backup, never the earlier one, also after a restart. It
    /// edits settings in its files, so PG's values owed to them stay owed.
    #[test]
    fn use_pg_for_all_whose_step_cant_be_settled_still_offers_its_own_backup() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        with_earlier_step(&state_file, &root);
        let index = two_flags();
        let asked = shown(&root, &index).basis.unwrap();
        let room = |_: &Path| None;
        let plan = backup_plan("20261220-120000", &room);
        state::refuse_writes(
            &state_file,
            Some(|before, after| before.pending_step.is_some() && after.pending_step.is_none()),
        );
        let done =
            use_pg_all_held(&state_file, &asked, Some(&plan), session(&index), |_| false).unwrap();
        state::refuse_writes(&state_file, None);
        assert_eq!(done.written, ["User.ini"]);
        assert_eq!(done.check.note, None);
        let id = done.taken.backup.clone().expect("a backup");
        assert!(
            done.taken
                .notes
                .iter()
                .any(|n| n.starts_with("The launcher couldn't note this change")),
            "{:?}",
            done.taken.notes
        );
        assert_eq!(step_of(&state_file, &root).as_deref(), Some(id.as_str()));
        // The next start puts the install in order: the step is settled.
        super::super::install::installed_root(&state_file).unwrap();
        let s = state::read(&state_file).unwrap();
        assert!(s.pending_step.is_none());
        assert_eq!(s.settings_step(&root), Some(id.as_str()));
        assert!(!super::super::backup::RETIRED
            .lock()
            .unwrap()
            .iter()
            .any(|(f, _)| f == &state_file));
    }
}
