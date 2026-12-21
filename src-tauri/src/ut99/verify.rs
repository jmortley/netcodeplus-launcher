//! UT99 tab: Verify & Repair of the installed game.
//!
//! Verify ([`ut99_verify`]) reads every file of the install the launcher put
//! there and names what is missing or different, in three classes:
//!
//! - The game's own files: against the sizes and digests the tree's build
//!   record took from its final bytes ([`ncp_host::ut99::tree`]), and
//!   against PG's published file list when the signed manifest offers one
//!   for the installed build. A tree built before the record held them says
//!   so and points to Clean reinstall.
//! - PG's maps and files: the survey of [`super::content`] against the
//!   verified content index.
//! - The Visual C++ runtime files next to the 64-bit game, where they
//!   belong there.
//!
//! Files that are only the player's are not read. Verify changes nothing.
//!
//! Repair ([`ut99_repair`]) runs only on a click after a Verify that found
//! something, while the game is closed, under the install slot, and fixes
//! only what that Verify found, if the install is still the one it read:
//! the game's files by making the same build again and switching it in as
//! an update is (settings and the player's own files are carried, the old
//! tree stays as the previous build); PG's files by moving the player's
//! differing copy into the `kept` folder and placing PG's; the runtime
//! files as Update puts them back.

use std::future::Future;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use ncp_host::ut99::content::Totals;
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::switch::{game_dir, PreviousBuild};
use ncp_host::ut99::tree::{self, GameCheck, ListedBuild, TreeList};
use ncp_host::ut99::vcruntime::{self, Remedy, RuntimeState};
use ncp_manifest::ut99::{Arch, Artifact, Ut99Manifest};
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::AppHandle;

use super::content::{self, FilesRepaired, TreeKey, REPAIR_WHILE_OPEN};
use super::install::{
    cancel_requested, current_status, emit, fetch_tree_list, installed_root, place_runtime_files,
    repair_game, repair_runtime, repair_taken, runtime_remedy, system_runtime, GameRepair,
    InstallSlot, Installing, KeptBefore, RepairQuestions, Ut99InstallError, Ut99Status,
};
use super::process::game_running_in;
use super::state;

/// What Verify found that Repair may fix, for the tree it read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    /// The tree Verify read; Repair refuses another.
    tree: TreeKey,
    /// The game's own files are not all as built.
    game: bool,
    /// PG's paths the game holds with other bytes.
    pg_differ: Vec<String>,
    /// PG's paths the game lacks.
    pg_absent: Vec<String>,
    /// The digest of PG's list they were checked against; `None` when they
    /// were not checked.
    pg_list: Option<Sha256Digest>,
    /// The runtime files next to the game are missing or bad.
    runtime: bool,
}

impl Found {
    fn pg(&self) -> bool {
        !self.pg_differ.is_empty() || !self.pg_absent.is_empty()
    }

    fn anything(&self) -> bool {
        self.game || self.pg() || self.runtime
    }
}

/// The last Verify's findings, taken by the next Repair.
static FOUND: Mutex<Option<Found>> = Mutex::new(None);

/// What Verify found about the game's own files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99GameFiles {
    /// Files compared (the recorded files the game rewrites are not).
    pub checked: usize,
    /// They were also compared with PG's published file list.
    pub against_list: bool,
    /// Missing files, as Windows spells their paths.
    pub missing: Vec<String>,
    /// Files with other bytes, as Windows spells their paths.
    pub changed: Vec<String>,
    /// One sentence about what could not be checked, or `None`.
    pub note: Option<String>,
}

/// What Verify found about PG's maps and files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99PgFiles {
    /// PG's files the game lacks.
    pub missing: Vec<String>,
    /// Files under a PG name with other bytes.
    pub differ: Vec<String>,
    /// PG's names that are a link or junction in the game: not checked,
    /// nothing read through them, and Repair leaves them as they are.
    pub linked: Vec<String>,
    /// One sentence when they could not be checked, or `None`.
    pub note: Option<String>,
}

/// What Verify found about the Visual C++ runtime files next to the game.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99RuntimeFiles {
    /// The runtime files that belong next to the game and are missing or
    /// not usable there.
    pub missing: Vec<String>,
    /// The 64-bit game needs Microsoft's Visual C++ runtime installed in
    /// Windows: its installer does that, not Repair.
    pub installer_needed: bool,
}

/// The answer of Verify.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99Verify {
    /// The game's own files.
    pub game: Ut99GameFiles,
    /// PG's maps and files.
    pub pg: Ut99PgFiles,
    /// The runtime files.
    pub runtime: Ut99RuntimeFiles,
    /// The one sentence saying what Repair will do; `None` when there is
    /// nothing it can repair.
    pub repair: Option<String>,
}

/// What Verify says about a tree whose record has no digests of its files.
pub(super) const NOT_RECORDED: &str = "This install was made by an older launcher, which didn't keep the checksums of the game's files. To get an install that can be checked, click Clean reinstall.";

/// What Repair says without a Verify that found something.
const VERIFY_FIRST: &str = "Click Verify first. Repair fixes what Verify found.";

/// What Repair says when the install is not the one Verify read.
const CHANGED_SINCE_VERIFY: &str = "Your install changed since Verify. Click Verify again.";

/// `n` and the noun, singular or plural.
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The one sentence saying what Repair will do for `found`, or `None` when
/// it found nothing.
fn repair_sentence(found: &Found) -> Option<String> {
    let mut parts = Vec::new();
    if found.game {
        parts.push("makes the game's files again from OldUnreal's patch, keeping your settings and your own files (this can download about 760 MB)".to_string());
    }
    if !found.pg_differ.is_empty() {
        let n = found.pg_differ.len();
        parts.push(format!(
            "moves {} with PG's names into the kept folder and puts PG's {} in {}",
            count(n, "file of yours", "files of yours"),
            if n == 1 { "copy" } else { "copies" },
            if n == 1 { "its place" } else { "their place" },
        ));
    }
    if !found.pg_absent.is_empty() {
        parts.push(format!(
            "downloads {}",
            count(found.pg_absent.len(), "missing PG file", "missing PG files")
        ));
    }
    if found.runtime {
        parts.push("puts the Visual C++ runtime files back".to_string());
    }
    let last = parts.pop()?;
    Some(if parts.is_empty() {
        format!("Repair {last}.")
    } else {
        format!("Repair {}, and {last}.", parts.join(", "))
    })
}

