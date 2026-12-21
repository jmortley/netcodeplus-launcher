//! The UT99 tab's "Settings from another UT99" card
//! ([`ncp_host::ut99::import`]).
//!
//! - [`ut99_import_scan`]: read another UT99 folder the player picked and
//!   show what would come over. Reads only, so it needs no install slot;
//!   the install must be the launcher's, the game closed, and the settings
//!   index of the installed build known (downloaded once per session).
//! - [`ut99_import_apply`]: write exactly the rows the player saw, with the
//!   install slot held, the game checked closed before the checks, right
//!   before the first write and right before the first settings file; first
//!   a settings backup ([`ncp_host::ut99::backup`]) when the tab asks for
//!   one. An import that changed the settings files is the latest settings
//!   step ([`super::backup`]).
//!
//! The log gets one line per list and import: counts, file names and
//! folders, never a value (binds hold chat lines).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{Local, Utc};
use ncp_host::ut99::backup::Plan as BackupPlan;
use ncp_host::ut99::boundary::{Door, Ownership};
use ncp_host::ut99::check::{Client, Index};
use ncp_host::ut99::import::apply::{self, Applied, ChoiceView, Pick, Progress, Request, Unticked};
use ncp_host::ut99::import::plan::{self, Context, Plan, Preview, Reserved, Target};
use ncp_host::ut99::import::{export, read, unpack, ImportError};
use ncp_host::ut99::owner;
use ncp_host::ut99::switch::game_dir;
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::AppHandle;

use super::install::{
    current_status, game_running_at, installed_root, InstallSlot, Ut99Status, NOT_INSTALLED,
};
use super::process::game_running_in;
use super::{check, content, state};

/// What the tab says when the settings index can't be had.
const OFFLINE: &str = "Bringing settings over needs PG's settings list for your game version. Connect to the internet and try again.";

/// What the tab says when the manifest names no settings index.
const NOT_PUBLISHED: &str =
    "PG's settings list for your game version isn't out yet, so settings can't be brought over.";

/// Added to the error of an import that stopped once it may have changed a
/// settings file, when it took a backup first. The host's error names the
/// files already written.
const PART_WAY: &str = "Your settings from before the import are saved as a backup: click Restore on it under Settings backups to put them back.";

/// [`PART_WAY`] for an import that took no backup.
const PART_WAY_UNSAVED: &str =
    "There is no backup of your settings from before this import, so it can't be undone.";

/// Added to the error of an import that took a backup and then stopped
/// before it changed a settings file.
const BACKUP_MADE: &str =
    "A backup of your settings was made first. It is listed under Show backups.";

/// The sentence naming the crosshair and hit sound files an import copied
/// into the game before it stopped (`Folder/Name`); they stay.
fn copied_sentence(copied: &[String]) -> String {
    match copied {
        [one] => format!("{one} was already copied into the game and stays there."),
        [rest @ .., last] => format!(
            "{} and {last} were already copied into the game and stay there.",
            rest.join(", ")
        ),
        [] => String::new(),
    }
}

/// What kind of refusal Import's error is, for the tab to act on without
/// reading the sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ut99ImportRefusalKind {
    /// The list changed since it was shown: it has to be read again.
    Changed,
    /// The only rows sent have a question with no answer.
    Unanswered,
    /// Anything else; the sentence says what.
    Other,
}

/// Why Import did nothing or stopped: the sentence the tab shows and its
/// kind, and what it did before it stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ut99ImportRefusal {
    /// What kind of refusal.
    pub kind: Ut99ImportRefusalKind,
    /// The sentence for the tab.
    pub message: String,
    /// What the import did before it stopped.
    #[serde(flatten)]
    pub done: Box<Ut99ImportSoFar>,
}

/// What an import did before it stopped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99ImportSoFar {
    /// The settings backup it took; `None`: none.
    pub backup: Option<String>,
    /// Older backups deleted to keep the limit when it was taken.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// The settings files it wrote.
    pub written: Vec<String>,
}

impl From<String> for Ut99ImportRefusal {
    fn from(message: String) -> Self {
        Self {
            kind: Ut99ImportRefusalKind::Other,
            message,
            done: Box::default(),
        }
    }
}

impl From<ImportError> for Ut99ImportRefusal {
    fn from(e: ImportError) -> Self {
        let kind = match e {
            ImportError::Changed => Ut99ImportRefusalKind::Changed,
            ImportError::Unanswered => Ut99ImportRefusalKind::Unanswered,
            _ => Ut99ImportRefusalKind::Other,
        };
        Self {
            kind,
            ..Self::from(e.to_string())
        }
    }
}

/// A list the card showed: what Import, Open the folder and closing it act
/// on, by its id.
#[derive(Debug, Clone)]
struct Shown {
    /// Its id, sent back by the card.
    id: u64,
    /// The folder it was read from.
    picked: PathBuf,
    /// The export file unpacked for it, by its id; `None` for a folder.
    unpacked: Option<u64>,
    /// The settings list of the build it was made with.
    index: Sha256Digest,
    /// The list, with the packs it copies.
    plan: Plan,
}

/// The lists the card asked for: the one it shows, and the export files
/// unpacked for one. Ids count up; a list read later replaces an earlier
/// one, never the other way round.
#[derive(Debug, Default)]
struct Lists {
    /// The last id given out.
    last: u64,
    /// Export files unpacked and not removed yet, by id.
    unpacked: Vec<(u64, PathBuf)>,
    /// The list the card shows.
    shown: Option<Shown>,
}

impl Lists {
    const fn new() -> Self {
        Self {
            last: 0,
            unpacked: Vec::new(),
            shown: None,
        }
    }

    /// A new id, for a list being read or a file unpacked.
    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Note the export file unpacked into `folder`; returns its id.
    fn add_unpacked(&mut self, folder: PathBuf) -> u64 {
        let id = self.next();
        self.unpacked.push((id, folder));
        id
    }

    /// The folder of the unpacked export file `id`, while it is there.
    fn unpacked_folder(&self, id: u64) -> Option<PathBuf> {
        self.unpacked
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, f)| f.clone())
    }

    /// Take the unpacked export file `id` out, unless the list shown was
    /// read from it; returns its folder, to remove.
    fn retire(&mut self, id: u64) -> Option<PathBuf> {
        if self.shown.as_ref().and_then(|s| s.unpacked) == Some(id) {
            return None;
        }
        let at = self.unpacked.iter().position(|(i, _)| *i == id)?;
        Some(self.unpacked.remove(at).1)
    }

    /// The list `shown` was read: it is shown when no later list is and the
    /// export file it was read from is still there. Returns whether it is,
    /// and the folders to remove: the export file of the list it replaces,
    /// or its own when it isn't shown.
    fn accept(&mut self, shown: Shown) -> (bool, Vec<PathBuf>) {
        let later = self.shown.as_ref().is_some_and(|s| s.id > shown.id);
        let gone = shown
            .unpacked
            .is_some_and(|u| self.unpacked_folder(u).is_none());
        if later || gone {
            return (
                false,
                shown
                    .unpacked
                    .and_then(|u| self.retire(u))
                    .into_iter()
                    .collect(),
            );
        }
        let before = self.shown.replace(shown).and_then(|s| s.unpacked);
        (
            true,
            before.and_then(|u| self.retire(u)).into_iter().collect(),
        )
    }

    /// The list or the unpacked export file `id` was closed: the list is no
    /// longer shown, and its export file, or that file, is removed. Returns
    /// the folders to remove.
    fn close(&mut self, id: u64) -> Vec<PathBuf> {
        if self.shown.as_ref().is_some_and(|s| s.id == id) {
            let unpacked = self.shown.take().and_then(|s| s.unpacked);
            return unpacked.and_then(|u| self.retire(u)).into_iter().collect();
        }
        self.retire(id).into_iter().collect()
    }

    /// The list `id`, while the card shows it.
    fn shown(&self, id: u64) -> Option<Shown> {
        self.shown.as_ref().filter(|s| s.id == id).cloned()
    }
}

/// The card's lists ([`Lists`]).
static LISTS: Mutex<Lists> = Mutex::new(Lists::new());

