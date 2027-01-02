//! The season's game: check what is published, download what is missing,
//! install it, see that it is right, and start it.
//!
//! Downloads fill the launcher's own folder ([`ncp_host::vault`]). An older
//! kind of release ends there. One with a game for this PC is unpacked into a
//! folder the player can choose, and never into or over another game
//! ([`ncp_host::season`]).
//!
//! - [`wire`]: the fixed addresses and how each answer is read.
//! - [`state`]: what is known, who may change it, and what the page is told.
//! - [`job`]: the download, step by step.
//! - [`install`]: what comes after it: installing, repairing, playing.
//! - [`settings`]: what the game draws with, and settings from UT4 4.15.
//! - here: the real network, folders and programs, and the commands. As with
//!   the sign-in, each command returns the state at once, and
//!   `season-download-changed`, which carries nothing, says when to ask again.
//!
//! The page asks for an action and gets [`DownloadView`]. Two commands take
//! something from it, one of two renderers and some of five categories, by
//! names that are all known here. So no path, address or option can come from
//! there. It never sees an address, a digest or the text of an error. It does
//! see where the game goes, the names of files that are in its way, and where
//! the copies of replaced settings are; of what is in those settings, nothing.
//! Without a verified session it sees nothing at all.
//!
//! Nothing in this module logs.

mod install;
mod job;
mod settings;
mod state;
#[cfg(test)]
mod tests;
mod wire;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ncp_host::season::import::Category;
use ncp_host::season::platform;
use ncp_host::season::play::{self, NotStarted, Plan, PlayerName, Renderer, Started};
use ncp_host::vault::Vault;
use ncp_manifest::season::Target;
use ncp_net::{NetError, RangedBody, RangedClient, RangedHead, RangedLost, StrictResponse};
use tauri::async_runtime::spawn;
use tauri::{AppHandle, Emitter, Manager, State};

use super::flow::Season;
use super::wire::Reply;
use super::{keys, Launcher, CONNECT_TIMEOUT};
use job::Job;
use state::{Body, DownloadView, Downloads, Place, Rules, World};
use wire::{Ask, Link};

/// The inventory may be a few megabytes on a slow line.
pub(super) const ASK_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest silence of the storage before a download counts as cut off.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// The folder in the launcher's own local data.
const FOLDER: &str = "season-elim-s6";
/// The record of the newest accepted release, in the launcher's own settings.
const RECORD: &str = "season-elim-s6-accepted.json";
/// The note about where the game is, in the same place.
const CHOSEN: &str = "season-elim-s6-install.json";
/// The choice of a renderer, in the same place.
const PREFS: &str = "season-elim-s6-prefs.json";

/// The one set of downloads of this run, as Tauri keeps it for the commands.
pub struct SharedDownloads(Arc<Downloads<Launcher>>);

pub(super) fn storage_client() -> Option<RangedClient> {
    RangedClient::new(CONNECT_TIMEOUT, IDLE_TIMEOUT).ok()
}

/// An answer that is too long is still an answer: one with nothing in it, which
/// no reader accepts. Asking again would only bring it again.
fn reply(answer: Result<StrictResponse, NetError>) -> Reply {
    match answer {
        Ok(answer) => Some(answer),
        Err(NetError::ResponseTooLarge { .. }) => Some(StrictResponse {
            status: 200,
            retry_after: None,
            body: Vec::new(),
        }),
        Err(_) => None,
    }
}

impl World for Launcher {
    type Body = RangedBody;

    async fn ask(&self, ask: Ask<'_>) -> Reply {
        let client = self.files.as_ref()?;
        reply(
            client
                .send(ask.method(), &ask.url(), &[ask.header()], ask.limit())
                .await,
        )
    }

    async fn open(&self, link: &Link, from: u64) -> Result<(RangedHead, RangedBody), RangedLost> {
        let storage = self.storage.as_ref().ok_or(RangedLost)?;
        storage.get(link.expose(), from).await
    }

    fn free_space(&self, folder: &Path) -> Option<u64> {
        ncp_host::disk::available_space(folder)
    }

    fn drive(&self, folder: &Path) -> Option<u64> {
        platform::drive(folder)
    }

    async fn pick_folder(&self, start: Option<PathBuf>) -> Option<PathBuf> {
        use tauri_plugin_dialog::DialogExt;
        let (tell, told) = tokio::sync::oneshot::channel();
        // It may stay open after a sign-out, so it doesn't say for what.
        let mut dialog = self.app.dialog().file().set_title("Choose a folder");
        if let Some(start) = start {
            dialog = dialog.set_directory(start);
        }
        if let Some(window) = self.app.get_webview_window("main") {
            dialog = dialog.set_parent(&window);
        }
        dialog.pick_folder(move |picked| {
            let _ = tell.send(picked.and_then(|picked| picked.into_path().ok()));
        });
        told.await.ok().flatten()
    }

    fn classic_saved(&self) -> Option<PathBuf> {
        // Use the same Documents folder (or Linux prefix) as the Mod.ini
        // presets. Engine.ini is under Saved/Config/WindowsNoEditor.
        let engine = crate::commands::active_engine_ini(&self.app)?;
        Some(engine.parent()?.parent()?.parent()?.to_path_buf())
    }

    fn is_running(&self, game: &Path) -> bool {
        runs_in(game, &programs())
    }

    fn classic_is_running(&self) -> bool {
        runs_classic(&programs())
    }

    fn start_game(&self, plan: &Plan, name: Option<&PlayerName>) -> Result<Started, NotStarted> {
        play::start(plan, name)
    }

    fn progressed(&self) {
        let _ = self.app.emit("season-download-changed", ());
    }
}

