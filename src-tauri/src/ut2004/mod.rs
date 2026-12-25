//! UT2004 tab: the commands behind it, and its signed manifest.
//!
//! # Trust
//!
//! What the tab offers (patches, competitive settings, maps, servers) comes
//! from a manifest ([`ncp_manifest::ut2004`]). The launcher carries one of its
//! own ([`BUILT_IN`]), and once the community publishes a signed one, fetches
//! and verifies it exactly as the UT99 tab does its own: both signatures
//! before any parsing, then freshness and the replay floor. The keys are the
//! UT2004 publisher's alone. Until they are set below nothing is fetched.
//!
//! # Writes
//!
//! Every change to the install runs on a blocking thread, one at a time
//! ([`claim`]), and only while no UT2004 runs: the game rewrites its settings
//! files when it exits, and Windows locks its libraries.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use minisign_verify::PublicKey;
use ncp_host::ut2004::backup::{self, Backup};
use ncp_host::ut2004::mouse::{self, Mouse};
use ncp_host::ut2004::settings::{self, Change};
use ncp_host::ut2004::state::{self, Ut2004State};
use ncp_host::ut2004::{browser, connect, content, detect, patch, query, KEPT_FOLDER};
use ncp_host::{compat, ElevateError, LaunchOptions, Priority};
use ncp_manifest::ut2004::{Preset, Server, Ut2004Manifest};
use ncp_manifest::{ManifestSignatures, SlhDsaPublicKey, TrustRoot};
use semver::Version;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::ut99::{metadata_client, metadata_error, METADATA_TIMEOUT};

pub mod pug;

/// The manifest the launcher carries, used until a signed one is verified.
const BUILT_IN: &str = include_str!("built_in.json");

/// Where the signed manifest and its two signatures are published. Untrusted
/// like every URL; the signatures are the gate.
const MANIFEST_URL: &str = "https://tampro.ut2k4.com/launcher/files/manifest.json";

/// The manifest's minisign public key (second line of the `.pub` file). The
/// UT2004 publisher holds the secret half: see `docs/UT2004-PUBLISHING.md`.
const PUBLIC_KEY_B64: &str = "RWRy3y2oI01ZGKCdDuA+y3Xdu4gGga4I6wCBUhmqxdJkNaCk7Nj2GNYu";

/// The manifest's SLH-DSA-SHA2-256s public key.
const SLH_DSA_PUBLIC_KEY_B64: &str =
    "eHBUh4SpJ35r1l/0lILzCQgXPebiSCdINmS5GN4SrBUYTe3JZDGbNjfZPsHMLQIQGw0RBJXqv/FNc7nnkP58VQ==";

/// The public server list of 333networks' UT2004 master server. Volunteers
/// run it, so it is fetched at most once per [`LIST_FOR`].
const LIST_URL: &str = "https://ut2004master.333networks.com/json/ut2004?r=1000";
const LIST_FOR: Duration = Duration::from_secs(55);
const MAX_LIST_BYTES: u64 = 4 * 1024 * 1024;
/// Most listed servers asked directly.
const MAX_ASKED: usize = 80;

/// When the list was last fetched, and its servers with players.
static LIST: Mutex<Option<(Instant, Vec<String>)>> = Mutex::new(None);

/// The signed manifest verified in this run.
static VERIFIED: Mutex<Option<Ut2004Manifest>> = Mutex::new(None);
/// Why the last fetch of it failed.
static FETCH_ERROR: Mutex<Option<String>> = Mutex::new(None);
/// Serialises reads and writes of the state file.
static STATE_LOCK: Mutex<()> = Mutex::new(());
/// A change to the install is running.
static BUSY: AtomicBool = AtomicBool::new(false);
/// The player asked the running download to stop.
static CANCEL: AtomicBool = AtomicBool::new(false);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- state ----------------------------------------------------------------

fn state_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(crate::commands::state_path(app)?.with_file_name(state::STATE_FILE))
}

fn backups_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(crate::commands::state_path(app)?.with_file_name("ut2004-backups"))
}

fn read_state(app: &AppHandle) -> Result<Ut2004State, String> {
    let _guard = lock(&STATE_LOCK);
    state::read(&state_path(app)?).map_err(|e| e.to_string())
}