/// The runtime files that belong next to the game at `game`, a build of
/// `arch`, and are not usable there (`system` from [`system_runtime`]):
/// none unless the runtime has to come from the game's folder. The game's
/// `System` folder and the runtime files in it are first looked at without
/// following a link ([`tree::plain_file`]); a link stops Verify with the
/// tab's sentence, nothing read through it.
fn runtime_missing(
    game: &Path,
    arch: Arch,
    system: Option<RuntimeState>,
) -> Result<Vec<String>, String> {
    if arch != Arch::WindowsAmd64 {
        return Ok(Vec::new());
    }
    for dll in vcruntime::DLLS {
        tree::plain_file(game, &format!("System/{dll}")).map_err(|e| e.to_string())?;
    }
    if runtime_remedy(game, arch, system) != Remedy::GameFiles {
        return Ok(Vec::new());
    }
    let found = vcruntime::check(&game.join("System"));
    Ok(vcruntime::DLLS
        .iter()
        .zip(found.0)
        .filter(|(_, state)| *state != RuntimeState::Ok)
        .map(|(dll, _)| format!("System\\{dll}"))
        .collect())
}

/// The runtime part of the answer for the game at `game`, a build of
/// `arch` (`system` from [`system_runtime`]): the local files Repair puts
/// back, and apart from them whether Windows needs Microsoft's installer.
fn runtime_files(
    game: &Path,
    arch: Arch,
    system: Option<RuntimeState>,
) -> Result<Ut99RuntimeFiles, String> {
    Ok(Ut99RuntimeFiles {
        missing: runtime_missing(game, arch, system)?,
        installer_needed: runtime_remedy(game, arch, system) == Remedy::Installer,
    })
}

/// PG's file list for the installed build `record`, when the manifest
/// offers one made from its exact patch archive, fetched through `fetch`.
/// `Ok(None)` when it offers none for this build; `Err` with the sentence
/// for the tab when one is offered but can't be had.
async fn installed_list<F, Fut>(
    manifest: &Ut99Manifest,
    record: &BuildRecord,
    fetch: F,
) -> Result<Option<TreeList>, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    let Some(entry) = manifest
        .build_by_tag(&record.tag)
        .and_then(|b| b.tree(record.arch))
    else {
        return Ok(None);
    };
    let unchecked = |why: String| {
        format!("PG's file list of the game couldn't be read ({why}), so the game's files were checked against this install's own record only.")
    };
    let limit = tree::download_limit(entry).map_err(|e| unchecked(e.to_string()))?;
    let bytes = fetch(entry.url.clone(), limit)
        .await
        .map_err(|e| unchecked(super::metadata_error(e)))?;
    let build = ListedBuild {
        tag: &record.tag,
        arch: record.arch,
        patch_sha256: record.sha256,
    };
    match tree::verify_list(entry, &bytes, &build) {
        Ok(list) => Ok(Some(list)),
        // Published for another patch archive of the same release: not a
        // list of this install's files.
        Err(tree::TreeListError::OtherBuild(_)) => Ok(None),
        Err(e) => Err(unchecked(e.to_string())),
    }
}

/// The game's part of the answer from `check`.
fn game_files(check: &GameCheck, against_list: bool, note: Option<String>) -> Ut99GameFiles {
    let note = if check.recorded {
        note
    } else {
        Some(NOT_RECORDED.to_string())
    };
    Ut99GameFiles {
        checked: check.checked,
        against_list,
        missing: check
            .missing
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        changed: check
            .changed
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        note,
    }
}

/// PG's part of the answer from where their files stand.
fn pg_files(totals: &Totals) -> Ut99PgFiles {
    Ut99PgFiles {
        missing: totals
            .absent
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        differ: totals.other.iter().map(|p| tree::windows_path(p)).collect(),
        linked: totals
            .linked
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        note: None,
    }
}

/// What Verify says about PG's files when they were not checked because
/// the signed manifest names no list of them.
const PG_UNLISTED: &str = "Not checked: PG doesn't publish a list of its maps and files right now, so there was nothing to check them against.";

/// PG's part of the answer from the survey of the installed tree
/// (`Ok(None)`: no list to survey against, or no tree of the launcher's).
/// Not checked is its own answer, never "all in place".
fn pg_answer(surveyed: Result<Option<Totals>, String>) -> (Ut99PgFiles, Option<Totals>) {
    match surveyed {
        Ok(Some(t)) => (pg_files(&t), Some(t)),
        Ok(None) => (
            Ut99PgFiles {
                note: Some(PG_UNLISTED.into()),
                ..Ut99PgFiles::default()
            },
            None,
        ),
        Err(e) => (
            Ut99PgFiles {
                note: Some(e),
                ..Ut99PgFiles::default()
            },
            None,
        ),
    }
}

