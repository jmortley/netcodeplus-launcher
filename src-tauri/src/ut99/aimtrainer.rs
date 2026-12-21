//! UT99 tab: the "Aim trainer" button. RT's aim trainer comes with PG's maps
//! ([`ncp_host::ut99::aimtrainer`]); the button shows when the game holds
//! one complete PG release of it, and starts the game the way Play does
//! ([`start_game`]), on the trainer's map and game type. The release shown
//! comes from the verified index.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use ncp_host::ut99::aimtrainer::{self, DigestCache, Trainer, START};
use ncp_host::ut99::content::ContentFile;
use ncp_host::ut99::owner;
use ncp_host::ut99::switch::game_dir;
use serde::Serialize;
use tauri::AppHandle;

use super::content::{tree_of_game, with_index, TreeKey};
use super::install::start_game;
use super::state;

/// Digests of the trainer's files, kept between calls, for one tree: a
/// switch, Reinstall or going back starts over.
static DIGESTS: Mutex<Option<(TreeKey, DigestCache)>> = Mutex::new(None);

/// The refusal while the game runs: a new start would go to the open game.
const GAME_RUNNING: &str =
    "Close Unreal Tournament first — the aim trainer starts a game of its own.";

/// The line shown instead of the button when a file differs from PG's.
const DIFFERS: &str =
    "Your aim trainer files differ from PG's, so the button is off. Remove them from the game folder and PG's copy comes back.";

/// The line and the refusal when a trainer file in the game is a link.
const LINKED: &str = "An aim trainer file in the game folder is a link to a file somewhere else, so the button is off. Put the file itself there in place of the link.";

/// The refusal when the files are not (or no longer) all there.
const NOT_READY: &str = "The aim trainer isn't in your game yet. It comes with PG's maps.";

/// The refusal while an update is half done.
const UPDATING: &str =
    "The aim trainer is being updated. It finishes while the game is closed; try again then.";

/// What the tab shows for the trainer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ut99AimTrainer {
    /// The game holds a complete PG release: show the button.
    pub ready: bool,
    /// The release the button starts, when the index names it.
    pub version: Option<String>,
    /// One more line; empty shows nothing.
    pub line: String,
    /// `line` is a problem (shown as a warning).
    pub problem: bool,
}

/// Where the trainer stands in the game folder `game`, and the release the
/// last verified index names.
fn trainer_state(game: &Path) -> (Trainer, Option<String>) {
    let found = with_index(game, |index| {
        index.map(|i| (aimtrainer::group_files(i), aimtrainer::version(i)))
    });
    state_with(game, found)
}

/// [`trainer_state`] with `found`, the trainer's files and release as the
/// index loaded for this tree names them; `None` before one is loaded.
fn state_with(
    game: &Path,
    found: Option<(Vec<ContentFile>, Option<String>)>,
) -> (Trainer, Option<String>) {
    let Some((files, version)) = found else {
        return (Trainer::Absent, None);
    };
    let tree = tree_of_game(game);
    let mut digests = DIGESTS.lock().unwrap_or_else(PoisonError::into_inner);
    if digests.as_ref().is_none_or(|(t, _)| *t != tree) {
        *digests = Some((tree, DigestCache::default()));
    }
    let cache = &mut digests.as_mut().expect("set just above").1;
    // A file that can't be read counts as not there.
    let state = aimtrainer::state(&files, game, cache).unwrap_or(Trainer::Absent);
    (state, version)
}

fn view_of(state: &Trainer, current: Option<&str>) -> Ut99AimTrainer {
    let view = |ready, version: Option<&str>, line: String, problem| Ut99AimTrainer {
        ready,
        version: version.map(str::to_string),
        line,
        problem,
    };
    match state {
        Trainer::Ready => view(true, current, String::new(), false),
        Trainer::Older(installed) => view(
            true,
            Some(installed),
            match current {
                Some(v) => format!("{v} is ready to replace it when the game is closed."),
                None => "A newer version replaces it when the game is closed.".into(),
            },
            false,
        ),
        Trainer::Updating => view(
            false,
            None,
            match current {
                Some(v) => format!("Aim trainer: updating to {v}."),
                None => "Aim trainer: updating.".into(),
            },
            false,
        ),
        Trainer::Absent => view(false, None, String::new(), false),
        Trainer::Differs => view(false, None, DIFFERS.into(), true),
        Trainer::Linked => view(false, None, LINKED.into(), true),
    }
}

/// The check right before the start: refused while the game runs, and
/// unless the game holds a complete PG release.
fn ready_to_start(
    game: &Path,
    running: impl FnOnce() -> bool,
    state: impl FnOnce(&Path) -> Trainer,
) -> Result<(), String> {
    if running() {
        return Err(GAME_RUNNING.into());
    }
    match state(game) {
        Trainer::Ready | Trainer::Older(_) => Ok(()),
        Trainer::Absent => Err(NOT_READY.into()),
        Trainer::Updating => Err(UPDATING.into()),
        Trainer::Differs => Err(DIFFERS.into()),
        Trainer::Linked => Err(LINKED.into()),
    }
}

/// Whether the button shows, and which release. Reads the trainer's files
/// from disk (each hashed once, then only when it changes); no network.
#[tauri::command]
pub async fn ut99_aimtrainer_status(app: AppHandle) -> Result<Ut99AimTrainer, String> {
    let path = state::path(&app)?;
    let root = state::read(&path)?.install_path;
    // Only a game the launcher built is looked at.
    let Some(root) = root.filter(|root| owner::installed(root).is_ok()) else {
        return Ok(view_of(&Trainer::Absent, None));
    };
    tauri::async_runtime::spawn_blocking(move || {
        let (state, version) = trainer_state(&game_dir(&root));
        view_of(&state, version.as_deref())
    })
    .await
    .map_err(|e| format!("the aim trainer check failed to run: {e}"))
}