impl Body for RangedBody {
    async fn next(&mut self, buffer: &mut Vec<u8>) -> Result<bool, RangedLost> {
        RangedBody::next(self, buffer).await
    }
}

/// A program that runs now: its name, and where it is if that can be told.
type Program = (String, Option<PathBuf>);

fn programs() -> Vec<Program> {
    use sysinfo::{ProcessRefreshKind, System, UpdateKind};
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessRefreshKind::new().with_exe(UpdateKind::Always));
    let programs = system.processes().values();
    programs
        .map(|program| {
            let place = program.exe().filter(|exe| !exe.as_os_str().is_empty());
            (program.name().to_string(), place.map(Path::to_path_buf))
        })
        .collect()
}

/// Whether `name` is the one of `program`. Linux cuts a program's name after 15
/// characters, and Windows may leave out the ending.
fn is_called(name: &str, program: &str) -> bool {
    name.len() >= 15 && program.starts_with(name)
}

/// Whether classic UT4 is one of `programs`, the native one or the one for
/// Windows under Wine. Its place doesn't matter: every installation has the
/// same settings.
fn runs_classic(programs: &[Program]) -> bool {
    let classic = ["ue4-win64-shipping.exe", "ue4-linux-shipping"];
    programs.iter().any(|(name, _)| {
        let name = name.to_ascii_lowercase();
        classic.iter().any(|program| is_called(&name, program))
    })
}

/// Whether one of `programs` runs from the folder `game`. One with the game's
/// name that hides where it is counts too: the folder is only cleaned up or
/// started from when that is certain to be fine.
fn runs_in(game: &Path, programs: &[Program]) -> bool {
    let plain = |path: &Path| {
        let text = path.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        if cfg!(windows) {
            PathBuf::from(text.to_ascii_lowercase())
        } else {
            PathBuf::from(text)
        }
    };
    let game = plain(game);
    let is_game = |name: &str| {
        [Target::Windows, Target::Linux].iter().any(|target| {
            let (_, own) = target.program().rsplit_once('/').unwrap_or_default();
            is_called(name, own)
        })
    };
    programs.iter().any(|(name, place)| match place {
        Some(place) => plain(place).starts_with(&game),
        None => is_game(name),
    })
}

/// Called with the sign-in's own `init`. Asks the network nothing, and looks at
/// no file but the one with the choice of a renderer.
pub(super) fn init(app: &AppHandle, season: Arc<Season<Launcher>>) {
    let place = || {
        let data = app.path().app_local_data_dir().ok()?;
        let settings = app.path().app_config_dir().ok()?;
        let profiles = platform::profiles();
        let keep_out = [Some(&data), Some(&settings), profiles.as_ref()];
        Some(Place {
            vault: Vault::new(&data, FOLDER),
            record: settings.join(RECORD),
            chosen: settings.join(CHOSEN),
            prefs: settings.join(PREFS),
            usual: platform::usual_folder().map(|(base, name)| (base, name.to_string())),
            keep_out: keep_out.into_iter().flatten().cloned().collect(),
            profiles,
        })
    };
    let rules = Rules {
        keys: keys::trust_root(),
        version: app.package_info().version.clone(),
        target: platform::host(),
    };
    app.manage(SharedDownloads(Arc::new(Downloads::new(
        season,
        place(),
        rules,
    ))));
}

/// Start the accepted work, if any, and say how things stand.
fn go(downloads: &Arc<Downloads<Launcher>>, job: Option<Job>) -> DownloadView {
    if let Some(job) = job {
        spawn(downloads.clone().run(job));
    }
    downloads.view()
}

/// The current state. Never asks the network. The first time in a session it
/// also has a look at what is installed.
#[tauri::command]
pub fn season_download_status(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_look())
}

/// Look at what is published.
#[tauri::command]
pub fn season_download_check(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_check())
}

/// Download the release that was found and install it, or go on with that. Does
/// nothing while it already happens.
#[tauri::command]
pub fn season_download_start(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_start())
}

/// Stop, and keep what has arrived.
#[tauri::command]
pub fn season_download_pause(downloads: State<'_, SharedDownloads>) -> DownloadView {
    downloads.0.pause();
    downloads.0.view()
}

/// Stop, and remove what is unfinished.
#[tauri::command]
pub fn season_download_cancel(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_cancel())
}

/// Open the system's folder picker for the place of the game.
#[tauri::command]
pub fn season_download_choose(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_choose())
}

/// Read the installed game, and make it anew if something is wrong with it.
#[tauri::command]
pub fn season_download_repair(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_repair())
}

/// Start the installed game.
#[tauri::command]
pub fn season_download_play(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_play())
}

/// Choose what the game draws with on Windows. Not on the page's own thread: it
/// writes a file.
#[tauri::command(async)]
pub fn season_download_renderer(
    downloads: State<'_, SharedDownloads>,
    renderer: Renderer,
) -> DownloadView {
    downloads.0.set_renderer(renderer);
    downloads.0.view()
}

/// Look which settings could be taken over from UT4 4.15. Writes nothing.
#[tauri::command]
pub fn season_import_preview(downloads: State<'_, SharedDownloads>) -> DownloadView {
    go(&downloads.0, downloads.0.begin_preview())
}

/// Take these over, as they are shown.
#[tauri::command]
pub fn season_import_apply(
    downloads: State<'_, SharedDownloads>,
    categories: Vec<Category>,
) -> DownloadView {
    go(&downloads.0, downloads.0.begin_import(&categories))
}

/// Put away what is shown about them.
#[tauri::command]
pub fn season_import_close(downloads: State<'_, SharedDownloads>) -> DownloadView {
    downloads.0.close_import();
    downloads.0.view()
}