/// Check every file of the installed game, as described in the [module
/// documentation](self). Reports `ut99-progress` events (`verify_game` in
/// bytes, then `verify_files`). Changes nothing; a Repair may follow.
#[tauri::command]
pub async fn ut99_verify(app: AppHandle) -> Result<Ut99Verify, String> {
    let _slot = InstallSlot::claim()?;
    let state_file = state::path(&app)?;
    let (root, record) = installed_root(&state_file)?;
    let game = game_dir(&root);
    *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = None;
    tracing::info!(tag = %record.tag, arch = ?record.arch, "UT99 verify starts");

    // The manifest only adds PG's lists: without it the game's files are
    // still checked against the tree's own record.
    let manifest = super::fetch_verify(&app).await.map(|(m, _)| m);
    let (list, list_note) = match &manifest {
        Ok(m) => match installed_list(m, &record, fetch_tree_list).await {
            Ok(list) => (list, None),
            Err(note) => (None, Some(note)),
        },
        Err(_) => (None, None),
    };

    emit(&app, "verify_game", 0, 0);
    let app_bg = app.clone();
    let game_bg = game.clone();
    let record_bg = record.clone();
    let list_bg = list.clone();
    let check = tauri::async_runtime::spawn_blocking(move || {
        tree::check_installed(&game_bg, &record_bg, list_bg.as_ref(), |done, total| {
            emit(&app_bg, "verify_game", done, total);
        })
    })
    .await
    .map_err(|e| format!("the check of the game's files failed to run: {e}"))?
    .map_err(|e| e.to_string())?;

    emit(&app, "verify_files", 0, 0);
    let (pg, totals) = match &manifest {
        Ok(m) => match m.content.as_ref() {
            None => pg_answer(Ok(None)),
            Some(entry) => pg_answer(content::survey_files(&state_file, Some(entry)).await),
        },
        Err(e) => (
            Ut99PgFiles {
                note: Some(format!("Couldn't check PG's files: {e}")),
                ..Ut99PgFiles::default()
            },
            None,
        ),
    };
    let runtime = runtime_files(&game, record.arch, system_runtime())?;
    let found = Found {
        tree: content::tree_of_game(&game),
        game: !check.intact(),
        pg_differ: totals.as_ref().map(|t| t.other.clone()).unwrap_or_default(),
        pg_absent: totals
            .as_ref()
            .map(|t| t.absent.clone())
            .unwrap_or_default(),
        pg_list: totals
            .as_ref()
            .and(manifest.as_ref().ok())
            .and_then(|m| m.content.as_ref())
            .map(|entry| entry.sha256),
        runtime: !runtime.missing.is_empty(),
    };
    tracing::info!(
        checked = check.checked,
        missing = check.missing.len(),
        changed = check.changed.len(),
        against_list = list.is_some(),
        pg_differ = found.pg_differ.len(),
        pg_absent = found.pg_absent.len(),
        runtime = found.runtime,
        "UT99 verify done"
    );
    let answer = Ut99Verify {
        game: game_files(&check, list.is_some(), list_note),
        pg,
        runtime,
        repair: repair_sentence(&found),
    };
    if found.anything() {
        *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
    }
    Ok(answer)
}

/// Take the findings of the last Verify for a Repair of the tree `now`:
/// refused without one, and when the install is not the one it read.
fn take_found(now: &TreeKey) -> Result<Found, String> {
    let found = FOUND
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or(VERIFY_FIRST)?;
    if found.tree != *now {
        return Err(CHANGED_SINCE_VERIFY.into());
    }
    Ok(found)
}

/// The answer of Repair: the tab's status, with what was and was not
/// repaired in its notes.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99Repair {
    /// The tab's status after the Repair.
    #[serde(flatten)]
    pub status: Ut99Status,
    /// Everything Verify found was repaired. When `false`, the notes say
    /// what was and was not.
    pub finished: bool,
    /// Nothing was done: Repair has to install Microsoft's Visual C++
    /// runtime in Windows first, and asks the player before it does.
    pub confirm_runtime: bool,
    /// What the Repair that stopped to ask again had already done to the
    /// settings backups.
    #[serde(flatten)]
    pub taken: Ut99RepairTaken,
}

/// The settings backup a Repair took before it stopped to ask again, and the
/// older backups deleted after it; both left out when there are none.
#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, PartialEq, Eq),
    serde(deny_unknown_fields)
)]
pub struct Ut99RepairTaken {
    /// The backup's folder name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_taken: Option<String>,
    /// Older backups deleted after it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pruned: Vec<String>,
}

/// What Repair says when it stopped after something in the game folder
/// changed, with the tab's text `error` of the step that stopped.
fn stopped_after_changes(error: &str) -> String {
    if error == "cancelled" {
        "Repair was cancelled after it had changed files in the game folder. Click Verify to see what is still missing or different.".into()
    } else {
        format!("{error} Repair stopped after it had changed files in the game folder. Click Verify to see what is still missing or different.")
    }
}

/// What Repair says when PG's list of maps and files is not the one Verify
/// checked them against.
pub(super) const PG_CHANGED_SINCE_VERIFY: &str =
    "PG's list of maps and files changed since Verify. Nothing was changed. Click Verify again.";

/// Whether PG's list the manifest names now (`now`) is the one Verify
/// checked PG's files against, when Verify found any of them to repair:
/// another list, or none, could ask for other files or none at all.
fn pg_list_unchanged(found: &Found, now: Option<&Artifact>) -> Result<(), String> {
    if !found.pg() {
        return Ok(());
    }
    match (found.pg_list, now) {
        (Some(checked), Some(entry)) if checked == entry.sha256 => Ok(()),
        _ => Err(PG_CHANGED_SINCE_VERIFY.into()),
    }
}

/// The answers the player gave with a Repair request.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Consent<'a> {
    /// The previous build the player agreed to replace.
    pub(super) previous: Option<&'a PreviousBuild>,
    /// The player agreed to install Microsoft's Visual C++ runtime first.
    pub(super) runtime: bool,
    /// Back the settings up before the game's files are made again.
    pub(super) backup: bool,
    /// The settings backup the question this request answers said was
    /// already made: the request continues that Repair. `None` for a
    /// Repair of its own.
    pub(super) shown: Option<&'a str>,
}