fn lists() -> std::sync::MutexGuard<'static, Lists> {
    LISTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the card says when it acts on a list it no longer shows.
const NOT_SHOWN: &str = "That list was closed. Choose the folder or file again.";

/// What Import did.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99ImportDone {
    /// The tab's status afterwards; `None` when it couldn't be read (the
    /// import itself is done; [`Self::status_warning`] says so and the tab
    /// reads it again).
    pub status: Option<Ut99Status>,
    /// The sentence about the status that couldn't be read after the
    /// import; `None` when it was read.
    pub status_warning: Option<String>,
    /// The settings backup taken first; `None` when the tab asked for none.
    pub backup: Option<String>,
    /// When that backup was made, RFC 3339 in UTC as the backups list says
    /// it; `None` without one.
    pub backup_at: Option<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// How many settings it wrote.
    pub settings: usize,
    /// Sentences about what an answer did and what was left out.
    pub lines: Vec<String>,
}

/// What Import answers once it ran (`applied`), with its backup (if any)
/// made at `at`, and the tab's status read by `status` after a written
/// import: a status that can't be read is a warning beside the import,
/// never in place of it.
fn import_done(
    applied: Result<Applied, Ut99ImportRefusal>,
    at: chrono::DateTime<Utc>,
    status: impl FnOnce() -> Result<Ut99Status, String>,
) -> Result<Ut99ImportDone, Ut99ImportRefusal> {
    let applied = applied?;
    let (status, status_warning) = match status() {
        Ok(status) => (Some(status), None),
        Err(e) => {
            tracing::warn!(error = %e, "settings import: done, but the status couldn't be read after it");
            (None, Some(status_unread(&e)))
        }
    };
    Ok(Ut99ImportDone {
        status,
        status_warning,
        backup_at: applied
            .backup
            .as_ref()
            .map(|_| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        backup: applied.backup,
        pruned: applied.pruned,
        notes: applied.notes,
        settings: applied.settings,
        lines: applied.lines,
    })
}

/// The sentence for an import that is done when the tab's status couldn't
/// be read after it (`e`).
pub(super) fn status_unread(e: &str) -> String {
    format!(
        "The import is done, but the launcher couldn't check the game afterwards ({}).",
        e.trim_end_matches('.')
    )
}

/// The installed root and build tag, proved the launcher's. Reads only.
fn installed_tree(state_file: &Path) -> Result<(PathBuf, String), String> {
    let ut99 = state::read(state_file)?;
    let root = ut99.install_path.ok_or(NOT_INSTALLED)?;
    let tag = ut99.installed_build.ok_or(NOT_INSTALLED)?.tag;
    owner::installed(&root).map_err(|e| e.to_string())?;
    Ok((root, tag))
}

/// The names a copied pack may not take, from the content index verified
/// for the game in `game`; `None` before one is.
fn reserved_for(game: &Path) -> Option<Reserved> {
    content::with_index(game, |index| {
        index.map(|i| Reserved::new(i.files.iter().map(|f| f.path.as_str())))
    })
}

/// The index of `found` with its digest, or the sentence for the tab.
fn index_or_refusal(
    found: Result<Option<(Sha256Digest, Arc<Index>)>, String>,
) -> Result<(Sha256Digest, Arc<Index>), String> {
    match found {
        Ok(Some(found)) => Ok(found),
        Ok(None) => Err(NOT_PUBLISHED.into()),
        // The list changed under the download: say so, the connection is fine.
        Err(e) if e == super::check::OVERTAKEN => Err(e),
        Err(e) => {
            tracing::warn!(error = %e, "settings import: no settings index");
            Err(OFFLINE.into())
        }
    }
}

/// Claim the install slot, then make sure the game is closed.
fn claim(game_running: impl FnOnce() -> bool) -> Result<InstallSlot, String> {
    let slot = InstallSlot::claim()?;
    if game_running() {
        return Err(ImportError::GameRunning.to_string());
    }
    Ok(slot)
}

/// The list for the other folder `picked` and the install at `root`.
fn scan_held(
    root: &Path,
    picked: &Path,
    index: &Index,
    reserved: Option<&Reserved>,
    game_running: impl FnOnce() -> bool,
) -> Result<Plan, String> {
    if game_running() {
        return Err(ImportError::GameRunning.to_string());
    }
    owner::installed(root).map_err(|e| e.to_string())?;
    let old = read::read_folder(picked, root).map_err(|e| ImportError::Folder(e).to_string())?;
    let target = Target::load(&game_dir(root))?;
    let plan = plan::build(&old, &target, &Context { index, reserved });
    let p = &plan.preview;
    tracing::info!(
        source = %picked.display(),
        files = p.found.len(),
        unread = p.unread.len(),
        groups = %group_counts(p.groups.iter().map(|g| (g.label, g.rows.len()))),
        kept = p.kept.len(),
        packs = plan.packs.len(),
        "settings import: list made"
    );
    Ok(plan)
}

/// `label=count` pairs for the log.
fn group_counts<'a>(groups: impl Iterator<Item = (&'a str, usize)>) -> String {
    groups
        .map(|(label, n)| format!("{label}={n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A list as the card gets it: its id, sent back by every action on it.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99ImportList {
    /// The list's id.
    pub id: u64,
    /// What it shows.
    pub preview: Preview,
}

/// Remove the unpacked export files `folders`.
fn remove_unpacked(base: &Path, folders: Vec<PathBuf>) {
    for folder in folders {
        if let Err(e) = unpack::discard(base, &folder) {
            tracing::warn!(error = %e, folder = %folder.display(), "settings import: unpacked export not removed");
        }
    }
}

/// Read the other UT99 folder at `path`, or the export file the card
/// unpacked as `unpacked`, and show what would come over. Writes nothing.
/// The list replaces the one shown unless a list asked for later is shown
/// already; the export file of the list it replaces is removed, and so is
/// its own when it isn't shown or can't be read.
#[tauri::command]
pub async fn ut99_import_scan(
    app: AppHandle,
    path: String,
    unpacked: Option<u64>,
) -> Result<Ut99ImportList, String> {
    let base = unpack_base(&app)?;
    let id = lists().next();
    let made = scan_list(&app, id, path, unpacked).await;
    let (shown, gone) = match made {
        Ok(shown) => {
            let preview = shown.plan.preview.clone();
            let (_, gone) = lists().accept(shown);
            (Ok(Ut99ImportList { id, preview }), gone)
        }
        Err(e) => (
            Err(e),
            unpacked
                .and_then(|u| lists().retire(u))
                .into_iter()
                .collect(),
        ),
    };
    remove_unpacked(&base, gone);
    shown
}

/// The list `id` for `path` or the unpacked export file `unpacked`.
async fn scan_list(
    app: &AppHandle,
    id: u64,
    path: String,
    unpacked: Option<u64>,
) -> Result<Shown, String> {
    let picked = match unpacked {
        Some(u) => lists().unpacked_folder(u).ok_or(NOT_SHOWN)?,
        None => PathBuf::from(path),
    };
    let state_file = state::path(app)?;
    let (root, tag) = installed_tree(&state_file)?;
    if game_running_in(&root) {
        return Err(ImportError::GameRunning.to_string());
    }
    let found = match check::session_index(&tag) {
        Some(found) => Ok(Some(found)),
        None => check::index_for_build(app, &tag).await,
    };
    let (digest, index) = index_or_refusal(found)?;
    let reserved = reserved_for(&game_dir(&root));
    let from = picked.clone();
    let plan = tauri::async_runtime::spawn_blocking(move || {
        let open = || game_running_in(&root);
        scan_held(&root, &from, &index, reserved.as_ref(), open)
    })
    .await
    .map_err(|e| format!("the settings list failed to run: {e}"))??;
    Ok(Shown {
        id,
        picked,
        unpacked,
        index: digest,
        plan,
    })
}

/// Import the list `shown` with the slot held: prove and put the install in
/// order, take this session's index for its build, which must still be the
/// one the list was made with (asked again inside the import, before
/// anything is written, before the packs, before the settings files and
/// before every try of writing one), and write through `write` (the host's
/// import, given so a test can fail one of its writes). `digest`, `picks`
/// and `unticked` are what the card sent.
///
/// The settings step is recorded right before the first settings file is
/// written (a failure to record it stops the import with nothing written)
/// and settled after with the files actually written. A failure to settle
/// it is added to the result as a sentence; it never hides what was
/// written.
fn apply_held(
    state_file: &Path,
    shown: &Shown,
    (digest, picks, unticked): (&str, &[Pick], &[Unticked]),
    index_for: impl Fn(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    reserved_for: impl FnOnce(&Path) -> Option<Reserved>,
    write: impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError>,
) -> Result<Applied, Ut99ImportRefusal> {
    let (root, record) = installed_root(state_file)?;
    let (now, index) = index_for(&record.tag).ok_or(ImportError::Changed)?;
    if now != shown.index {
        return Err(ImportError::Changed.into());
    }
    let accepted = || index_for(&record.tag).is_some_and(|(d, _)| d == shown.index);
    let game = game_dir(&root);
    let reserved = reserved_for(&game);
    // The step begun right before the first settings file: the backup the
    // import took, or `None` for none. Not recorded: nothing is written.
    let step: std::cell::RefCell<Option<super::backup::StepUnderWay>> =
        std::cell::RefCell::new(None);
    let begin = |backup: Option<&str>, files: &[&str]| -> Result<(), String> {
        let begun = super::backup::begin_edit_step(state_file, &root, backup, files)
            .map_err(|e| super::backup::unrecorded(&e, None))?;
        *step.borrow_mut() = Some(begun);
        Ok(())
    };
    // What the import did, as it was told.
    let so_far: std::cell::RefCell<Ut99ImportSoFar> = std::cell::RefCell::default();
    let copied: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
    let progress = |p: Progress<'_>| match p {
        Progress::Backup { id, pruned, notes } => {
            let mut so_far = so_far.borrow_mut();
            so_far.backup = Some(id.to_string());
            so_far.pruned = pruned.to_vec();
            so_far.notes = notes.to_vec();
        }
        Progress::Pack(name) => copied.borrow_mut().push(name.to_string()),
        Progress::File(name) => so_far.borrow_mut().written.push(name.to_string()),
    };
    let applied = write(
        &root,
        Request {
            picked: &shown.picked,
            digest,
            picks,
            unticked,
            packs: &shown.plan.packs,
            accepted: &accepted,
            writing: &begin,
            progress: &progress,
        },
        &Context {
            index: &index,
            reserved: reserved.as_ref(),
        },
    );
    // The step settled with the files written; a sentence when that failed.
    let so_far = so_far.into_inner();
    let settled = step.into_inner().and_then(|s| {
        let changed: Vec<&str> = so_far.written.iter().map(String::as_str).collect();
        s.settle(&changed).err()
    });
    if let Some(line) = &settled {
        tracing::warn!(error = %line, written = ?so_far.written, "settings import: the settings step wasn't recorded");
    }
    let mut applied = match applied {
        Ok(applied) => applied,
        Err(e) => {
            let copied = copied.into_inner();
            tracing::warn!(error = %e, written = ?so_far.written, packs = ?copied, backup = ?so_far.backup, "settings import: stopped");
            let mut refusal = Ut99ImportRefusal::from(e);
            // Every sentence after the reason says what the import did before
            // it stopped: never that nothing changed when something did.
            let mut said = vec![refusal.message.trim_end_matches('.').to_string() + "."];
            if !copied.is_empty() {
                said.push(copied_sentence(&copied));
            }
            match (so_far.written.is_empty(), so_far.backup.is_some()) {
                (false, true) => said.push(PART_WAY.to_string()),
                (false, false) => said.push(PART_WAY_UNSAVED.to_string()),
                (true, true) => said.push(BACKUP_MADE.to_string()),
                (true, false) => {}
            }
            said.extend(settled);
            refusal.message = said.join(" ");
            refusal.done = Box::new(so_far);
            return Err(refusal);
        }
    };
    if let Some(line) = settled {
        applied.lines.push(line);
    }
    tracing::info!(
        source = %shown.picked.display(),
        settings = applied.settings,
        groups = %group_counts(applied.groups.iter().map(|(g, rows, _)| (g.label(), *rows))),
        files = ?applied.files,
        packs = ?applied.packs,
        backup = ?applied.backup,
        pruned = ?applied.pruned,
        "settings import: done"
    );
    Ok(applied)
}

/// Write the rows `rows` the player saw in the list `list`, whose files had
/// the digest `digest`, after a settings backup when `backup`; `unticked`
/// are the rows with a question shown unticked, with the question as shown.
/// Refused when the card doesn't show that list any more or anything
/// changed since.
#[tauri::command]
pub async fn ut99_import_apply(
    app: AppHandle,
    list: u64,
    digest: String,
    rows: Vec<Pick>,
    unticked: Vec<Unticked>,
    backup: bool,
) -> Result<Ut99ImportDone, Ut99ImportRefusal> {
    let shown = lists().shown(list).ok_or(ImportError::Changed)?;
    let state_file = state::path(&app)?;
    let slot = claim(|| game_running_at(&state_file))?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    // The time the backup taken first records.
    let now = Utc::now();
    let file = state_file.clone();
    let held = slot.share();
    let applied = tauri::async_runtime::spawn_blocking(move || {
        apply_held(
            &file,
            &shown,
            (&digest, &rows, &unticked),
            check::session_index,
            reserved_for,
            |root, request, ctx| {
                let door = Door::new(root, &held, &game_running_in, Ownership::Installed);
                let limit = || state::backups_limit(&file);
                let keys = super::backup::session_keys(&file);
                let plan = BackupPlan::new(now, &stamp, &limit, keys.as_ref());
                apply::apply(&door, request, ctx, backup.then_some(&plan))
            },
        )
    })
    .await
    .map_err(|e| Ut99ImportRefusal::from(format!("the import failed to run: {e}")))?;
    // Released first: the status reports a held slot as "busy".
    drop(slot);
    import_done(applied, now, || current_status(&state_file, None))
}

/// What the ticked rows `rows` with their answers would write in the list
/// `list`, with the question rows `unticked` unticked ([`apply::choose`],
/// the rule Import follows): the rows, what each writes, the packs copied
/// with it, and how many settings in all. Reads nothing; refused when the
/// card doesn't show that list any more or a row differs from it.
#[tauri::command]
pub fn ut99_import_choose(
    list: u64,
    rows: Vec<Pick>,
    unticked: Vec<Unticked>,
) -> Result<ChoiceView, Ut99ImportRefusal> {
    let shown = lists().shown(list).ok_or(ImportError::Changed)?;
    Ok(apply::choose(&shown.plan.preview, &rows, &unticked)?.view())
}

/// Open the folder the list `list` was read from in the file manager (where
/// the player's demos and screenshots stay), while the card shows that
/// list.
#[tauri::command]
pub fn ut99_import_open_source(app: AppHandle, list: u64) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = lists()
        .shown(list)
        .map(|s| s.picked)
        .filter(|p| p.is_dir())
        .ok_or("That folder isn't there to open.")?;
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

/// What the tab says when Export settings is clicked while the game runs:
/// the game keeps its settings in memory and saves them when it closes.
const EXPORT_GAME_RUNNING: &str = "Close Unreal Tournament first. It saves your settings when it closes, so the file would miss your latest changes.";

/// What the tab says when the export can't check the settings: the
/// settings list of the installed build isn't in this session and can't be
/// downloaded.
const EXPORT_NO_LIST: &str = "Export settings checks your settings against PG's settings list first. Connect to the internet, click Check for updates, then click Export to ZIP again.";

/// What the tab says when the manifest names no settings list for the
/// installed build.
const EXPORT_NOT_PUBLISHED: &str = "PG's settings list for your game version isn't out yet, so your settings can't be checked or exported.";

/// The launcher's own folder for unpacked export files, in its cache
/// folder: never the game folder, never beside the file.
fn unpack_base(app: &AppHandle) -> Result<PathBuf, String> {
    use tauri::Manager;
    app.path()
        .app_cache_dir()
        .map(|dir| dir.join("ut99-import-unpacked"))
        .map_err(|e| e.to_string())
}

/// Remove the unpacked export files a run before this one left behind.
/// Only folders carrying the launcher's mark are removed.
pub(crate) fn sweep_unpacked(app: &AppHandle) {
    match unpack_base(app).and_then(|base| unpack::sweep(&base).map_err(|e| e.to_string())) {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            folders = n,
            "settings import: leftover unpacked exports removed"
        ),
        Err(e) => {
            tracing::warn!(error = %e, "settings import: leftover unpacked exports not removed")
        }
    }
}

/// What Export settings wrote.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99Exported {
    /// The file's name.
    pub name: String,
    /// How many crosshair and hit sound packs went in.
    pub packs: usize,
    /// Packs the settings name that were left out because they are larger
    /// than the import copies, by their paths in the game folder.
    pub left_out: Vec<String>,
    /// How many key binds or aliases were left out because their value may
    /// carry a password.
    pub binds: usize,
}