fn update_state(
    app: &AppHandle,
    change: impl FnOnce(&mut Ut2004State),
) -> Result<Ut2004State, String> {
    let path = state_path(app)?;
    let _guard = lock(&STATE_LOCK);
    let mut now = state::read(&path).map_err(|e| e.to_string())?;
    let before = now.clone();
    change(&mut now);
    if now != before {
        state::write(&path, &now).map_err(|e| e.to_string())?;
    }
    Ok(now)
}

/// The install in use: the one the player chose while it is still there, else
/// the first one found.
fn install(state: &Ut2004State) -> Option<PathBuf> {
    state
        .install_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|root| detect::is_install(root))
        .or_else(|| detect::installs().into_iter().next().map(|f| f.root))
}

fn install_or_err(app: &AppHandle) -> Result<PathBuf, String> {
    install(&read_state(app)?).ok_or_else(|| "Choose your UT2004 folder first.".into())
}

/// The game's program under `root`, spelt the way Windows spells paths: its
/// "Run as administrator" setting is stored under exactly that spelling.
fn game_exe(root: &Path) -> PathBuf {
    detect::GAME_EXE
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

/// Windows' `ERROR_ELEVATION_REQUIRED`: the program may only be started with
/// the permission prompt, which a plain spawn cannot show.
const ELEVATION_REQUIRED: i32 = 740;

fn needs_the_shell(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(ELEVATION_REQUIRED)
}

// ---- manifest -------------------------------------------------------------

fn built_in() -> Result<Ut2004Manifest, String> {
    Ut2004Manifest::parse_built_in(BUILT_IN).map_err(|e| e.to_string())
}

fn manifest() -> Result<Ut2004Manifest, String> {
    match &*lock(&VERIFIED) {
        Some(verified) => Ok(verified.clone()),
        None => built_in(),
    }
}

/// The publisher's keys, or `None` in a build without them.
fn trust_root() -> Result<Option<TrustRoot>, String> {
    if PUBLIC_KEY_B64.is_empty() || SLH_DSA_PUBLIC_KEY_B64.is_empty() {
        return Ok(None);
    }
    let bad = |e: String| format!("this launcher build has no valid UT2004 manifest key: {e}");
    Ok(Some(TrustRoot {
        minisign: PublicKey::from_base64(PUBLIC_KEY_B64).map_err(|e| bad(e.to_string()))?,
        slh_dsa: vec![
            SlhDsaPublicKey::from_base64(SLH_DSA_PUBLIC_KEY_B64).map_err(|e| bad(e.to_string()))?
        ],
    }))
}

/// Fetch, verify and keep the signed manifest. Nothing to do without keys.
async fn fetch_manifest(app: &AppHandle) -> Result<(), String> {
    let Some(keys) = trust_root()? else {
        return Ok(());
    };
    let client = metadata_client(METADATA_TIMEOUT).map_err(|e| e.to_string())?;
    let get = |url: String| {
        let client = &client;
        async move {
            ncp_net::fetch_text(client, &url, ncp_net::DEFAULT_MAX_MANIFEST_BYTES)
                .await
                .map_err(metadata_error)
        }
    };
    let json = get(MANIFEST_URL.into()).await?;
    let signatures = ManifestSignatures {
        minisig: get(format!("{MANIFEST_URL}.minisig")).await?,
        slh_dsa: get(format!("{MANIFEST_URL}.slhdsa")).await?,
    };
    let version = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    let floor = read_state(app)?.highest_manifest_sequence;
    let verified = Ut2004Manifest::load_and_verify(
        json.as_bytes(),
        &signatures,
        &keys,
        chrono::Utc::now(),
        &version,
        floor,
    )
    .map_err(|e| e.to_string())?;
    update_state(app, |s| {
        s.highest_manifest_sequence = s.highest_manifest_sequence.max(verified.sequence);
    })?;
    *lock(&VERIFIED) = Some(verified);
    Ok(())
}

// ---- one change at a time -------------------------------------------------

/// Held while a change to the install runs.
struct Claim;

impl Drop for Claim {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

fn claim() -> Result<Claim, String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("Another UT2004 step is still running.".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    Ok(Claim)
}

/// Whether any UT2004 runs. Any copy counts: the safe side for a player's
/// files, and a program's folder can't always be read.
fn game_running() -> bool {
    crate::ut99::process::processes().iter().any(|p| {
        p.name
            .to_ascii_lowercase()
            .trim_end_matches(".exe")
            .eq("ut2004")
    })
}

fn require_closed() -> Result<(), String> {
    if game_running() {
        return Err("Close UT2004 first: it writes its settings when it exits.".into());
    }
    Ok(())
}

/// Run `work` on a blocking thread with the install claimed, the game closed
/// and any interrupted patch put back.
async fn change<T: Send + 'static>(
    app: &AppHandle,
    work: impl FnOnce(&Path, &Path) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let claim = claim()?;
    let root = install_or_err(app)?;
    let backups = backups_dir(app)?;
    blocking(move || {
        let _claim = claim;
        require_closed()?;
        patch::recover(&root).map_err(|e| e.to_string())?;
        work(&root, &backups)
    })
    .await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

/// What to say when a file in the install can't be written.
fn require_writable(root: &Path) -> Result<(), String> {
    if ncp_host::dir_writable(&root.join("System")) {
        return Ok(());
    }
    Err(format!(
        "Windows doesn't let the launcher write in {}. Give your account Modify rights on that folder (Properties, Security), or move the game out of Program Files.",
        root.display()
    ))
}

// ---- status ---------------------------------------------------------------

/// The patch the manifest offers this player.
#[derive(Debug, Serialize)]
pub struct PatchOffer {
    tag: String,
    size_bytes: u64,
    note: Option<String>,
    testing: bool,
    installed: bool,
}

/// One preset, against the player's own files.
#[derive(Debug, Serialize)]
pub struct PresetStatus {
    id: String,
    name: String,
    description: String,
    /// The values that differ; `None` when the files could not be read.
    changes: Option<Vec<Change>>,
}

/// Everything the tab shows. Local only: it never contacts anyone.
#[derive(Debug, Serialize)]
pub struct Ut2004Status {
    root: Option<PathBuf>,
    found: Vec<detect::Found>,
    running: bool,
    busy: bool,
    testing_channel: bool,
    high_priority: bool,
    /// Whether the game starts in full screen; `None` when its settings can't
    /// be read.
    full_screen: Option<bool>,
    /// Whether what is offered comes from the publisher's signed manifest.
    signed: bool,
    /// Why the signed manifest could not be used.
    manifest_error: Option<String>,
    offer: Option<PatchOffer>,
    /// A stable patch is out, or only a testing one.
    has_testing: bool,
    /// The patch the launcher applied that can be undone.
    applied: Option<patch::Applied>,
    /// A patch was interrupted and will be put back on the next step.
    interrupted: bool,
    /// The game is set to "Run as administrator" for this Windows user, so
    /// Windows asks before each start.
    requires_admin: bool,
    presets: Vec<PresetStatus>,
    /// Why the settings files could not be read.
    settings_error: Option<String>,
    mouse: Option<Mouse>,
    /// Why the real turn may differ from the one worked out.
    mouse_notes: Vec<String>,
    /// Why the mouse values could not be read.
    mouse_error: Option<String>,
    content_total: usize,
    content_missing: usize,
    content_missing_bytes: u64,
    backups: Vec<Backup>,
    pug_configured: bool,
    pug_linked: bool,
    pug_modes: Vec<(&'static str, &'static str)>,
}

fn status(app: &AppHandle) -> Result<Ut2004Status, String> {
    let state = read_state(app)?;
    let manifest = manifest()?;
    let root = install(&state);
    let backups_dir = backups_dir(app)?;
    let mut settings_error = None;
    let presets = manifest
        .presets
        .iter()
        .map(|p| PresetStatus {
            id: p.id.clone(),
            name: p.name.clone(),
            description: p.description.clone(),
            changes: root.as_ref().and_then(|root| {
                settings::diff(&root.join("System"), &p.settings)
                    .map_err(|e| settings_error = Some(e.to_string()))
                    .ok()
            }),
        })
        .collect();
    let missing = root
        .as_ref()
        .map(|root| content::missing(root, &manifest.content))
        .unwrap_or_default();
    let offer = manifest
        .select_patch(state.testing_channel)
        .map(|p| PatchOffer {
            tag: p.tag.clone(),
            size_bytes: p.windows.size_bytes,
            note: p.note.clone(),
            testing: manifest.stable_patch.as_ref() != Some(p),
            installed: root.as_ref().is_some_and(|root| patch::is_at(root, p)),
        });
    let (mouse, mouse_notes, mouse_error) =
        match root.as_ref().map(|r| mouse::read(&r.join("System"))) {
            None => (None, Vec::new(), None),
            Some(Ok((mouse, notes))) => (Some(mouse), notes, None),
            Some(Err(e)) => (None, Vec::new(), Some(e.to_string())),
        };
    Ok(Ut2004Status {
        found: detect::installs(),
        running: game_running(),
        busy: BUSY.load(Ordering::SeqCst),
        testing_channel: state.testing_channel,
        high_priority: state.high_priority,
        full_screen: root.as_ref().and_then(|root| {
            let changes = settings::diff(&root.join("System"), &[settings::full_screen(true)]);
            changes.ok().map(|c| c.is_empty())
        }),
        signed: lock(&VERIFIED).is_some(),
        manifest_error: lock(&FETCH_ERROR).clone(),
        offer,
        has_testing: manifest.testing_patch.is_some(),
        applied: root.as_ref().and_then(|r| patch::in_place(r)),
        interrupted: root.as_ref().is_some_and(|r| patch::interrupted(r)),
        requires_admin: root
            .as_ref()
            .is_some_and(|r| compat::requires_admin(&game_exe(r)))
            && !BUSY.load(Ordering::SeqCst),
        presets,
        settings_error,
        mouse,
        mouse_notes,
        mouse_error,
        content_total: manifest.content.len(),
        content_missing: missing.len(),
        content_missing_bytes: missing.iter().map(|f| f.artifact.size_bytes).sum(),
        backups: backup::list(&backups_dir)
            .into_iter()
            .filter(|b| Some(&b.root) == root.as_ref())
            .collect(),
        pug_configured: pug::configured(),
        pug_linked: state.tampro_token.is_some(),
        pug_modes: pug::MODES.to_vec(),
        root,
    })
}

/// The tab's status, from this PC alone.
#[tauri::command]
pub async fn ut2004_status(app: AppHandle) -> Result<Ut2004Status, String> {
    blocking(move || status(&app)).await
}

/// Fetch the signed manifest, when this build can verify one, then answer
/// the status. A failed fetch is told in it, not returned as an error: what
/// was known before still works.
#[tauri::command]
pub async fn ut2004_refresh(app: AppHandle) -> Result<Ut2004Status, String> {
    *lock(&FETCH_ERROR) = fetch_manifest(&app).await.err();
    ut2004_status(app).await
}

/// Use the install in the folder the player picked.
#[tauri::command]
pub fn ut2004_choose(app: AppHandle, path: PathBuf) -> Result<(), String> {
    let root = detect::from_picked(&path)
        .ok_or("That isn't a UT2004 folder: it has no System\\UT2004.exe.")?;
    let _claim = claim()?;
    update_state(&app, |s| s.install_path = Some(root.display().to_string())).map(drop)
}

/// The tab's two tick boxes.
#[tauri::command]
pub fn ut2004_set_options(
    app: AppHandle,
    testing_channel: bool,
    high_priority: bool,
) -> Result<(), String> {
    update_state(&app, |s| {
        s.testing_channel = testing_channel;
        s.high_priority = high_priority;
    })
    .map(drop)
}

// ---- settings -------------------------------------------------------------

fn preset(id: &str) -> Result<Preset, String> {
    manifest()?
        .presets
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| "Those settings are no longer offered.".into())
}

/// Write a preset's values. Returns how many changed.
#[tauri::command]
pub async fn ut2004_apply_preset(app: AppHandle, id: String) -> Result<usize, String> {
    let preset = preset(&id)?;
    change(&app, move |root, backups| {
        let reason = format!("Before {}", preset.name);
        settings::apply(root, &preset.settings, backups, &reason).map_err(|e| e.to_string())
    })
    .await
}

/// Make the game start in full screen, or in a window.
#[tauri::command]
pub async fn ut2004_set_full_screen(app: AppHandle, on: bool) -> Result<usize, String> {
    change(&app, move |root, backups| {
        let reason = "Before changing full screen";
        settings::apply(root, &[settings::full_screen(on)], backups, reason)
            .map_err(|e| e.to_string())
    })
    .await
}

/// Write the mouse sensitivity, field of view and speeds. `seen` is what the
/// tab showed. Returns how many values changed.
#[tauri::command]
pub async fn ut2004_set_mouse(app: AppHandle, seen: Mouse, wanted: Mouse) -> Result<usize, String> {
    change(&app, move |root, backups| {
        mouse::set(root, &seen, &wanted, backups)
    })
    .await
}

/// What importing the settings files in `folder` would change.
#[tauri::command]
pub async fn ut2004_import_preview(
    app: AppHandle,
    folder: PathBuf,
    personal: bool,
) -> Result<Vec<Change>, String> {
    let root = install_or_err(&app)?;
    blocking(move || {
        let wanted = settings::read_import(&folder, personal).map_err(|e| e.to_string())?;
        settings::diff(&root.join("System"), &wanted).map_err(|e| e.to_string())
    })
    .await
}

/// Import them.
#[tauri::command]
pub async fn ut2004_import_apply(
    app: AppHandle,
    folder: PathBuf,
    personal: bool,
) -> Result<usize, String> {
    change(&app, move |root, backups| {
        let wanted = settings::read_import(&folder, personal).map_err(|e| e.to_string())?;
        settings::apply(root, &wanted, backups, "Before an ini import").map_err(|e| e.to_string())
    })
    .await
}

/// Put a settings backup back.
#[tauri::command]
pub async fn ut2004_restore(app: AppHandle, id: String) -> Result<(), String> {
    change(&app, move |root, backups| {
        backup::restore(backups, root, &id).map_err(|e| e.to_string())
    })
    .await
}

// ---- patch and content ----------------------------------------------------

/// Download progress, sent as `ut2004-progress`.
#[derive(Debug, Clone, Serialize)]
struct Progress {
    step: String,
    done: u64,
    total: u64,
}

fn progress(app: &AppHandle, step: &str, done: u64, total: u64) {
    let step = step.to_string();
    let _ = app.emit("ut2004-progress", Progress { step, done, total });
}

/// Download `artifact` into a new temporary folder and check its digest.
async fn fetch(
    app: &AppHandle,
    client: &ncp_net::Client,
    folder: &Path,
    step: &str,
    artifact: &ncp_manifest::ut99::Artifact,
) -> Result<PathBuf, String> {
    let file = folder.join(artifact.sha256.to_string());
    ncp_net::download_resumable(
        client,
        &artifact.url,
        artifact.size_bytes,
        &file,
        &CANCEL,
        |done, total| progress(app, step, done, total),
    )
    .await
    .map_err(|e| match e {
        ncp_net::NetError::Cancelled => "Cancelled.".to_string(),
        other => other.to_string(),
    })?;
    let got = ncp_net::hash_file(&file, |_, _| {})
        .await
        .map_err(|e| e.to_string())?;
    if got != artifact.sha256 {
        return Err("The download isn't the file it should be, so nothing was changed.".into());
    }
    Ok(file)
}

/// A folder for downloads in the install, on the same drive, gone when the
/// step ends.
struct Downloads(PathBuf);

impl Downloads {
    fn new(root: &Path) -> Result<Self, String> {
        require_writable(root)?;
        let dir = root.join(KEPT_FOLDER).join("downloads");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(Self(dir))
    }
}

impl Drop for Downloads {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Download the offered patch and lay it over the install.
#[tauri::command]
pub async fn ut2004_install_patch(app: AppHandle, tag: String) -> Result<(), String> {
    let claim = claim()?;
    let state = read_state(&app)?;
    let root = install_or_err(&app)?;
    let offered = manifest()?
        .select_patch(state.testing_channel)
        .filter(|p| p.tag == tag)
        .cloned()
        .ok_or("That patch is no longer the one offered. Check again.")?;
    require_closed()?;
    let downloads = Downloads::new(&root)?;
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let step = format!("Downloading patch {tag}");
    let zip = fetch(&app, &client, &downloads.0, &step, &offered.windows).await?;
    progress(&app, "Installing the patch", 0, 0);
    blocking(move || {
        let _held = (claim, downloads);
        require_closed()?;
        patch::recover(&root).map_err(|e| e.to_string())?;
        // Checked again through the handle it is unpacked from.
        let zip = ncp_host::ut99::verified::open(&zip, &offered.windows.sha256)
            .map_err(|e| e.to_string())?
            .map_err(|_| "The download changed before it could be used.")?;
        patch::apply(&root, zip, &offered)
            .map(drop)
            .map_err(|e| e.to_string())
    })
    .await
}

/// Put back the files the newest patch replaced.
#[tauri::command]
pub async fn ut2004_undo_patch(app: AppHandle, id: String) -> Result<(), String> {
    change(&app, move |root, _| {
        require_writable(root)?;
        patch::undo(root, &id).map_err(|e| e.to_string())
    })
    .await
}

/// Download the maps and packages the install lacks. Returns how many.
#[tauri::command]
pub async fn ut2004_install_content(app: AppHandle) -> Result<usize, String> {
    let claim = claim()?;
    let root = install_or_err(&app)?;
    require_closed()?;
    let wanted = manifest()?.content;
    let missing = {
        let root = root.clone();
        blocking(move || {
            Ok(content::missing(&root, &wanted)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>())
        })
        .await?
    };
    let downloads = Downloads::new(&root)?;
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let count = missing.len();
    for (i, file) in missing.into_iter().enumerate() {
        let step = format!("{} ({} of {count})", file.path, i + 1);
        let from = fetch(&app, &client, &downloads.0, &step, &file.artifact).await?;
        let root = root.clone();
        blocking(move || {
            require_closed()?;
            content::place(&root, &file, &from).map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&from);
            Ok(())
        })
        .await?;
    }
    drop((downloads, claim));
    Ok(count)
}

/// Stop the running download.
#[tauri::command]
pub fn ut2004_cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

// ---- playing --------------------------------------------------------------

/// Start the game, on a server when `address` names one.
#[tauri::command]
pub async fn ut2004_launch(
    app: AppHandle,
    address: Option<String>,
    spectate: bool,
) -> Result<(), String> {
    let args = match address {
        Some(address) => vec![connect::argument(&address, spectate)
            .ok_or("That server address isn't one the launcher can use.")?],
        None => Vec::new(),
    };
    let state = read_state(&app)?;
    let root = install_or_err(&app)?;
    let claim = claim()?;
    blocking(move || {
        let _claim = claim;
        if game_running() {
            return Err(match args.first() {
                Some(url) => format!(
                    "UT2004 is already running. Open its console (the key above Tab) and type: open {url}"
                ),
                None => "UT2004 is already running.".into(),
            });
        }
        // Never start a half-patched game.
        patch::recover(&root).map_err(|e| e.to_string())?;
        let options = LaunchOptions {
            priority: if state.high_priority {
                Priority::High
            } else {
                Priority::Normal
            },
            ..LaunchOptions::default()
        };
        let exe = game_exe(&root);
        match ncp_host::launch(&exe, &args, &options, None, &[]) {
            // The player set the game to "Run as administrator", or it asks
            // for that itself. Only the shell may start it then, with Windows'
            // own prompt; the priority above does not reach it.
            Err(e) if needs_the_shell(&e) => {
                let folder = exe.parent().unwrap_or(&root);
                ncp_host::shell_launch_args(&exe, &args, folder).map_err(|e| match e {
                    ElevateError::Cancelled => {
                        "UT2004 wasn't started: the Windows permission prompt was declined."
                            .to_string()
                    }
                    e => format!("UT2004 didn't start: {e}"),
                })
            }
            other => other.map_err(|e| format!("UT2004 didn't start: {e}")),
        }
    })
    .await
}

/// Take the "Run as administrator" setting off the game, so it starts without
/// Windows' prompt. The program is the chosen install's own, never a path from
/// the page. The player's own registry only, so it needs no elevation.
#[tauri::command]
pub fn ut2004_clear_requires_admin(app: AppHandle) -> Result<(), String> {
    let exe = game_exe(&install_or_err(&app)?);
    compat::clear_requires_admin(&exe).map_err(|e| format!("Couldn't change that setting: {e}"))
}

/// One server and what it answered.
#[derive(Debug, Serialize)]
pub struct ServerStatus {
    #[serde(flatten)]
    server: Server,
    /// `None` when it did not answer.
    info: Option<query::Info>,
}

/// Ask every server of the manifest who is on it, all at once.
#[tauri::command]
pub async fn ut2004_servers() -> Result<Vec<ServerStatus>, String> {
    let asked: Vec<_> = manifest()?
        .servers
        .into_iter()
        .map(|server| {
            tauri::async_runtime::spawn_blocking(move || ServerStatus {
                info: query::info(&server.address).ok(),
                server,
            })
        })
        .collect();
    let mut all = Vec::new();
    for answer in asked {
        all.push(answer.await.map_err(|e| e.to_string())?);
    }
    Ok(all)
}

/// Someone else's server with people on it.
#[derive(Debug, Serialize)]
pub struct CommunityServer {
    name: String,
    address: String,
    info: query::Info,
}

async fn busy_servers() -> Result<Vec<String>, String> {
    if let Some((at, list)) = &*lock(&LIST) {
        if at.elapsed() < LIST_FOR {
            return Ok(list.clone());
        }
    }
    let client = metadata_client(METADATA_TIMEOUT).map_err(|e| e.to_string())?;
    let json = ncp_net::fetch_text(&client, LIST_URL, MAX_LIST_BYTES)
        .await
        .map_err(metadata_error)?;
    let list =
        browser::busy(&json, MAX_ASKED).map_err(|_| "The list couldn't be read.".to_string())?;
    *lock(&LIST) = Some((Instant::now(), list.clone()));
    Ok(list)
}

/// The public servers, besides the manifest's, that answer that people are
/// on them. The public list only says whom to ask.
#[tauri::command]
pub async fn ut2004_community() -> Result<Vec<CommunityServer>, String> {
    let ours = manifest()?.servers;
    let asked: Vec<_> = busy_servers()
        .await?
        .into_iter()
        .filter(|address| ours.iter().all(|s| s.address != *address))
        .map(|address| {
            tauri::async_runtime::spawn_blocking(move || {
                let info = query::info(&address).ok().filter(|i| i.players > 0)?;
                Some(CommunityServer {
                    name: info.name.clone(),
                    address,
                    info,
                })
            })
        })
        .collect();
    let mut all = Vec::new();
    for answer in asked {
        all.extend(answer.await.map_err(|e| e.to_string())?);
    }
    Ok(all)
}

/// Open the install folder in Explorer.
#[tauri::command]
pub fn ut2004_open_folder(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let root = install_or_err(&app)?;
    app.opener()
        .open_path(root.display().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_game_program_is_spelt_as_windows_spells_it() {
        let exe = game_exe(Path::new(r"C:\Games\UT2004"));
        // The "Run as administrator" setting is looked up by this exact text.
        #[cfg(windows)]
        assert_eq!(exe.to_str(), Some(r"C:\Games\UT2004\System\UT2004.exe"));
        assert!(exe.ends_with(detect::GAME_EXE));
    }

    #[test]
    fn only_the_elevation_error_goes_through_the_shell() {
        assert!(needs_the_shell(&std::io::Error::from_raw_os_error(740)));
        // Not found, access denied: those are reported, not retried.
        assert!(!needs_the_shell(&std::io::Error::from_raw_os_error(2)));
        assert!(!needs_the_shell(&std::io::Error::from_raw_os_error(5)));
        assert!(!needs_the_shell(&std::io::Error::other("no code")));
    }

    #[test]
    fn the_built_in_manifest_is_valid() {
        let manifest = built_in().unwrap();
        // The release candidate is only for players who ask for it.
        assert!(manifest.select_patch(false).is_none());
        assert!(manifest.select_patch(true).is_some());
        assert!(!manifest.presets.is_empty());
        for server in &manifest.servers {
            assert!(connect::argument(&server.address, false).is_some());
        }
    }

    /// A preset is for everyone, so it leaves alone what suits one player or
    /// monitor: the refresh rate, the adapter, the resolution. Full screen is
    /// the one such value it sets, on purpose.
    #[test]
    fn the_built_in_presets_leave_personal_values_alone() {
        for preset in built_in().unwrap().presets {
            for s in &preset.settings {
                assert!(
                    s.key == "StartupFullscreen" || !settings::is_personal(&s.key),
                    "{}: [{}] {}",
                    preset.id,
                    s.section,
                    s.key
                );
            }
        }
    }

    /// Both keys or neither, and valid ones: a build with one key would
    /// silently never check for updates.
    #[test]
    fn the_keys_are_both_set_or_both_empty() {
        assert_eq!(PUBLIC_KEY_B64.is_empty(), SLH_DSA_PUBLIC_KEY_B64.is_empty());
        trust_root().unwrap();
    }

    #[test]
    fn one_step_at_a_time() {
        let first = claim().unwrap();
        assert!(claim().is_err());
        drop(first);
        drop(claim().unwrap());
    }
}