/// The steps of a Repair, each the real one in [`ut99_repair`].
trait RepairSteps {
    /// The player cancelled and the cancel was accepted.
    fn cancelled(&self) -> bool;
    /// The game runs from the install.
    fn game_running(&self) -> bool;
    /// The verified manifest.
    async fn manifest(&mut self) -> Result<Ut99Manifest, String>;
    /// The game's files made again ([`repair_game`]); `pg_list` is the
    /// digest of PG's list Verify checked PG's files against, when they are
    /// repaired too.
    async fn game(
        &mut self,
        manifest: &Ut99Manifest,
        consent: Consent<'_>,
        pg_list: Option<Sha256Digest>,
    ) -> Result<GameRepair, Ut99InstallError>;
    /// PG's files ([`content::repair_files`]).
    async fn files(
        &mut self,
        manifest: &Ut99Manifest,
        found: &Found,
    ) -> Result<FilesRepaired, String>;
    /// The runtime files next to the game ([`repair_runtime`]).
    async fn runtime(&mut self, manifest: &Ut99Manifest) -> Result<Option<String>, String>;
}

/// How a Repair ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// Nothing was done: the player has to answer these first.
    Ask(RepairQuestions),
    /// It ran; the notes say what was and was not repaired.
    Done {
        build_note: Option<String>,
        files_note: Option<String>,
        runtime_note: Option<String>,
        finished: bool,
    },
}

/// Repair what `found` names through `steps`, with the player's `consent`.
/// A cancel accepted while the manifest was fetched ends it there, and one
/// accepted before a question is returned ends it instead of the question:
/// nothing is changed either way. PG's list must still be the one Verify
/// checked against before anything is done. An error means nothing in the
/// game folder changed.
async fn repair_with(
    steps: &mut impl RepairSteps,
    found: &Found,
    consent: Consent<'_>,
) -> Result<Ended, Ut99InstallError> {
    let manifest = steps.manifest().await?;
    if steps.cancelled() {
        return Err("cancelled".into());
    }
    pg_list_unchanged(found, manifest.content.as_ref())?;
    let build_note = if found.game {
        // PG's list is held to Verify's only when PG's files are repaired.
        let pg_list = found.pg_list.filter(|_| found.pg());
        match steps.game(&manifest, consent, pg_list).await? {
            GameRepair::Done(note) => note,
            GameRepair::Ask(questions) => {
                if steps.cancelled() {
                    return Err("cancelled".into());
                }
                return Ok(Ended::Ask(questions));
            }
        }
    } else {
        None
    };
    // The game's files were made again and switched in: a later stop is a
    // note, not "nothing changed".
    let mut changed = found.game;
    let mut finished = true;
    let mut files_note = None;
    // What PG's part put in, when its note doesn't say so already.
    let mut placed = None;
    if found.pg() {
        let done = if steps.game_running() {
            Err(REPAIR_WHILE_OPEN.to_string())
        } else {
            steps.files(&manifest, found).await
        };
        match done {
            Ok(done) => {
                changed |= done.changed;
                finished = done.finished;
                files_note = done.note;
                placed = done.placed;
            }
            Err(e) if changed => {
                finished = false;
                files_note = Some(stopped_after_changes(&e));
            }
            Err(e) => return Err(e.into()),
        }
    }
    let runtime_note = if !found.runtime {
        None
    } else if !finished && steps.cancelled() {
        Some("The Visual C++ runtime files weren't put back.".to_string())
    } else {
        match steps.runtime(&manifest).await {
            Ok(note) => note,
            Err(e) if changed => Some(stopped_after_changes(&e)),
            Err(e) => return Err(e.into()),
        }
    };
    // The Repair didn't finish: what PG's part put in is named.
    if runtime_note.is_some() {
        if let Some(placed) = placed {
            files_note = Some(match files_note {
                Some(note) => format!("{note} {placed}"),
                None => placed,
            });
        }
    }
    finished &= runtime_note.is_none();
    Ok(Ended::Done {
        build_note,
        files_note,
        runtime_note,
        finished,
    })
}

/// The real steps of a Repair of the install at `root`.
struct Live<'a> {
    app: &'a AppHandle,
    state_file: &'a Path,
    root: &'a Path,
    arch: Arch,
    slot: &'a InstallSlot,
}

impl RepairSteps for Live<'_> {
    fn cancelled(&self) -> bool {
        cancel_requested()
    }

    fn game_running(&self) -> bool {
        game_running_in(self.root)
    }

    async fn manifest(&mut self) -> Result<Ut99Manifest, String> {
        super::fetch_verify(self.app).await.map(|(m, _)| m)
    }

    async fn game(
        &mut self,
        manifest: &Ut99Manifest,
        consent: Consent<'_>,
        pg_list: Option<Sha256Digest>,
    ) -> Result<GameRepair, Ut99InstallError> {
        repair_game(
            self.app,
            self.state_file,
            manifest,
            self.slot,
            consent,
            pg_list,
        )
        .await
    }

    async fn files(
        &mut self,
        manifest: &Ut99Manifest,
        found: &Found,
    ) -> Result<FilesRepaired, String> {
        emit(self.app, "content", 0, 0);
        let app_p = self.app.clone();
        content::repair_files(
            self.state_file,
            self.root,
            self.slot,
            manifest.content.as_ref(),
            &found.pg_differ,
            &found.pg_absent,
            move |p: &ncp_host::ut99::content::Progress| {
                emit(&app_p, "content", p.bytes_done, p.bytes_total);
            },
            cancel_requested,
        )
        .await
    }

    async fn runtime(&mut self, manifest: &Ut99Manifest) -> Result<Option<String>, String> {
        let root = self.root;
        let downloads = root.join(ncp_host::ut99::owner::DOWNLOADS);
        repair_runtime(&game_dir(root), self.arch, system_runtime(), || async {
            super::install::make_downloads(&downloads)
                .map_err(|e| format!("couldn't create the UT99 folder {}: {e}", root.display()))?;
            let client =
                super::net_client(ncp_net::ClientConfig::default()).map_err(|e| e.to_string())?;
            place_runtime_files(self.app, manifest, &downloads, &client, root, self.slot).await
        })
        .await
    }
}