/// Make sure this session holds the settings list of the build installed
/// at `state_file` (downloaded when it doesn't), or the sentence why the
/// export can't check the settings.
async fn export_list(app: &AppHandle, state_file: &Path) -> Result<(), String> {
    let (_, tag) = installed_tree(state_file)?;
    if check::session_index(&tag).is_some() {
        return Ok(());
    }
    match check::index_for_build(app, &tag).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(EXPORT_NOT_PUBLISHED.into()),
        Err(e) if e == super::check::OVERTAKEN => Err(e),
        Err(e) => {
            tracing::warn!(error = %e, "settings export: no settings list");
            Err(EXPORT_NO_LIST.into())
        }
    }
}

/// The installed root, proved the launcher's and with the game closed, and
/// the session's settings list for its build (`index_for`), or why the
/// export can't go on.
fn export_ready_at(
    state_file: &Path,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    game_running: impl FnOnce(&Path) -> bool,
) -> Result<(PathBuf, Arc<Index>), String> {
    let (root, tag) = installed_tree(state_file)?;
    if game_running(&root) {
        return Err(EXPORT_GAME_RUNNING.into());
    }
    let (_, index) = index_for(&tag).ok_or(EXPORT_NO_LIST)?;
    Ok((root, index))
}

/// Export with the slot held: the install proved the launcher's and the
/// game closed, then the host's export, which checks the settings it reads
/// against the session's settings list for the build (`index_for`) before
/// it writes anything.
fn export_held(
    state_file: &Path,
    dest: &Path,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    game_running: impl FnOnce(&Path) -> bool,
) -> Result<export::Exported, String> {
    let (root, index) = export_ready_at(state_file, index_for, game_running)?;
    let gate = export::Gate {
        checked: &index.checked,
        client: Client::this_system(),
    };
    export::export(&root, dest, env!("CARGO_PKG_VERSION"), Utc::now(), gate)
        .map_err(|e| e.to_string())
}