/// Start the game on the aim trainer, as Play does, with
/// `DM-AimRange?game=AimTrainer.ATGame`. Refused while the game runs.
#[tauri::command]
pub async fn ut99_aimtrainer_launch(app: AppHandle) -> Result<(), String> {
    // The boundary's look: no guard while the game runs.
    start_game(&app, &[START], |game, inside| {
        ready_to_start(game, || inside.is_none(), |g| trainer_state(g).0)
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use super::super::install::game_command;
    use super::*;

    #[test]
    fn the_command_line_is_the_game_with_the_trainer_map_from_system() {
        let exe = PathBuf::from(r"C:\UT99\game\System64\UnrealTournament.exe");
        let work = PathBuf::from(r"C:\UT99\game\System64");
        let command = game_command(&exe, &work, &[START]);
        assert_eq!(command.get_program(), exe.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("DM-AimRange?game=AimTrainer.ATGame")]
        );
        assert_eq!(command.get_current_dir(), Some(work.as_path()));
        // Play's command line has no argument.
        assert_eq!(game_command(&exe, &work, &[]).get_args().count(), 0);
    }

    #[test]
    fn refused_while_the_game_runs_whatever_the_files() {
        let game = Path::new("game");
        assert_eq!(
            ready_to_start(game, || true, |_| Trainer::Ready),
            Err(GAME_RUNNING.to_string())
        );
        assert_eq!(ready_to_start(game, || false, |_| Trainer::Ready), Ok(()));
    }

    #[test]
    fn an_older_complete_release_starts_and_others_are_refused() {
        let game = Path::new("game");
        assert_eq!(
            ready_to_start(game, || false, |_| Trainer::Older("v1.3.0".into())),
            Ok(())
        );
        assert_eq!(
            ready_to_start(game, || false, |_| Trainer::Absent),
            Err(NOT_READY.to_string())
        );
        assert_eq!(
            ready_to_start(game, || false, |_| Trainer::Updating),
            Err(UPDATING.to_string())
        );
        assert_eq!(
            ready_to_start(game, || false, |_| Trainer::Differs),
            Err(DIFFERS.to_string())
        );
    }

    #[test]
    fn the_version_is_shown_only_for_the_release_the_game_holds() {
        let ready = view_of(&Trainer::Ready, Some("v1.4.0"));
        assert!(ready.ready);
        assert_eq!(ready.version.as_deref(), Some("v1.4.0"));
        assert!(ready.line.is_empty());
        // No version in the index: none shown.
        assert_eq!(view_of(&Trainer::Ready, None).version, None);
        let older = view_of(&Trainer::Older("v1.3.0".into()), Some("v1.4.0"));
        assert!(older.ready);
        assert_eq!(older.version.as_deref(), Some("v1.3.0"));
        assert_eq!(
            older.line,
            "v1.4.0 is ready to replace it when the game is closed."
        );
        let updating = view_of(&Trainer::Updating, Some("v1.4.0"));
        assert!(!updating.ready && !updating.problem);
        assert_eq!(updating.version, None);
        assert_eq!(updating.line, "Aim trainer: updating to v1.4.0.");
        let differs = view_of(&Trainer::Differs, Some("v1.4.0"));
        assert!(!differs.ready && differs.problem);
        assert_eq!(differs.version, None);
        assert_eq!(differs.line, DIFFERS);
        let absent = view_of(&Trainer::Absent, Some("v1.4.0"));
        assert!(!absent.ready && absent.line.is_empty() && absent.version.is_none());
    }

    /// A cold launcher: the tab asks about the trainer before the manifest
    /// request has loaded PG's index, so the first answer says nothing is
    /// there. The second ask, from disk once the index is loaded, finds the
    /// installed trainer.
    #[test]
    fn the_trainer_shows_once_the_index_arrives_after_the_first_ask() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        let files: Vec<ContentFile> = aimtrainer::FILES
            .iter()
            .map(|rel| {
                let path = game.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let body = format!("bytes of {rel}");
                std::fs::write(&path, &body).unwrap();
                let sha256 =
                    tauri::async_runtime::block_on(ncp_net::hash_file(&path, |_, _| {})).unwrap();
                ContentFile {
                    path: (*rel).into(),
                    guid: None,
                    sha256,
                    size_bytes: body.len() as u64,
                    download: ncp_manifest::ut99::Artifact {
                        url: "https://launcher.test/aimtrainer.zip".into(),
                        sha256,
                        size_bytes: 1,
                    },
                    groups: vec![aimtrainer::GROUP.into()],
                    needed_by: vec!["mod:aimtrainer".into()],
                    replaces: vec![],
                }
            })
            .collect();
        let (first, _) = state_with(&game, None);
        assert_eq!(first, Trainer::Absent);
        assert!(!view_of(&first, None).ready);
        let (again, version) = state_with(&game, Some((files, Some("v1.4.0".into()))));
        assert_eq!(again, Trainer::Ready);
        let shown = view_of(&again, version.as_deref());
        assert!(shown.ready);
        assert_eq!(shown.version.as_deref(), Some("v1.4.0"));
    }
}