/// Repair what the last Verify found, as described in the [module
/// documentation](self), then the tab's status with what could not be
/// repaired in its notes. Reports `ut99-progress` events; the game's part
/// can be cancelled ([`super::install::ut99_cancel`]) until its switch.
/// An error means nothing in the game folder changed; once something did,
/// a stop comes back as a note with `finished` false.
/// `consent` is the previous build the player agreed to replace and
/// `runtime_consent` the player's yes to installing Microsoft's Visual C++
/// runtime first. When the game's part would replace another previous
/// build, or needs that runtime without the yes, nothing is done, the
/// Verify still stands and the answer asks ([`Ut99Status::confirm_previous`],
/// [`Ut99Repair::confirm_runtime`]). With `backup`, once every answer is
/// in, the settings of the game in use are backed up before the game's
/// files are made again (a Repair of PG's or the runtime files only takes
/// none). `taken` is the settings backup the question this request answers
/// said was already made: only that continuation uses and tells it; any
/// other Repair drops it.
#[tauri::command]
pub async fn ut99_repair(
    app: AppHandle,
    consent: Option<PreviousBuild>,
    runtime_consent: Option<bool>,
    backup: bool,
    taken: Option<String>,
) -> Result<Ut99Repair, Ut99InstallError> {
    let slot = InstallSlot::claim()?;
    let installing = Installing::start();
    let state_file = state::path(&app)?;
    let kept = KeptBefore::count(&state_file);
    let (root, record) = installed_root(&state_file)?;
    let game = game_dir(&root);
    let found = take_found(&content::tree_of_game(&game))?;
    if game_running_in(&root) {
        return Err(REPAIR_WHILE_OPEN.into());
    }
    tracing::info!(
        game = found.game,
        pg_differ = found.pg_differ.len(),
        pg_absent = found.pg_absent.len(),
        runtime = found.runtime,
        "UT99 repair starts"
    );
    let mut steps = Live {
        app: &app,
        state_file: &state_file,
        root: &root,
        arch: record.arch,
        slot: &slot,
    };
    let consent = Consent {
        previous: consent.as_ref(),
        runtime: runtime_consent.unwrap_or(false),
        backup,
        shown: taken.as_deref(),
    };
    let ended = repair_with(&mut steps, &found, consent).await?;
    // Released first: the status reports a running install as "busy".
    drop(installing);
    drop(slot);
    let mut status = current_status(&state_file, None)?;
    match ended {
        Ended::Ask(questions) => {
            *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
            status.confirm_previous = questions.previous.map(|p| *p);
            let taken =
                repair_taken(&root).map_or_else(Ut99RepairTaken::default, |t| Ut99RepairTaken {
                    backup_taken: Some(t.backup),
                    pruned: t.pruned,
                });
            Ok(Ut99Repair {
                status,
                finished: false,
                confirm_runtime: questions.runtime,
                taken,
            })
        }
        Ended::Done {
            build_note,
            files_note,
            runtime_note,
            finished,
        } => {
            status.runtime_note = runtime_note;
            status.files_note = files_note;
            status.build_note = build_note;
            status.kept_moved = kept.moved(&state_file);
            Ok(Ut99Repair {
                status,
                finished,
                confirm_runtime: false,
                taken: Ut99RepairTaken::default(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use ncp_host::ut99::record::FileHash;
    use ncp_manifest::ut99::Artifact;
    use ncp_manifest::Sha256Digest;

    use super::*;

    fn found(game: bool, differ: usize, absent: usize, runtime: bool) -> Found {
        Found {
            tree: content::tree_of_game(Path::new("/nowhere/game")),
            game,
            pg_differ: (0..differ).map(|i| format!("Maps/{i}.unr")).collect(),
            pg_absent: (0..absent)
                .map(|i| format!("Maps/missing-{i}.unr"))
                .collect(),
            pg_list: Some(Sha256Digest::from_bytes([7; 32])),
            runtime,
        }
    }

    /// A list entry with digest `n`.
    fn list(n: u8) -> Artifact {
        Artifact {
            url: "https://example.test/index.json".into(),
            sha256: Sha256Digest::from_bytes([n; 32]),
            size_bytes: 1,
        }
    }

    /// Steps that record what ran and answer as told.
    #[derive(Default)]
    struct Fake {
        content: Option<Artifact>,
        cancel_during_manifest: bool,
        cancel_during_game: bool,
        cancelled: bool,
        game: Option<GameRepair>,
        files: Option<Result<FilesRepaired, String>>,
        runtime: Option<Result<Option<String>, String>>,
        ran: Vec<&'static str>,
        consent: Option<(bool, bool)>,
        /// The PG list digest the game step was given.
        pg_list: Option<Option<Sha256Digest>>,
    }

    impl RepairSteps for Fake {
        fn cancelled(&self) -> bool {
            self.cancelled
        }

        fn game_running(&self) -> bool {
            false
        }

        async fn manifest(&mut self) -> Result<Ut99Manifest, String> {
            self.ran.push("manifest");
            self.cancelled |= self.cancel_during_manifest;
            let mut m = manifest_with_tree(None);
            m.content = self.content.clone();
            Ok(m)
        }

        async fn game(
            &mut self,
            _manifest: &Ut99Manifest,
            consent: Consent<'_>,
            pg_list: Option<Sha256Digest>,
        ) -> Result<GameRepair, Ut99InstallError> {
            self.ran.push("game");
            self.consent = Some((consent.previous.is_some(), consent.runtime));
            self.pg_list = Some(pg_list);
            self.cancelled |= self.cancel_during_game;
            Ok(self.game.take().unwrap_or(GameRepair::Done(None)))
        }

        async fn files(
            &mut self,
            _manifest: &Ut99Manifest,
            _found: &Found,
        ) -> Result<FilesRepaired, String> {
            self.ran.push("files");
            self.files.take().unwrap_or(Ok(FilesRepaired {
                note: None,
                finished: true,
                changed: true,
                placed: None,
            }))
        }

        async fn runtime(&mut self, _manifest: &Ut99Manifest) -> Result<Option<String>, String> {
            self.ran.push("runtime");
            self.runtime.take().unwrap_or(Ok(None))
        }
    }

    fn run(
        fake: &mut Fake,
        found: &Found,
        consent: Consent<'_>,
    ) -> Result<Ended, Ut99InstallError> {
        tauri::async_runtime::block_on(repair_with(fake, found, consent))
    }

    fn previous() -> PreviousBuild {
        PreviousBuild {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([3; 32]),
            set_aside_at: None,
            note: None,
            tree: Some("tree".into()),
        }
    }

    /// A cancel accepted while the manifest is fetched: no question, and
    /// the game's part never starts. One accepted while the game's part
    /// decides its questions ends it instead of the question.
    #[test]
    fn a_cancel_during_the_manifest_returns_no_question_and_moves_nothing() {
        let damaged = found(true, 0, 0, false);
        let ask = || {
            GameRepair::Ask(RepairQuestions {
                previous: Some(Box::new(previous())),
                runtime: false,
            })
        };
        let mut fake = Fake {
            cancel_during_manifest: true,
            game: Some(ask()),
            ..Fake::default()
        };
        assert_eq!(
            run(&mut fake, &damaged, Consent::default()).unwrap_err(),
            "cancelled"
        );
        assert_eq!(fake.ran, ["manifest"]);
        let mut fake = Fake {
            cancel_during_game: true,
            game: Some(ask()),
            ..Fake::default()
        };
        assert_eq!(
            run(&mut fake, &damaged, Consent::default()).unwrap_err(),
            "cancelled"
        );
    }

    /// PG's list must be the one Verify checked: withdrawn or another one
    /// stops before the game's files are made again; the same one runs.
    #[test]
    fn repair_stops_before_anything_when_pg_s_list_changed_since_verify() {
        let verified = found(true, 0, 1, false);
        for now in [None, Some(list(8))] {
            let mut fake = Fake {
                content: now,
                ..Fake::default()
            };
            assert_eq!(
                run(&mut fake, &verified, Consent::default()).unwrap_err(),
                PG_CHANGED_SINCE_VERIFY
            );
            assert_eq!(fake.ran, ["manifest"], "nothing rebuilt or placed");
        }
        let mut fake = Fake {
            content: Some(list(7)),
            ..Fake::default()
        };
        assert!(matches!(
            run(&mut fake, &verified, Consent::default()).unwrap(),
            Ended::Done { finished: true, .. }
        ));
        assert_eq!(fake.ran, ["manifest", "game", "files"]);
        // Nothing of PG's to repair: their list does not matter.
        let mut fake = Fake::default();
        run(&mut fake, &found(true, 0, 0, false), Consent::default()).unwrap();
        assert_eq!(fake.ran, ["manifest", "game"]);
    }

    /// PG's part changed nothing: a later stop is the error it is, not
    /// "stopped after it had changed files".
    #[test]
    fn changed_comes_from_what_changed_not_from_an_answer() {
        let mut fake = Fake {
            content: Some(list(7)),
            files: Some(Ok(FilesRepaired {
                note: Some("PG's copy couldn't be put in.".into()),
                finished: false,
                changed: false,
                placed: None,
            })),
            runtime: Some(Err("cancelled".into())),
            ..Fake::default()
        };
        let out = run(&mut fake, &found(false, 1, 0, true), Consent::default());
        assert_eq!(out.unwrap_err(), "cancelled");
        let mut fake = Fake {
            content: Some(list(7)),
            runtime: Some(Err("boom".into())),
            ..Fake::default()
        };
        let Ended::Done { runtime_note, .. } =
            run(&mut fake, &found(false, 1, 0, true), Consent::default()).unwrap()
        else {
            panic!("not done");
        };
        assert!(runtime_note
            .unwrap()
            .starts_with("boom Repair stopped after"));
    }

    /// The game's questions come back together, nothing after them runs,
    /// and the answers given go to the game's part.
    #[test]
    fn the_game_s_questions_come_back_before_anything_else_runs() {
        let q = RepairQuestions {
            previous: Some(Box::new(previous())),
            runtime: true,
        };
        let mut fake = Fake {
            content: Some(list(7)),
            game: Some(GameRepair::Ask(q.clone())),
            ..Fake::default()
        };
        let out = run(&mut fake, &found(true, 1, 1, true), Consent::default()).unwrap();
        assert_eq!(out, Ended::Ask(q));
        assert_eq!(fake.ran, ["manifest", "game"]);
        let agreed = previous();
        let mut fake = Fake {
            content: Some(list(7)),
            ..Fake::default()
        };
        run(
            &mut fake,
            &found(true, 0, 0, false),
            Consent {
                previous: Some(&agreed),
                runtime: true,
                backup: false,
                shown: None,
            },
        )
        .unwrap();
        assert_eq!(fake.consent, Some((true, true)));
    }

    /// The game step is held to Verify's PG list only when PG's files are
    /// repaired with it: a game-only Repair gives it none.
    #[test]
    fn the_game_step_gets_verify_s_pg_list_only_with_pg_work() {
        for (differ, absent, want) in [
            (1, 0, Some(Sha256Digest::from_bytes([7; 32]))),
            (0, 2, Some(Sha256Digest::from_bytes([7; 32]))),
            (0, 0, None),
        ] {
            let mut fake = Fake {
                content: Some(list(7)),
                ..Fake::default()
            };
            run(
                &mut fake,
                &found(true, differ, absent, false),
                Consent::default(),
            )
            .unwrap();
            assert_eq!(fake.pg_list, Some(want), "{differ} {absent}");
        }
    }

    #[test]
    fn repair_says_in_one_sentence_what_it_will_do() {
        assert_eq!(repair_sentence(&found(false, 0, 0, false)), None);
        assert_eq!(
            repair_sentence(&found(false, 0, 0, true)).unwrap(),
            "Repair puts the Visual C++ runtime files back."
        );
        assert_eq!(
            repair_sentence(&found(true, 1, 2, true)).unwrap(),
            "Repair makes the game's files again from OldUnreal's patch, keeping your settings and your own files (this can download about 760 MB), moves 1 file of yours with PG's names into the kept folder and puts PG's copy in its place, downloads 2 missing PG files, and puts the Visual C++ runtime files back."
        );
        assert!(repair_sentence(&found(false, 2, 0, false))
            .unwrap()
            .contains("2 files of yours with PG's names into the kept folder and puts PG's copies in their place"));
    }

    #[test]
    fn repair_needs_a_verify_of_the_same_install() {
        let now = content::tree_of_game(Path::new("/nowhere/game"));
        *FOUND.lock().unwrap() = None;
        assert_eq!(take_found(&now).unwrap_err(), VERIFY_FIRST);
        *FOUND.lock().unwrap() = Some(found(true, 0, 0, false));
        let other = content::tree_of_game(Path::new("/elsewhere/game"));
        assert_eq!(take_found(&other).unwrap_err(), CHANGED_SINCE_VERIFY);
        // Taken by that refusal too: one Verify, one Repair.
        assert_eq!(take_found(&now).unwrap_err(), VERIFY_FIRST);
        *FOUND.lock().unwrap() = Some(found(true, 0, 0, false));
        assert!(take_found(&now).unwrap().game);
    }

    fn hashed(dir: &Path, files: &[(&str, &[u8])]) -> BuildRecord {
        for (path, bytes) in files {
            let p = dir.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        let names: BTreeSet<String> = files.iter().map(|(p, _)| (*p).to_string()).collect();
        let hashes = tree::hash_files(dir, &names, |_, _| {}).unwrap();
        BuildRecord {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: names,
            hashes,
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
    }

    #[test]
    fn verify_names_the_games_files_by_class_and_ignores_the_players() {
        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        let record = hashed(
            &game,
            &[
                ("System/Core.dll", b"core"),
                ("System/Engine.dll", b"engine"),
                ("Maps/CTF-Face.unr", b"face"),
            ],
        );
        fs::write(game.join("System/User.ini"), b"mine").unwrap();
        fs::remove_file(game.join("System/Engine.dll")).unwrap();
        fs::write(game.join("Maps/CTF-Face.unr"), b"FACE").unwrap();
        let check = tree::check_installed(&game, &record, None, |_, _| {}).unwrap();
        let answer = game_files(&check, false, None);
        assert_eq!(answer.missing, ["System\\Engine.dll"]);
        assert_eq!(answer.changed, ["Maps\\CTF-Face.unr"]);
        assert_eq!(answer.note, None);

        // A record without digests: said so, Reinstall named.
        let old = BuildRecord {
            hashes: Default::default(),
            ..record
        };
        let check = tree::check_installed(&game, &old, None, |_, _| {}).unwrap();
        let answer = game_files(&check, false, None);
        assert_eq!(answer.checked, 0);
        assert!(answer.note.unwrap().contains("click Clean reinstall"));
    }

    #[test]
    fn verify_names_pg_files_missing_and_differing() {
        let totals = Totals {
            other: vec!["Maps/CTF-Mine.unr".into()],
            absent: vec!["System/PGPack.u".into()],
            linked: vec!["Maps/CTF-Linked.unr".into()],
            ..Totals::default()
        };
        assert_eq!(
            pg_files(&totals),
            Ut99PgFiles {
                missing: vec!["System\\PGPack.u".into()],
                differ: vec!["Maps\\CTF-Mine.unr".into()],
                linked: vec!["Maps\\CTF-Linked.unr".into()],
                note: None,
            }
        );
    }

    /// Without PG's list, Verify says PG's files were not checked; with a
    /// list and nothing missing, they are all in place (no note).
    #[test]
    fn pg_files_without_a_list_are_not_checked_rather_than_in_place() {
        let (unlisted, totals) = pg_answer(Ok(None));
        assert_eq!(unlisted.note.as_deref(), Some(PG_UNLISTED));
        assert!(totals.is_none());
        let (listed, totals) = pg_answer(Ok(Some(Totals::default())));
        assert_eq!(listed, Ut99PgFiles::default());
        assert!(totals.is_some());
    }

    /// A missing system runtime is its own finding: not one of the local
    /// files Repair puts back, and not "nothing missing".
    #[test]
    fn a_needed_system_runtime_is_named_apart_from_the_local_files() {
        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        fs::create_dir_all(game.join("System")).unwrap();
        let system = Some(RuntimeState::Missing);
        let answer = runtime_files(&game, Arch::WindowsAmd64, system).unwrap();
        assert!(answer.missing.is_empty(), "{answer:?}");
        assert!(answer.installer_needed);
        assert!(
            !runtime_files(&game, Arch::WindowsAmd64, Some(RuntimeState::Ok))
                .unwrap()
                .installer_needed
        );
        let found = Found {
            tree: content::tree_of_game(&game),
            game: false,
            pg_differ: vec![],
            pg_absent: vec![],
            pg_list: None,
            runtime: false,
        };
        assert_eq!(repair_sentence(&found), None, "Repair does not claim it");
    }

    #[test]
    fn verify_names_the_runtime_files_that_belong_next_to_the_game() {
        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        fs::create_dir_all(game.join("System")).unwrap();
        // Wine's stand-ins in the system folder: the files belong next to
        // the game, and none is there.
        let missing =
            runtime_missing(&game, Arch::WindowsAmd64, Some(RuntimeState::WineBuiltin)).unwrap();
        assert_eq!(
            missing,
            vcruntime::DLLS.map(|d| format!("System\\{d}")).to_vec()
        );
        // The 32-bit build needs none; a good system runtime is enough.
        assert!(
            runtime_missing(&game, Arch::WindowsX86, Some(RuntimeState::WineBuiltin))
                .unwrap()
                .is_empty()
        );
        assert!(
            runtime_missing(&game, Arch::WindowsAmd64, Some(RuntimeState::Ok))
                .unwrap()
                .is_empty()
        );
    }

    /// The game's `System` folder is a link to another place: Verify stops
    /// with the tab's sentence and reads nothing through it.
    #[cfg(unix)]
    #[test]
    fn verify_stops_at_a_system_folder_linked_out_of_the_install() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        let outside = dir.path().join("outside");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("Core.dll"), b"core").unwrap();
        symlink(&outside, game.join("System")).unwrap();

        let err = runtime_missing(&game, Arch::WindowsAmd64, Some(RuntimeState::WineBuiltin))
            .unwrap_err();
        assert!(err.contains("does not read through"), "{err}");
        let record = BuildRecord {
            hashes: [(
                "System/Core.dll".to_string(),
                FileHash {
                    size_bytes: 4,
                    sha256: Sha256Digest::from_bytes([1; 32]),
                },
            )]
            .into(),
            ..hashed(&dir.path().join("other"), &[("x", b"x")])
        };
        let err = tree::check_installed(&game, &record, None, |_, _| {}).unwrap_err();
        assert!(
            err.to_string()
                .starts_with(&game.join("System").display().to_string()),
            "{err}"
        );
    }

    fn manifest_with_tree(tree: Option<&Artifact>) -> Ut99Manifest {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-17T00:00:00Z",
            "expires_at": "2027-03-17T00:00:00Z",
            "sequence": 1,
            "min_launcher_version": "1.0.0",
            "base_game": { "urls": ["https://example.test/iso"], "sha256": Sha256Digest::from_bytes([9; 32]).to_string(), "size_bytes": 1 },
            "stable": {
                "tag": "v469f-rc7",
                "windows_amd64": { "url": "https://example.test/p", "sha256": Sha256Digest::from_bytes([1; 32]).to_string(), "size_bytes": 1 },
                "windows_amd64_tree": tree,
            },
        }))
        .unwrap()
    }

    #[test]
    fn verify_reads_the_published_list_of_the_installed_build_only() {
        let dir = tempfile::tempdir().unwrap();
        let record = hashed(dir.path(), &[("System/UnrealTournament.exe", b"MZ")]);
        let never = |_: String, _: u64| -> std::future::Ready<Result<Vec<u8>, ncp_net::NetError>> {
            panic!("no list to fetch")
        };
        let none = tauri::async_runtime::block_on(installed_list(
            &manifest_with_tree(None),
            &record,
            never,
        ));
        assert_eq!(none, Ok(None));

        let doc = |patch: Sha256Digest| {
            serde_json::to_vec(&serde_json::json!({
                "schema": 1,
                "tag": "v469f-rc7",
                "arch": "windows_amd64",
                "patch_sha256": patch.to_string(),
                "image_sha256": ncp_host::ut99::stage::APPROVED_IMAGE,
                "files": [{ "path": "System/UnrealTournament.exe", "size_bytes": 2, "sha256": record.hashes["System/UnrealTournament.exe"].sha256.to_string() }],
            }))
            .unwrap()
        };
        let entry = |bytes: &[u8]| {
            let file = dir.path().join("tree.json");
            fs::write(&file, bytes).unwrap();
            let names = BTreeSet::from(["tree.json".to_string()]);
            let hash = tree::hash_files(dir.path(), &names, |_, _| {}).unwrap()["tree.json"];
            Artifact {
                url: "https://example.test/tree.json".into(),
                sha256: hash.sha256,
                size_bytes: hash.size_bytes,
            }
        };
        let mine = doc(record.sha256);
        let got = tauri::async_runtime::block_on(installed_list(
            &manifest_with_tree(Some(&entry(&mine))),
            &record,
            |_, _| async { Ok(mine.clone()) },
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            got.files["System/UnrealTournament.exe"],
            FileHash {
                size_bytes: 2,
                sha256: record.hashes["System/UnrealTournament.exe"].sha256
            }
        );
        // A list for another patch archive of the release is not this
        // install's: checked against its record only, without a note.
        let other = doc(Sha256Digest::from_bytes([5; 32]));
        let got = tauri::async_runtime::block_on(installed_list(
            &manifest_with_tree(Some(&entry(&other))),
            &record,
            |_, _| async { Ok(other.clone()) },
        ));
        assert_eq!(got, Ok(None));
    }

    /// PG's files went in, then the runtime step was cancelled or couldn't
    /// put its files back: the Repair didn't finish, and it still names
    /// what it put in.
    #[test]
    fn pg_files_placed_before_a_runtime_stop_are_still_named() {
        let placed =
            "Before it stopped, Repair put PG's copy of Maps\\missing-0.unr into the game.";
        for runtime in [
            Err("cancelled".to_string()),
            Ok(Some("The runtime files couldn't be put back.".to_string())),
        ] {
            let mut fake = Fake {
                content: Some(list(7)),
                files: Some(Ok(FilesRepaired {
                    note: None,
                    finished: true,
                    changed: true,
                    placed: Some(placed.into()),
                })),
                runtime: Some(runtime),
                ..Fake::default()
            };
            let Ended::Done {
                files_note,
                runtime_note,
                finished,
                ..
            } = run(&mut fake, &found(false, 0, 1, true), Consent::default()).unwrap()
            else {
                panic!("not done");
            };
            assert!(!finished);
            assert!(runtime_note.is_some());
            assert_eq!(files_note.as_deref(), Some(placed));
        }
        // Finished: nothing more to say.
        let mut fake = Fake {
            content: Some(list(7)),
            files: Some(Ok(FilesRepaired {
                note: None,
                finished: true,
                changed: true,
                placed: Some(placed.into()),
            })),
            ..Fake::default()
        };
        let Ended::Done { files_note, .. } =
            run(&mut fake, &found(false, 0, 1, true), Consent::default()).unwrap()
        else {
            panic!("not done");
        };
        assert_eq!(files_note, None);
    }
}