/// Whether Export settings can go on: the settings as they are now pass PG's
/// settings check. Asked when the button is clicked, before the save
/// dialog; reads only. The export checks again on the files it writes.
#[tauri::command]
pub async fn ut99_settings_export_ready(app: AppHandle) -> Result<(), String> {
    let state_file = state::path(&app)?;
    export_list(&app, &state_file).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let (root, index) = export_ready_at(&state_file, check::session_index, game_running_in)?;
        export::ready(
            &root,
            export::Gate {
                checked: &index.checked,
                client: Client::this_system(),
            },
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("the check failed to run: {e}"))?
}

/// Save this install's settings files (saved passwords left out) and the
/// crosshair and hit sound packs they name into the .zip file `path`, which
/// the save dialog chose (it asked before replacing a file there). Reads
/// the game folder only.
#[tauri::command]
pub async fn ut99_settings_export(app: AppHandle, path: String) -> Result<Ut99Exported, String> {
    let state_file = state::path(&app)?;
    export_list(&app, &state_file).await?;
    let slot = InstallSlot::claim()?;
    if game_running_at(&state_file) {
        return Err(EXPORT_GAME_RUNNING.into());
    }
    let dest = PathBuf::from(path);
    let file = state_file.clone();
    let to = dest.clone();
    let done = tauri::async_runtime::spawn_blocking(move || {
        export_held(&file, &to, check::session_index, game_running_in)
    })
    .await
    .map_err(|e| format!("the export failed to run: {e}"))?;
    drop(slot);
    let done =
        done.inspect_err(|e| tracing::warn!(error = %e, "settings export: refused or failed"))?;
    let packs = done
        .files
        .iter()
        .filter(|f| f.starts_with("Textures/") || f.starts_with("Sounds/"))
        .count();
    tracing::info!(
        file = %dest.display(),
        files = ?done.files,
        secrets_left_out = done.secrets,
        "settings export: done"
    );
    Ok(Ut99Exported {
        name: dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        packs,
        left_out: done.left_out,
        binds: done.binds,
    })
}

/// An export file unpacked for the import list.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99Unpacked {
    /// Its id: sent with the scan of it, and with Close for it.
    pub id: u64,
    /// The export file's name, as the list shows it.
    pub name: String,
}

/// Check the export file `path` and unpack it into a fresh folder of the
/// launcher's own. The tab then reads that folder with [`ut99_import_scan`]
/// (by the id returned) and imports from it as from a picked folder; the
/// folder goes when its list is closed or replaced, or when the tab drops
/// it unread. Nothing from the file is run or loaded by the launcher.
#[tauri::command]
pub async fn ut99_import_unpack(app: AppHandle, path: String) -> Result<Ut99Unpacked, String> {
    let base = unpack_base(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(parent) = base.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let zip = PathBuf::from(&path);
        let folder = unpack::unpack(&zip, &base).map_err(|e| {
            tracing::warn!(error = %e, file = %zip.display(), "settings import: export file refused");
            e.to_string()
        })?;
        tracing::info!(file = %zip.display(), folder = %folder.display(), "settings import: export file unpacked");
        let name = folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Ut99Unpacked {
            id: lists().add_unpacked(folder),
            name,
        })
    })
    .await
    .map_err(|e| format!("reading the file failed to run: {e}"))?
}

/// The list or the unpacked export file `id` was closed: the list is no
/// longer shown and its unpacked export file is removed, or that file is.
/// Any other list or file stays.
#[tauri::command]
pub async fn ut99_import_discard(app: AppHandle, id: u64) -> Result<(), String> {
    let base = unpack_base(&app)?;
    let gone = lists().close(id);
    tauri::async_runtime::spawn_blocking(move || remove_unpacked(&base, gone))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ncp_host::ut99::check::Known;
    use ncp_host::ut99::preset::SettingsFile;
    use ncp_host::ut99::record::{BuildRecord, RECORD_FILE};
    use ncp_host::ut99::state::STATE_FILE;
    use ncp_manifest::ut99::Arch;

    use super::*;
    use crate::ut99::boundary_tests::Slot;
    use ncp_host::ut99::boundary::Closed;

    const TAG: &str = "v469f-rc7";
    const STAMP: &str = "20261218-140200";

    fn default_limit() -> usize {
        ncp_host::ut99::state::DEFAULT_BACKUPS_KEPT as usize
    }
    const USER: &str = "[Engine.HUD]\r\nHudMode=0\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=16\r\n";
    const GAME: &str = "[URL]\r\nName=Player\r\n\r\n[ALAudio.ALAudioSubsystem]\r\nSoundVolume=128\r\nMusicVolume=0\r\n";

    struct Fx {
        dir: tempfile::TempDir,
        state: PathBuf,
        root: PathBuf,
        old: PathBuf,
    }

    /// A game folder the launcher made at `game`, with `User.ini`.
    fn tree(game: &Path) {
        let system = game.join("System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("User.ini"), USER).unwrap();
        BuildRecord {
            tag: TAG.into(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: BTreeSet::from(["System/UnrealTournament.exe".to_string()]),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(game)
        .unwrap();
    }

    /// The launcher's state for the install at `root`, written anew: it
    /// names no import.
    fn new_state(state: &Path, root: &Path) {
        let _ = fs::remove_file(state);
        state::update(state, |s| {
            s.install_path = Some(root.to_path_buf());
            s.installed_build = Some(ncp_host::InstalledBuild {
                tag: TAG.into(),
                arch: Arch::WindowsAmd64,
                sha256: Sha256Digest::from_bytes([1; 32]),
            });
        })
        .unwrap();
    }

    fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        tree(&game_dir(&root));
        let state = dir.path().join(STATE_FILE);
        new_state(&state, &root);
        let old = dir.path().join("old");
        fs::create_dir_all(old.join("System")).unwrap();
        fs::write(
            old.join("System/User.ini"),
            "[Engine.HUD]\r\nHudMode=2\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
        )
        .unwrap();
        Fx {
            dir,
            state,
            root,
            old,
        }
    }

    /// [`fixture`] where the import writes all three settings files; this
    /// install has no `InstaGibPlus.ini`.
    fn fixture3() -> Fx {
        let fx = fixture();
        fs::write(game_dir(&fx.root).join("System/UnrealTournament.ini"), GAME).unwrap();
        fs::write(
            fx.old.join("System/UnrealTournament.ini"),
            "[ALAudio.ALAudioSubsystem]\r\nSoundVolume=200\r\nMusicVolume=10\r\n",
        )
        .unwrap();
        fs::write(
            fx.old.join("System/InstaGibPlus.ini"),
            "[ClientSettings]\r\nbShowFPS=True\r\n",
        )
        .unwrap();
        fx
    }

    fn index() -> Index {
        let known = |file, section: &str, key: &str, value: &str| Known {
            file,
            section: section.into(),
            key: key.into(),
            value: value.into(),
        };
        Index {
            known: vec![
                known(SettingsFile::User, "Engine.HUD", "HudMode", "0"),
                known(SettingsFile::User, "Botpack.ChallengeHUD", "Opacity", "16"),
                known(
                    SettingsFile::UnrealTournament,
                    "ALAudio.ALAudioSubsystem",
                    "SoundVolume",
                    "128",
                ),
                known(
                    SettingsFile::UnrealTournament,
                    "ALAudio.ALAudioSubsystem",
                    "MusicVolume",
                    "0",
                ),
                known(
                    SettingsFile::InstaGibPlus,
                    "ClientSettings",
                    "bShowFPS",
                    "False",
                ),
            ],
            ..Index::default()
        }
    }

    fn session(tag: &str) -> Option<(Sha256Digest, Arc<Index>)> {
        (tag == TAG).then(|| (Sha256Digest::from_bytes([7; 32]), Arc::new(index())))
    }

    fn list(fx: &Fx) -> Preview {
        scan_held(
            &fx.root,
            &fx.old,
            &index(),
            Some(&Reserved::new([])),
            || false,
        )
        .unwrap()
        .preview
    }

    /// `preview` of the other folder of `fx` as the card shows it, made
    /// with the settings list [`session`] has.
    fn shown_of(fx: &Fx, preview: &Preview) -> Shown {
        Shown {
            id: 1,
            picked: fx.old.clone(),
            unpacked: None,
            index: Sha256Digest::from_bytes([7; 32]),
            plan: Plan {
                preview: preview.clone(),
                packs: Vec::new(),
            },
        }
    }

    /// The host's import as the app runs it, with a settings backup named
    /// `stamp`.
    fn plain<'a>(
        stamp: &'a str,
        game_running: &'a dyn Fn() -> bool,
    ) -> impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError> + 'a {
        move |root, request, ctx| {
            let probe = |_: &Path| game_running();
            let door = Door::new(root, &Slot, &probe, Ownership::Installed);
            let plan = BackupPlan::new(Utc::now(), stamp, &default_limit, None);
            apply::apply(&door, request, ctx, Some(&plan))
        }
    }

    /// The host's import with the settings file write number `fail_at`
    /// failing, and `after_writes` run after the last one succeeded; with a
    /// backup first when `backup`.
    fn failing<'a>(
        fail_at: usize,
        after_writes: &'a dyn Fn(),
        backup: bool,
    ) -> impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError> + 'a {
        move |root, request, ctx| {
            let mut n = 0;
            let mut place =
                |_: &Closed<'_>, _: &Path, target: &Path, bytes: &[u8], _: &dyn Fn() -> bool| {
                    fs::write(target, bytes)
                };
            let mut write = |g: &Closed<'_>,
                             tmp,
                             path: &Path,
                             new: Option<&[u8]>,
                             accepted: &dyn Fn() -> bool| {
                n += 1;
                if n == fail_at {
                    return Err(io::Error::other("disk full"));
                }
                apply::commit_ini(g, tmp, path, new, accepted)?;
                if n == 3 {
                    after_writes();
                }
                Ok(())
            };
            let closed = |_: &Path| false;
            let plan = BackupPlan::new(Utc::now(), STAMP, &default_limit, None);
            apply::apply_with(
                &Door::new(root, &Slot, &closed, Ownership::Installed),
                request,
                ctx,
                backup.then_some(&plan),
                &mut apply::Steps {
                    place_pack: &mut place,
                    write_ini: &mut write,
                },
            )
        }
    }

    fn picks(preview: &Preview) -> Vec<Pick> {
        preview
            .rows()
            .map(|r| Pick {
                id: r.id.clone(),
                entries: r.entries.clone(),
                answer: None,
            })
            .collect()
    }

    fn import_with(
        fx: &Fx,
        preview: &Preview,
        write: impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError>,
    ) -> Result<Applied, String> {
        let picks = picks(preview);
        apply_held(
            &fx.state,
            &shown_of(fx, preview),
            (&preview.digest, &picks, &[]),
            session,
            |_| Some(Reserved::new([])),
            write,
        )
        .map_err(|e| e.message)
    }

    fn import(
        fx: &Fx,
        preview: &Preview,
        game_running: &dyn Fn() -> bool,
    ) -> Result<Applied, String> {
        import_with(fx, preview, plain(STAMP, game_running))
    }

    fn system(fx: &Fx) -> PathBuf {
        game_dir(&fx.root).join("System")
    }

    fn user(fx: &Fx) -> String {
        fs::read_to_string(system(fx).join("User.ini")).unwrap()
    }

    /// The three settings files as they are: `None` for a missing one.
    fn settings(fx: &Fx) -> Vec<Option<Vec<u8>>> {
        ["InstaGibPlus.ini", "UnrealTournament.ini", "User.ini"]
            .iter()
            .map(|n| fs::read(system(fx).join(n)).ok())
            .collect()
    }

    #[test]
    fn the_list_is_refused_while_the_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let err = scan_held(&fx.root, &fx.old, &index(), None, || true).unwrap_err();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        assert_eq!(list(&fx).rows().count(), 2);
    }

    #[test]
    fn the_game_running_refuses_before_and_after_the_checks() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = crate::ut99::install::slot_turn();
        let fx = fixture();
        // Before: while the slot is claimed.
        let err = claim(|| true).err().unwrap();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        // After the checks, right before the first write.
        let preview = list(&fx);
        let err = import(&fx, &preview, &|| true).unwrap_err();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        assert_eq!(user(&fx), USER);
        assert!(!game_dir(&fx.root).join("LauncherImport").exists());
        // The game is looked for after the list was compared, right before
        // the snapshot, again right before the packs and again right before
        // the first settings file.
        let asked = AtomicUsize::new(0);
        import(&fx, &preview, &|| {
            asked.fetch_add(1, Ordering::SeqCst);
            false
        })
        .unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert!(user(&fx).contains("HudMode=2"));
    }

    #[test]
    fn a_busy_slot_refuses_and_the_game_is_not_looked_for() {
        let _turn = crate::ut99::install::slot_turn();
        let held = InstallSlot::claim().unwrap();
        let err = claim(|| panic!("looked for the game")).err().unwrap();
        assert!(err.contains("busy with UT99"), "{err}");
        drop(held);
    }

    /// Some rows of a group ticked and some not: only the ticked rows'
    /// settings are written, the others keep this install's values.
    #[test]
    fn only_the_ticked_rows_of_a_group_are_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture3();
        let preview = list(&fx);
        let group = preview.groups.iter().find(|g| g.rows.len() >= 2).unwrap();
        let left_out = &group.rows[1];
        let mut picked = picks(&preview);
        picked.retain(|p| p.id != left_out.id);
        apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picked, &[]),
            session,
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap();
        let has = |e: &plan::Entry, value: &str| {
            fs::read_to_string(system(&fx).join(&e.file))
                .unwrap_or_default()
                .contains(&format!("{}={value}", e.key))
        };
        for row in preview.rows() {
            let ticked = row.id != left_out.id;
            for e in &row.entries {
                assert_eq!(has(e, &e.yours), ticked, "{} {}", row.id, e.key);
                if !ticked {
                    assert!(e.now.as_ref().is_none_or(|now| has(e, now)), "{}", e.key);
                }
            }
        }
    }

    #[test]
    fn an_install_without_its_record_is_refused() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let preview = list(&fx);
        fs::remove_file(game_dir(&fx.root).join(RECORD_FILE)).unwrap();
        assert!(import(&fx, &preview, &|| false).is_err());
        assert!(scan_held(&fx.root, &fx.old, &index(), None, || false).is_err());
        assert!(installed_tree(&fx.state).is_err());
        assert_eq!(user(&fx), USER);
    }

    #[test]
    fn without_the_settings_index_the_tab_says_why() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            index_or_refusal(Err("connection refused".into())).unwrap_err(),
            OFFLINE
        );
        assert_eq!(index_or_refusal(Ok(None)).unwrap_err(), NOT_PUBLISHED);
        let fx = fixture();
        let preview = list(&fx);
        let picks: Vec<Pick> = Vec::new();
        // An import with no index of this session for the build: the list
        // is out of date.
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks, &[]),
            |_| None,
            |_| None,
            plain(STAMP, &|| false),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Changed);
        assert_eq!(err.message, ImportError::Changed.to_string());
    }

    #[test]
    fn each_refusal_of_import_carries_its_kind() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let preview = list(&fx);
        let picks = picks(&preview);
        let refused = |e: ImportError| {
            apply_held(
                &fx.state,
                &shown_of(&fx, &preview),
                (&preview.digest, &picks, &[]),
                session,
                |_| Some(Reserved::new([])),
                move |_: &Path, _: Request<'_>, _: &Context<'_>| Err(e),
            )
            .unwrap_err()
        };
        let changed = refused(ImportError::Changed);
        assert_eq!(changed.kind, Ut99ImportRefusalKind::Changed);
        let unanswered = refused(ImportError::Unanswered);
        assert_eq!(unanswered.kind, Ut99ImportRefusalKind::Unanswered);
        assert_eq!(
            refused(ImportError::GameRunning).kind,
            Ut99ImportRefusalKind::Other
        );
        // The tab reads the kind as a plain name beside the sentence.
        assert_eq!(
            serde_json::to_value(&unanswered).unwrap(),
            serde_json::json!({
                "kind": "unanswered",
                "message": ImportError::Unanswered.to_string(),
                "backup": null,
                "pruned": [],
                "notes": [],
                "written": [],
            })
        );
        assert_eq!(
            serde_json::to_value(&changed).unwrap()["kind"],
            serde_json::json!("changed")
        );
        // Stopped at the first settings file: nothing changed, so no step is
        // noted and nothing is offered to put back.
        let before = step(&fx);
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks, &[]),
            session,
            |_| Some(Reserved::new([])),
            failing(1, &|| {}, true),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Other);
        assert!(!err.message.contains(PART_WAY), "{err:?}");
        assert_eq!(step(&fx), before);
    }

    /// The latest settings step the state notes for the install of `fx`.
    fn step(fx: &Fx) -> Option<String> {
        state::read(&fx.state)
            .unwrap()
            .settings_step(&fx.root)
            .map(str::to_string)
    }

    /// The host's import as the app runs it, without a backup.
    fn unsaved<'a>(
        game_running: &'a dyn Fn() -> bool,
    ) -> impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError> + 'a {
        move |root, request, ctx| {
            let probe = |_: &Path| game_running();
            let door = Door::new(root, &Slot, &probe, Ownership::Installed);
            apply::apply(&door, request, ctx, None)
        }
    }

    #[test]
    fn an_import_takes_a_backup_first_and_is_the_latest_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        assert_eq!(step(&fx), None);
        let applied = import(&fx, &list(&fx), &|| false).unwrap();
        let id = applied.backup.clone().unwrap();
        assert_eq!(step(&fx), Some(id.clone()));
        // The backup holds the file as it was before the import.
        let listed = ncp_host::ut99::backup::list(&fx.root).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].files(), ["User.ini"]);
        assert_eq!(
            fs::read(fx.root.join("backups").join(&id).join("System/User.ini")).unwrap(),
            USER.as_bytes()
        );
        assert!(!game_dir(&fx.root).join("LauncherImport").exists());
    }

    #[test]
    fn an_import_that_stops_after_a_file_is_the_latest_step_and_says_how_to_go_back() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture3();
        let before = settings(&fx);
        let preview = list(&fx);
        let err = import_with(&fx, &preview, failing(2, &|| {}, true)).unwrap_err();
        assert!(err.ends_with(PART_WAY), "{err}");
        assert!(
            err.contains(
                "The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
            ),
            "{err}"
        );
        let id = step(&fx).unwrap();
        // The backup puts every file back as it was, InstaGibPlus.ini (which
        // this install didn't have) taken away.
        let probe = |_: &Path| false;
        let door = Door::new(&fx.root, &Slot, &probe, Ownership::Installed);
        door.enter(|inside| {
            ncp_host::ut99::backup::restore(inside, &id, chrono::Utc::now(), &default_limit, None)
        })
        .unwrap()
        .unwrap();
        assert_eq!(settings(&fx), before);

        // Without a backup: it says the import can't be undone, and nothing
        // is offered.
        let fx = fixture3();
        let preview = list(&fx);
        let err = import_with(&fx, &preview, failing(2, &|| {}, false)).unwrap_err();
        assert!(err.ends_with(PART_WAY_UNSAVED), "{err}");
        assert_eq!(step(&fx), None);
    }

    #[test]
    fn an_import_refused_before_writing_leaves_the_latest_step_and_one_without_a_backup_clears_it()
    {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let applied = import(&fx, &list(&fx), &|| false).unwrap();
        let first = applied.backup.unwrap();
        // Refused: the game started. The step stays.
        fs::write(
            fx.old.join("System/User.ini"),
            "[Engine.HUD]\r\nHudMode=1\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
        )
        .unwrap();
        let preview = list(&fx);
        import_with(&fx, &preview, unsaved(&|| true)).unwrap_err();
        assert_eq!(step(&fx), Some(first.clone()));
        // Without a backup: nothing to offer, although the first is listed.
        let applied = import_with(&fx, &preview, unsaved(&|| false)).unwrap();
        assert_eq!(applied.backup, None);
        assert_eq!(step(&fx), None);
        assert_eq!(ncp_host::ut99::backup::list(&fx.root).unwrap().len(), 1);
    }

    #[test]
    fn an_import_whose_step_cannot_be_recorded_writes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture3();
        let first = import(&fx, &list(&fx), &|| false).unwrap().backup.unwrap();
        fs::write(
            fx.old.join("System/User.ini"),
            "[Engine.HUD]\r\nHudMode=1\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
        )
        .unwrap();
        let before = settings(&fx);
        let preview = list(&fx);
        // The write that records the step as under way fails.
        state::refuse_writes(
            &fx.state,
            Some(|before, after| before.pending_step.is_none() && after.pending_step.is_some()),
        );
        let picks = picks(&preview);
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks, &[]),
            session,
            |_| Some(Reserved::new([])),
            plain("20261218-140300", &|| false),
        );
        state::refuse_writes(&fx.state, None);
        let err = err.unwrap_err();
        assert!(
            err.message
                .starts_with("The launcher couldn't note this change ("),
            "{err:?}"
        );
        // The backup taken first is named and carried; nothing else changed.
        assert!(
            err.message.ends_with(
                ". Your settings files and the game weren't changed. A backup of your settings was made first. It is listed under Show backups."
            ),
            "{err:?}"
        );
        let made = err.done.backup.clone().unwrap();
        assert_ne!(made, first);
        assert!(ncp_host::ut99::backup::list(&fx.root)
            .unwrap()
            .iter()
            .any(|b| b.id == made));
        assert!(err.done.written.is_empty());
        // Every settings file byte for byte as it was; the earlier import is
        // still the one Undo offers.
        assert_eq!(settings(&fx), before);
        assert_eq!(step(&fx), Some(first));
        assert!(state::read(&fx.state).unwrap().pending_step.is_none());
    }

    #[test]
    fn an_import_whose_step_cannot_be_settled_still_reports_its_files_and_backup() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture3();
        let before = settings(&fx);
        // The write that settles the step fails.
        state::refuse_writes(
            &fx.state,
            Some(|before, after| before.pending_step.is_some() && after.pending_step.is_none()),
        );
        let applied = import(&fx, &list(&fx), &|| false);
        state::refuse_writes(&fx.state, None);
        let applied = applied.unwrap();
        let id = applied.backup.clone().unwrap();
        assert_eq!(
            applied.files,
            ["InstaGibPlus.ini", "UnrealTournament.ini", "User.ini"]
        );
        assert_ne!(settings(&fx), before);
        assert!(
            applied.lines.iter().any(
                |l| l.starts_with("The launcher couldn't note this change (")
                    && l.ends_with("The backup taken before it is still in Show backups.")
            ),
            "{:?}",
            applied.lines
        );
        // Still under way with this import's backup: Undo offers it, never an
        // older one.
        let pending = state::read(&fx.state).unwrap().pending_step.unwrap();
        assert_eq!(pending.backup.as_deref(), Some(id.as_str()));
    }

    #[test]
    fn the_files_copied_before_a_stop_are_named_each() {
        let names =
            |n: &[&str]| copied_sentence(&n.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
        assert_eq!(
            names(&["Sounds/A.uax"]),
            "Sounds/A.uax was already copied into the game and stays there."
        );
        assert_eq!(
            names(&["Sounds/A.uax", "Textures/B.utx", "Sounds/C.uax"]),
            "Sounds/A.uax, Textures/B.utx and Sounds/C.uax were already copied into the game and stay there."
        );
    }

    #[test]
    fn an_import_stopped_part_way_settles_with_the_files_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture3();
        let preview = list(&fx);
        import_with(&fx, &preview, failing(2, &|| {}, true)).unwrap_err();
        let state = state::read(&fx.state).unwrap();
        assert!(state.pending_step.is_none());
        assert!(state.settings_step(&fx.root).is_some());
        // Stopped at the first file: settled with none, nothing offered.
        let fx = fixture3();
        let preview = list(&fx);
        import_with(&fx, &preview, failing(1, &|| {}, true)).unwrap_err();
        let state = state::read(&fx.state).unwrap();
        assert!(state.pending_step.is_none());
        assert_eq!(state.settings_step(&fx.root), None);
    }

    #[test]
    fn export_waits_for_the_game_to_close_and_writes_outside_the_install() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        // A game set as PG checks it: one offered renderer, vertical sync off.
        let game = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
            WindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n\
            [D3D11Drv.D3D11RenderDevice]\r\nUseVSync=False\r\nLODBias=0.000000\r\nMaxLogTextureSize=8\r\n";
        fs::write(game_dir(&fx.root).join("System/UnrealTournament.ini"), game).unwrap();
        let index = Arc::new(Index {
            checked: vec![ncp_host::ut99::check::Checked {
                file: SettingsFile::UnrealTournament,
                section: "D3D11Drv.D3D11RenderDevice".into(),
                key: "UseVSync".into(),
                value: "False".into(),
                comment: vec!["Vertical sync off.".into()],
                game_default: None,
            }],
            ..Index::default()
        });
        let list = |_: &str| Some((Sha256Digest::from_bytes([3; 32]), index.clone()));
        let dest = fx.dir.path().join("settings.zip");
        let err = export_held(&fx.state, &dest, list, |_| true).unwrap_err();
        assert_eq!(err, EXPORT_GAME_RUNNING);
        assert!(!dest.exists());
        // No settings list in this session: refused, nothing written.
        let err = export_held(&fx.state, &dest, |_| None, |_| false).unwrap_err();
        assert_eq!(err, EXPORT_NO_LIST);
        assert!(!dest.exists());
        // A list that names nothing to check: refused too.
        let empty = Arc::new(Index::default());
        let err = export_held(
            &fx.state,
            &dest,
            |_| Some((Sha256Digest::from_bytes([3; 32]), empty)),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err, export::ExportError::NoCheck.to_string());
        assert!(!dest.exists());

        let done = export_held(&fx.state, &dest, list, |_| false).unwrap();
        assert_eq!(
            done.files,
            [
                export::MARKER,
                "System/UnrealTournament.ini",
                "System/User.ini"
            ]
        );
        assert!(dest.is_file());
    }

    fn shown_list(id: u64, unpacked: Option<u64>) -> Shown {
        Shown {
            id,
            picked: PathBuf::from(format!("/list-{id}")),
            unpacked,
            index: Sha256Digest::from_bytes([7; 32]),
            plan: Plan {
                preview: Preview {
                    source: String::new(),
                    found: Vec::new(),
                    unread: Vec::new(),
                    digest: String::new(),
                    groups: Vec::new(),
                    kept: Vec::new(),
                    demos: false,
                },
                packs: Vec::new(),
            },
        }
    }

    #[test]
    fn closing_or_replacing_one_list_removes_only_its_own_unpacked_file() {
        // A finishes before B: B replaces it, A's file goes.
        let mut l = Lists::new();
        let a = l.add_unpacked("/a".into());
        let b = l.add_unpacked("/b".into());
        let (la, lb) = (l.next(), l.next());
        assert_eq!(l.accept(shown_list(la, Some(a))), (true, vec![]));
        assert_eq!(l.accept(shown_list(lb, Some(b))), (true, vec!["/a".into()]));
        // A's close arriving late touches nothing of B.
        assert_eq!(l.close(la), Vec::<PathBuf>::new());
        assert_eq!(l.close(a), Vec::<PathBuf>::new());
        assert_eq!(l.unpacked_folder(b), Some("/b".into()));
        // Open the folder and Import act only on the list shown.
        assert!(l.shown(la).is_none() && l.shown(lb).is_some());
        // Closing B normally removes its file.
        assert_eq!(l.close(lb), vec![PathBuf::from("/b")]);
        assert!(l.shown(lb).is_none());

        // A finishes after B: A isn't shown, its file goes, B's stays.
        let mut l = Lists::new();
        let a = l.add_unpacked("/a".into());
        let b = l.add_unpacked("/b".into());
        let (la, lb) = (l.next(), l.next());
        assert_eq!(l.accept(shown_list(lb, Some(b))), (true, vec![]));
        assert_eq!(
            l.accept(shown_list(la, Some(a))),
            (false, vec!["/a".into()])
        );
        assert!(l.shown(lb).is_some());
        // A stale scan error of another file removes that file only; one of
        // the list shown (read again) is kept.
        let c = l.add_unpacked("/c".into());
        assert_eq!(l.retire(c), Some("/c".into()));
        assert_eq!(l.retire(b), None);

        // Escape while A is read: its file goes, and the read that comes
        // back later is not shown.
        let mut l = Lists::new();
        let a = l.add_unpacked("/a".into());
        let la = l.next();
        assert_eq!(l.close(a), vec![PathBuf::from("/a")]);
        assert_eq!(l.accept(shown_list(la, Some(a))), (false, vec![]));
        assert!(l.shown(la).is_none());
    }

    #[test]
    fn an_import_needs_the_settings_list_its_list_was_made_with() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let preview = list(&fx);
        let picks = picks(&preview);
        let with = |d: [u8; 32]| {
            move |tag: &str| (tag == TAG).then(|| (Sha256Digest::from_bytes(d), Arc::new(index())))
        };
        // Replaced by another list: refused, nothing written.
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks, &[]),
            with([8; 32]),
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Changed);
        assert_eq!(user(&fx), USER);
        // Withdrawn: the same.
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks, &[]),
            |_: &str| None,
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Changed);
        assert_eq!(user(&fx), USER);
        // A newer manifest with the same list, or no network at all with
        // the list still held: imported.
        apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks, &[]),
            with([7; 32]),
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap();
        assert!(user(&fx).contains("HudMode=2"));
    }

    // ---- PG's values owed after an update, and an import ----

    const RC8: &str = "v469f-rc8";

    /// PG's list for `v469f-rc8`: this module's list, and in `User.ini`
    /// `NewKey` and `Existing`, both new in that build.
    fn index_rc8() -> Index {
        let mut index = index();
        for (key, value) in [("NewKey", "7"), ("Existing", "5")] {
            index.known.push(Known {
                file: SettingsFile::User,
                section: "Engine.HUD".into(),
                key: key.into(),
                value: value.into(),
            });
        }
        index
    }

    fn session_rc8(tag: &str) -> Option<(Sha256Digest, Arc<Index>)> {
        (tag == RC8).then(|| (Sha256Digest::from_bytes([7; 32]), Arc::new(index_rc8())))
    }

    /// [`fixture`] updated from `v469f-rc7` (whose list's names were
    /// recorded) to `v469f-rc8` while PG's list for `v469f-rc8` couldn't be
    /// read: PG's values for the settings new in it are still owed. The
    /// player's `User.ini` has `Existing=3` and binds F to Fire; the other
    /// folder binds F to Jump. Returns the preview of the other folder and
    /// the bind's row alone.
    fn updated_with_values_owed(fx: &Fx) -> (Preview, Vec<Pick>) {
        use ncp_host::ut99::state::FillStep;
        let user = "[Engine.HUD]\r\nHudMode=0\r\nExisting=3\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=16\r\n\r\n[Engine.Input]\r\nF=Fire\r\n";
        fs::write(system(fx).join("User.ini"), user).unwrap();
        let old = fs::read_to_string(fx.old.join("System/User.ini")).unwrap();
        fs::write(
            fx.old.join("System/User.ini"),
            format!("{old}\r\n[Engine.Input]\r\nF=Jump\r\n"),
        )
        .unwrap();
        state::remember_keys(&fx.state, TAG, &index());
        let from = owner::installed(&fx.root).unwrap();
        let to = ncp_host::ut99::backup::Build {
            tag: RC8.into(),
            arch: Arch::WindowsAmd64,
        };
        super::super::fill::owe(&fx.state, &fx.root, FillStep::Update, Some(&from), to);
        let mut record = from;
        record.tag = RC8.into();
        record.save(&game_dir(&fx.root)).unwrap();
        state::update(&fx.state, |s| {
            if let Some(b) = s.installed_build.as_mut() {
                b.tag = RC8.into();
            }
        })
        .unwrap();
        // PG's list for the build switched to can't be read yet.
        super::super::fill::settle_held(
            &fx.state,
            |_| super::super::fill::List::Unknown,
            |_| false,
        );
        assert!(state::read(&fx.state).unwrap().owed_fill.is_some());
        let preview = scan_held(
            &fx.root,
            &fx.old,
            &index_rc8(),
            Some(&Reserved::new([])),
            || false,
        )
        .unwrap()
        .preview;
        let bind: Vec<Pick> = picks(&preview)
            .into_iter()
            .filter(|p| p.entries.iter().any(|e| e.section == "Engine.Input"))
            .collect();
        assert_eq!(bind.len(), 1, "{:?}", picks(&preview));
        (preview, bind)
    }

    /// PG's list for `v469f-rc8` is at hand now: the owed values are
    /// settled as the tab's next status does.
    fn settle_with_rc8(fx: &Fx) {
        super::super::fill::settle_held(
            &fx.state,
            |tag| match session_rc8(tag) {
                Some((_, index)) => super::super::fill::List::Held(index),
                None => super::super::fill::List::Unknown,
            },
            |_| false,
        );
    }

    /// After the import, and after PG's values were added: the bind
    /// imported, `NewKey` added, and nothing the player had overwritten.
    fn bind_and_value_added(fx: &Fx) {
        let now = user(fx);
        assert!(now.contains("F=Jump") && !now.contains("F=Fire"), "{now}");
        assert!(now.contains("NewKey=7"), "{now}");
        assert!(
            now.contains("Existing=3") && !now.contains("Existing=5"),
            "{now}"
        );
        assert!(
            now.contains("HudMode=0") && now.contains("Opacity=16"),
            "{now}"
        );
        assert!(state::read(&fx.state).unwrap().owed_fill.is_none());
    }

    /// An import of one bind into `User.ini` while PG's values for the
    /// settings new in the build are still owed to that file: it edits one
    /// line, so `NewKey` still gets PG's value once the list is at hand.
    #[test]
    fn importing_a_bind_leaves_pg_s_values_owed_to_new_settings() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let (preview, bind) = updated_with_values_owed(&fx);
        let applied = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &bind, &[]),
            session_rc8,
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap();
        assert_eq!(applied.files, ["User.ini"]);
        assert!(state::read(&fx.state).unwrap().owed_fill.is_some());
        settle_with_rc8(&fx);
        bind_and_value_added(&fx);
    }

    /// The same import, with the launcher stopped after `User.ini` was
    /// written and before the step was settled: the recovery at the next
    /// start settles the step and still leaves PG's values owed.
    #[test]
    fn an_import_left_under_way_still_leaves_pg_s_values_owed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let (preview, bind) = updated_with_values_owed(&fx);
        // The write that settles the step fails: it stays under way.
        state::refuse_writes(
            &fx.state,
            Some(|before, after| before.pending_step.is_some() && after.pending_step.is_none()),
        );
        let applied = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &bind, &[]),
            session_rc8,
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        );
        state::refuse_writes(&fx.state, None);
        let id = applied.unwrap().backup.unwrap();
        let pending = state::read(&fx.state).unwrap().pending_step.unwrap();
        assert!(pending.edit);
        assert!(user(&fx).contains("F=Jump"));
        // The next start: recovery, then PG's values.
        settle_with_rc8(&fx);
        bind_and_value_added(&fx);
        let s = state::read(&fx.state).unwrap();
        assert!(s.pending_step.is_none());
        assert_eq!(s.settings_step(&fx.root), Some(id.as_str()));
    }

    /// An import written in full whose last read, the tab's status, fails:
    /// what it did (settings, backup and when it was made, lines) is still
    /// answered, with a warning about the status.
    #[test]
    fn an_import_whose_status_cannot_be_read_afterwards_is_still_reported_done() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fx = fixture();
        let preview = list(&fx);
        let now = Utc::now();
        let applied = import_with(&fx, &preview, move |root, request, ctx| {
            let probe = |_: &Path| false;
            let door = Door::new(root, &Slot, &probe, Ownership::Installed);
            let plan = BackupPlan::new(now, STAMP, &default_limit, None);
            apply::apply(&door, request, ctx, Some(&plan))
        })
        .map_err(Ut99ImportRefusal::from);
        let done = import_done(applied, now, || {
            Err("the launcher's state couldn't be read.".to_string())
        })
        .expect("the import is reported done");
        assert!(done.status.is_none());
        assert_eq!(
            done.status_warning.as_deref(),
            Some("The import is done, but the launcher couldn't check the game afterwards (the launcher's state couldn't be read).")
        );
        assert_eq!(done.settings, 2);
        let id = done.backup.clone().expect("the backup taken first");
        // Its time is the one the backups list shows for it.
        let listed = ncp_host::ut99::backup::list(&fx.root).unwrap();
        let b = listed.iter().find(|b| b.id == id).unwrap();
        assert_eq!(
            done.backup_at,
            Some(b.meta.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        );
        assert!(user(&fx).contains("HudMode=2"));
        // Without a backup there is no time either.
        let fx = fixture();
        let applied =
            import_with(&fx, &list(&fx), unsaved(&|| false)).map_err(Ut99ImportRefusal::from);
        let done = import_done(applied, now, || Err("no".into())).unwrap();
        assert_eq!((done.backup, done.backup_at), (None, None));
        // A refused import stays refused.
        let refused = import_done(Err(ImportError::Changed.into()), now, || Err("no".into()));
        assert_eq!(refused.unwrap_err().kind, Ut99ImportRefusalKind::Changed);
    }
}
