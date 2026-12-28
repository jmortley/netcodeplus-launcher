//! UT99 tab: install, update, revert and launch of the game.
//!
//! The launcher owns one install root, laid out by
//! [`ncp_host::ut99::switch`] (`game`, `game.new`, `game.old`, `kept`), plus a
//! `downloads` folder of its own:
//!
//! - The CD image is downloaded once and kept there, because every build is
//!   made from it again; before each reuse it is checked against the signed
//!   size and SHA-256 again, so a file damaged on disk is never staged. Only
//!   the one image whose digest is compiled into the launcher
//!   ([`ncp_host::ut99::stage::APPROVED_IMAGE`]) is ever downloaded.
//! - Patch archives are kept only for the build in use and the one kept to go
//!   back to; any other is deleted after a successful install. Only files
//!   named as the launcher names its downloads are ever deleted there.
//! - A marker file ([`MARKER`]) says the launcher made the root. A fresh
//!   install treats a `downloads` or `game.new` folder in the root as an
//!   earlier attempt's only in a root it made, so a folder it never used
//!   loses nothing.
//!
//! The launcher only works in a root it made ([`ncp_host::ut99::owner`]).
//! Every command proves that first, before it recovers, reads the installed
//! game for use, or writes anything: a valid build record in `game`, the
//! launcher's own journal during a switch, or the marker for a root with no
//! game yet. A root it can't prove is refused with one message and left as
//! it is; the tab then offers another folder or a fresh install. A folder an
//! earlier install of the launcher made can be picked and is taken over.
//!
//! An install or update downloads (resumable, cancellable, verified against
//! the signed manifest like [`crate::installer`]'s downloads), builds the new
//! tree in `game.new` and only then switches it in. Until that switch the game
//! in use is not touched, so a cancel or a failure at any earlier point leaves
//! the player on the build they had. The previous tree is kept until the next
//! switch replaces it or the player deletes it ([`ut99_discard_previous`]), so
//! [`ut99_revert`] can go back to it.
//!
//! Every tree built (install, update, switch, Reinstall, and a Repair of the
//! game's files, [`repair_game`]) is compared file by file with PG's
//! published file list of its build and architecture before it is switched
//! in ([`check_against_list`]); one that differs is not used. A build for
//! which the signed manifest names no list (or one made from another patch
//! archive) is refused before anything is downloaded ([`tree_list_for`]).
//! The one exception is an operator's reference build, with
//! [`REFERENCE_BUILD_VAR`] set for the launcher process: it is built
//! without a list, logged, and the tab says so.
//!
//! A first install also writes PG's settings preset (named by the build in
//! the signed manifest, see [`ncp_host::ut99::preset`]) into `game.new` after
//! it is built and before it is switched in, and then this PC's values
//! ([`ncp_host::ut99::tune::pc_edits`]: the desktop resolution and the
//! refresh rate; read on Windows only, a value that can't be
//! read keeps the preset's). When the preset can't be downloaded or written,
//! the install fails and nothing is switched in; the player tries again.
//! Updates, switches and going back never write it: they carry the player's
//! settings over.
//!
//! The renderer, the Borderless fullscreen box, the 3D headphone audio box and
//! the frame rate limit are read from the installed `UnrealTournament.ini`
//! for every status, never remembered, and written into it on request
//! ([`ut99_set_renderer`], [`ut99_set_borderless`], [`ut99_set_hrtf`],
//! [`ut99_set_frame_rate_limit`]), through the same writer.
//!
//! Two actions put PG's settings back on request. [`ut99_reset_settings`]
//! replaces one settings file in the installed game with the preset's, after
//! a settings backup when the tab asks for one. [`ut99_reinstall`] builds a new tree with the
//! preset as a first install does and switches it in clean: of the player's
//! files only the demos and screenshots are carried in, the tree in use is
//! kept with everything else as the previous build, and going back to it
//! carries only the demos and screenshots out of the clean tree.
//!
//! After every install, update or switch, and before every start, the 64-bit
//! build's Visual C++ runtime is checked by reading the files
//! ([`ncp_host::ut99::vcruntime`]). On Windows a missing or old runtime is
//! installed system-wide with Microsoft's installer; where the system folder
//! holds Wine's stand-ins, Microsoft's three files are put next to the game
//! instead. Both come from downloads the launcher was built to trust. A
//! Windows without the runtime gets the installer before a 64-bit tree is
//! even built, because building it runs the patch's `UCC.exe`, which needs
//! the runtime too.

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ncp_host::ut99::boundary::{self, Closed, GameProbe, Ownership, Refused, SlotHeld};
use ncp_host::ut99::owner::{self, NotOurs, Owned, DOWNLOADS, MARKER};
use ncp_host::ut99::pc::{self, Display};
use ncp_host::ut99::preset::{apply_to_staged, commit_reset, prepare_reset, Reset, SettingsFile};
use ncp_host::ut99::record::{BuildRecord, SettingsFrom, RECORD_FILE};
use ncp_host::ut99::stage::{
    image_approved, stage, PatchArchive, ProcessRunner, StagePhase, UccRunner, GAME_EXE,
};
use ncp_host::ut99::state::FillStep;
use ncp_host::ut99::switch::{
    begin_staging, check_previous_build, discard_old, discard_staged, game_dir, journal_path,
    kept_dir, old_dir, previous_build_now, recover, retired_dir, retiring_mark, revert,
    staging_dir, staging_mark, switch_listed, MayReplace, Operation, PreviousBuild, Recovered,
    Recovery, SwitchError,
};
use ncp_host::ut99::tree::{self, ListedBuild, TreeList, TreeListError};
use ncp_host::ut99::tune::{self, Edit, GameSettings, PcSettings, Renderer, ScreenMode};
use ncp_host::ut99::vcruntime::{self, Remedy, RuntimeState};
use ncp_host::ut99::verified;
use ncp_host::{BuildOptions, InstalledBuild, Ut99State};
use ncp_manifest::ut99::{Arch, Artifact, Ut99Manifest};
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use super::process::game_running_in;
use super::verify::PG_CHANGED_SINCE_VERIFY;
use super::{fetch_verify, machine_64bit, state};

/// Set by [`ut99_cancel`], polled by the downloads and between the steps of a
/// build. One install runs at a time, so a single flag suffices.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Single-flight latch for everything that changes the install root
/// ([`ut99_install`], [`ut99_reinstall`], [`ut99_install_vc_runtime`],
/// [`ut99_revert`], [`ut99_discard_previous`], [`ut99_reset_settings`], and
/// [`ut99_launch`] while it puts the runtime files in place). Claimed by
/// compare-exchange; released when the last [`InstallSlot`] of the claim is
/// dropped, on every exit path.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// A held claim of [`ACTIVE`]: the install slot. [`InstallSlot::share`]
/// gives a blocking thread its own handle of the same claim, so the slot
/// stays held until that thread is done with the game folder, even when the
/// command that claimed it is gone.
pub(super) struct InstallSlot {
    claim: std::sync::Arc<Claim>,
}

/// Releases [`ACTIVE`] when the last handle of a claim goes.
struct Claim;

impl Drop for Claim {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}

impl InstallSlot {
    pub(super) fn claim() -> Result<Self, String> {
        if ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(SLOT_TAKEN.into());
        }
        Ok(Self {
            claim: std::sync::Arc::new(Claim),
        })
    }

    /// Another handle of this claim, for a blocking thread.
    pub(super) fn share(&self) -> Self {
        Self {
            claim: std::sync::Arc::clone(&self.claim),
        }
    }
}

impl SlotHeld for InstallSlot {}

/// A turn at the process-wide install slot for one test: the tests that
/// claim it, here and in the other files of the tab, take turns through
/// this, so each finds the slot free and any contention is the scenario's
/// own.
/// Tests: whether the install slot is claimed now.
#[cfg(test)]
pub(super) fn slot_held() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

#[cfg(test)]
pub(super) fn slot_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        !ACTIVE.load(Ordering::Acquire),
        "the install slot is claimed outside a turn"
    );
    turn
}

/// The install slot as the functions that document "the caller holds the
/// install slot" see it: held by their caller, which does not pass it down.
///
/// It is not checked: every function that passes it is private to the tab
/// (`pub(super)` at most), documents the rule, and each of its callers
/// outside tests claims [`InstallSlot`] first and keeps it until it
/// returns:
///
/// - [`recover_owned`], under [`installed_root`] (commands that claim the
///   slot: Verify & Repair, Update's content step, Restore PG settings,
///   import and Undo, Use PG's value, the mouse row, the settings check),
///   [`adopt`] and [`settle_root`] (Install and Update, slot claimed at
///   their start), [`status_recovery`] (the status claims it with
///   `InstallSlot::claim` and skips the recovery when it can't),
///   [`recover_before_play`] (Play, slot claimed at the start of
///   [`start_from`]), `ut99_revert` and [`discard_previous`] (their
///   commands claim it);
/// - [`write_installed`] (its commands claim the slot in
///   [`edit_installed`] and `ut99_settings_use_pg*`), `enforce_held`
///   (`enforce_now` claims it) and the mouse row's `set_mouse`
///   (`ut99_set_mouse` claims it).
///
/// Play passes the slot it holds itself, and the build and switch of an
/// install, update or repair runs on a thread with its own handle of the
/// claim ([`on_worker`]).
pub(super) struct CallerHolds;

impl SlotHeld for CallerHolds {}

/// What a command says while another one holds the install slot. The slot
/// is held by installs and updates, and briefly by placing maps, Play and
/// every settings change.
const SLOT_TAKEN: &str =
    "The launcher is busy with UT99 right now (an update, placing maps, or a setting). Try again in a moment.";

/// An install, update or Reinstall is running: what the tab's status calls
/// `busy`. The install slot alone says less: placing maps, Play and the
/// settings changes hold it too, and none of them is an install.
static INSTALLING: AtomicBool = AtomicBool::new(false);

/// The running install is past its point of no return: the switch has
/// started, and [`ut99_cancel`] no longer stops anything.
static COMMITTED: AtomicBool = AtomicBool::new(false);

/// Orders a cancel against the commit, so one of them wins cleanly.
static CANCEL_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// RAII mark of a running install ([`INSTALLING`]); a new one can be
/// cancelled until it commits.
pub(super) struct Installing;

impl Installing {
    pub(super) fn start() -> Self {
        let _gate = CANCEL_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        CANCEL.store(false, Ordering::Relaxed);
        COMMITTED.store(false, Ordering::Release);
        INSTALLING.store(true, Ordering::Release);
        Self
    }
}

impl Drop for Installing {
    fn drop(&mut self) {
        INSTALLING.store(false, Ordering::Release);
    }
}

/// Pass the install's point of no return, right before the switch: refused
/// with "cancelled" when a cancel came first, after which [`ut99_cancel`]
/// is refused.
fn commit() -> Result<(), String> {
    let _gate = CANCEL_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if CANCEL.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    COMMITTED.store(true, Ordering::Release);
    Ok(())
}

/// Run `step` unless a cancel was taken first; no cancel is taken while it
/// runs. For the steps of an install that change the install folder or the
/// state before the downloads, after which the install stays cancellable.
fn unless_cancelled<T>(step: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _gate = CANCEL_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if CANCEL.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    step()
}

/// Whether a cancel can still stop the running install.
fn cancellable() -> bool {
    INSTALLING.load(Ordering::Acquire) && !COMMITTED.load(Ordering::Acquire)
}

/// Whether [`ut99_cancel`] stopped the running install, update or repair.
pub(super) fn cancel_requested() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

/// Folder name a fresh install goes into by default, in the player's own
/// folder ([`default_base`]).
const ROOT_NAME: &str = "UnrealTournament99";

/// What [`MARKER`] says to a player who opens it.
const MARKER_TEXT: &str =
    "The launcher made this folder for its UT99 install and keeps its downloads here.\r\n";

/// Free space kept on top of every estimate.
const HEADROOM: u64 = 512 * 1024 * 1024;

/// The installed build, as the tab shows it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99Installed {
    /// OldUnreal's release tag.
    pub tag: String,
    /// Which architecture's archive it was built from.
    pub arch: Arch,
    /// The build's own frame rate limiter is the weak one of releases
    /// before 469f RC8 ([`super::weak_frame_limiter`]).
    pub weak_frame_limiter: bool,
}

/// What the UT99 tab shows about the install. Built without any network.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99Status {
    /// Root of the install the launcher created, if any. `None` when the
    /// recorded folder is not one the launcher made ([`Self::refused`]).
    pub install_path: Option<String>,
    /// Where a fresh install goes unless the player picks another folder.
    pub default_install_path: String,
    /// The build in use, if any. `None` when the recorded folder is not used
    /// ([`Self::refused`]).
    pub installed: Option<Ut99Installed>,
    /// The testing box.
    pub testing_channel: bool,
    /// The 32-bit box.
    pub prefer_32bit: bool,
    /// The high priority box: Play asks Windows for high priority.
    pub high_priority: bool,
    /// An install, update or Reinstall is running. Not set by the shorter
    /// work that also holds the install slot (placing maps, Play, a settings
    /// change).
    pub busy: bool,
    /// The previous build is still kept, so [`ut99_revert`] can go back to it.
    pub can_revert: bool,
    /// How many of the player's files the call that answers moved into
    /// `<root>/kept` (only ever set by Install, Update, Clean reinstall,
    /// Repair, going back and Delete previous build; [`KeptBefore`]). A plain
    /// status never counts the folder: the tab says it once, as the result
    /// of that click, not for as long as the files sit there.
    pub kept_moved: u64,
    /// Set only by going back from a clean reinstall that had files of the
    /// player's other than demos and screenshots: the folder they were moved
    /// to, relative to the install folder (`kept/<tag>-clean-reinstall-<n>`).
    pub set_aside: Option<String>,
    /// The installed build is the 64-bit one and this PC lacks the Visual C++
    /// runtime it needs (or has an old one), so it cannot start until
    /// [`ut99_install_vc_runtime`] has run. Always `false` off Windows, and
    /// under Wine, where the runtime's files go next to the game instead.
    pub vc_runtime_missing: bool,
    /// The installed build is the 64-bit one, its Visual C++ runtime files
    /// belong next to the game (Wine) and are not all there: Play refuses
    /// until Update puts them there. Read from disk for every status.
    pub runtime_files_missing: bool,
    /// One sentence when the install or Update just done could not put the
    /// Visual C++ runtime's files next to the game (only ever set by the
    /// call that tried).
    pub runtime_note: Option<String>,
    /// One sentence when the install or Update just done could not bring
    /// all of PG's maps and files (only ever set by the call that tried).
    pub files_note: Option<String>,
    /// One sentence when the install or repair just done built a tree
    /// without PG's file list to check it against (only with
    /// [`REFERENCE_BUILD_VAR`] set; only ever set by the call that built it).
    pub build_note: Option<String>,
    /// One sentence when this call finished or undid a switch that was
    /// interrupted.
    pub recovered: Option<String>,
    /// The renderer and 3D headphone audio state of the installed game, read
    /// from its `UnrealTournament.ini`; `None` with no build installed or no
    /// such file to read.
    pub settings: Option<Ut99Settings>,
    /// The note about the frame rate cap the tab shows at its top, for the
    /// installed game ([`frame_cap_note`]); `None` with no build installed
    /// or when no note is due.
    pub frame_cap_note: Option<FrameCapNote>,
    /// The primary display, when a build is installed and it can be read
    /// (Windows only).
    pub display: Option<Display>,
    /// Why the recorded install folder is not used: one the launcher can't
    /// prove it made (left as it is), or one whose game is gone. The tab then
    /// offers another folder or a fresh install.
    pub refused: Option<String>,
    /// This call took over a folder an earlier install of the launcher made,
    /// instead of installing into it.
    pub adopted: bool,
    /// Our copy of the game runs now, from the recorded install root
    /// ([`game_running_in`]), started by the launcher or by hand. Looked for
    /// on every status; no network.
    pub game_running: bool,
    /// The top note's lines the player dismissed for this install
    /// ([`ut99_dismiss`]).
    pub dismissed: Vec<String>,
    /// How many settings backups are kept; 0: none without asking
    /// ([`ut99_set_backups_kept`]).
    pub backups_kept: u32,
    /// Nothing was done: the Repair would replace this previous build, and
    /// the player has not agreed to replace it. The tab asks, naming it,
    /// and sends it back with the next Repair.
    pub confirm_previous: Option<PreviousBuild>,
    /// Nothing was done: what Install, Update or Clean reinstall would do
    /// now differs from what the tab offered. The check's answer for now,
    /// for the tab to show instead before the player clicks again.
    pub offer_changed: Option<super::Ut99ManifestStatus>,
    /// The Update just done only put files back (PG's files, the runtime
    /// files): the game build was already the one on offer.
    pub files_only: bool,
    /// Why [`Self::settings`] is `None` though a build is installed, when
    /// the tab can say: its `UnrealTournament.ini` is a link to somewhere
    /// else, which the launcher does not read through.
    pub settings_note: Option<String>,
}

/// The settings the tab shows outside the advanced options, as the installed
/// `UnrealTournament.ini` has them.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99Settings {
    /// The renderer all three renderer keys of `[Engine.Engine]` name, spelled
    /// as in `renderers` when it is one of them; `None` when a key is missing
    /// or the three disagree (no one key is taken for the renderer).
    pub renderer: Option<String>,
    /// `renderer` is one of `renderers`. When it is not, the tab shows the
    /// state as the player's own and leaves it until they pick one, which
    /// then sets all three keys.
    pub renderer_offered: bool,
    /// The renderers the tab offers, in its order.
    pub renderers: &'static [Renderer],
    /// How the Windows game starts on this PC's desktop
    /// ([`GameSettings::screen_mode`]); `None` when the game uses the SDL
    /// client, and the tab then has no Borderless fullscreen box.
    pub screen_mode: Option<ScreenMode>,
    /// The 3D headphone audio box is ticked: `UseHRTF=Enable`, nothing else.
    pub headphone_audio: bool,
    /// The game's own frame rate cap, from the client section the game
    /// reads ([`GameSettings::frame_rate_limit`]); `None` for no cap.
    pub frame_rate_limit: Option<u32>,
}

impl Ut99Settings {
    pub(super) fn from_game(game: &GameSettings, display: Option<&Display>) -> Self {
        let offered = game.offered_renderer();
        Self {
            renderer: offered
                .map(|r| r.id)
                .or_else(|| game.renderer())
                .map(str::to_string),
            renderer_offered: offered.is_some(),
            renderers: &tune::RENDERERS,
            screen_mode: game.screen_mode(display),
            headphone_audio: game.headphone_audio(),
            frame_rate_limit: game.frame_rate_limit(),
        }
    }
}

/// The note about the frame rate cap at the top of the tab.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FrameCapNote {
    /// The build's own limiter is weak: cap the frame rate in the graphics
    /// driver.
    Driver,
    /// The build's own limiter is good and the game's cap is off: set it in
    /// the tab.
    SetHere,
}

/// The frame rate note for an installed build `tag` whose own cap is
/// `limit` (`None` = off): [`FrameCapNote::Driver`] for a build before
/// 469f RC8 or a tag that can't be read, [`FrameCapNote::SetHere`] for a
/// later one with the cap off, and none for a later one with a cap.
pub(super) fn frame_cap_note(tag: &str, limit: Option<u32>) -> Option<FrameCapNote> {
    if super::weak_frame_limiter(tag) {
        Some(FrameCapNote::Driver)
    } else if limit.is_none() {
        Some(FrameCapNote::SetHere)
    } else {
        None
    }
}

/// `ut99-progress` event payload.
#[derive(Clone, Serialize)]
struct Progress {
    phase: &'static str,
    done: u64,
    total: u64,
    /// A cancel can still stop the running install: it has not reached its
    /// point of no return.
    cancellable: bool,
}

pub(super) fn emit(app: &AppHandle, phase: &'static str, done: u64, total: u64) {
    let cancellable = cancellable();
    let _ = app.emit(
        "ut99-progress",
        Progress {
            phase,
            done,
            total,
            cancellable,
        },
    );
}

fn stage_phase_name(phase: StagePhase) -> &'static str {
    match phase {
        StagePhase::CopyImage => "copy_image",
        StagePhase::UnpackPatch => "unpack_patch",
        StagePhase::DecompressMaps => "decompress_maps",
        StagePhase::HashFiles => "hash_files",
    }
}

// ---- pure helpers -----------------------------------------------------------

/// Where a fresh install goes by default: a `UnrealTournament99` folder in
/// `base`, the player's own folder from [`default_base`].
fn default_root(base: &Path) -> PathBuf {
    base.join(ROOT_NAME)
}

/// The base for [`default_root`]: a folder of this user's that other
/// accounts on the PC can't write, so none of them can change the programs
/// the launcher runs from the install. `%LOCALAPPDATA%` on Windows, the home
/// folder elsewhere.
fn default_base() -> PathBuf {
    #[cfg(windows)]
    {
        per_user_base(
            std::env::var_os("LOCALAPPDATA"),
            std::env::var_os("USERPROFILE"),
        )
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
    }
}

/// `%LOCALAPPDATA%` from its variable, or under the profile folder when that
/// variable is not set. Empty (a relative path, which [`check_fresh_root`]
/// refuses) when neither is.
#[cfg(any(windows, test))]
fn per_user_base(local_app_data: Option<OsString>, profile: Option<OsString>) -> PathBuf {
    local_app_data
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            profile
                .filter(|dir| !dir.is_empty())
                .map(|dir| PathBuf::from(dir).join("AppData").join("Local"))
        })
        .unwrap_or_default()
}

/// The note a switch writes into the install root beside the previous build
/// it sets aside as `game.old`.
const OLD_NOTE: &str = "game.old.set-aside-by-the-launcher";

/// Whether `name` in the install root `root` is something the launcher
/// itself leaves there, which a fresh install goes in beside: what an
/// earlier, unfinished attempt left (a partial download, a partial build, a
/// tree whose deletion stopped part-way: folders, and the files that say
/// the launcher made such a tree, `file`), and what an install leaves when
/// only its `game` folder was deleted: the previous build (when it is one
/// of the launcher's, [`check_previous_build`]) with its note, the kept
/// folder and the settings backups, which the install leaves as they are.
/// It counts as such only in a root the launcher made
/// ([`check_fresh_root`]).
fn is_own_leftover(root: &Path, name: &std::ffi::OsStr, file: bool) -> bool {
    let at = Path::new("");
    if file {
        return Some(name) == staging_mark(at).file_name()
            || Some(name) == retiring_mark(at).file_name()
            || name == OLD_NOTE;
    }
    name == DOWNLOADS
        || Some(name) == staging_dir(at).file_name()
        || Some(name) == retired_dir(at).file_name()
        || Some(name) == kept_dir(at).file_name()
        || name == ncp_host::ut99::backup::BACKUPS
        || (Some(name) == old_dir(at).file_name() && check_previous_build(root).is_ok())
}

/// Whether `path` names a network share (`\\server\share`, `\\?\UNC\...`) or
/// a device (`\\.\...`, `\\?\Volume{...}`) instead of a folder on a drive of
/// this PC. Read from the text, so every system gives the same answer.
fn is_share_or_device(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('/', "\\");
    match text.strip_prefix(r"\\?\") {
        Some(rest) => {
            !matches!(rest.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
        }
        None => text.starts_with(r"\\"),
    }
}

/// The parts of `path` as text, split at either slash, without a `\\?\`
/// prefix, empty parts and `.` steps. Read from the text, so every system
/// gives the same answer.
fn text_parts(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy().replace('/', "\\");
    text.strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .split('\\')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_string)
        .collect()
}

/// Whether `path` names a whole drive (`C:\`, `C:`, `D:\.`, `\\?\C:\`) or
/// the root of the file system, not a folder on it.
fn is_whole_drive(path: &Path) -> bool {
    match text_parts(path).as_slice() {
        [] => true,
        [only] => matches!(only.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic()),
        _ => false,
    }
}

/// Whether `path` steps up to a parent folder (`..`) anywhere: such a path
/// names another folder than it reads.
fn steps_up(path: &Path) -> bool {
    text_parts(path).iter().any(|part| part == "..")
}

/// Refuse a path the launcher never installs into or takes over, whatever
/// is there, judged from the path alone before the disk is looked at: a
/// network share or a device path, a path that steps up to a parent folder
/// (it names another folder than it reads), a whole drive (never the
/// launcher's to manage, empty or not), a relative path.
fn check_path_shape(root: &Path) -> Result<(), String> {
    if is_share_or_device(root) {
        return Err(
            "pick a folder on a drive of this PC for UT99, not a network share or a device path"
                .into(),
        );
    }
    if steps_up(root) {
        return Err("pick a full folder path for UT99 (like C:\\UnrealTournament99)".into());
    }
    if is_whole_drive(root) {
        return Err(
            "pick a folder for UT99, not a whole drive (like C:\\UnrealTournament99)".into(),
        );
    }
    if !root.is_absolute() {
        return Err("pick a full folder path for UT99 (like C:\\UnrealTournament99)".into());
    }
    Ok(())
}

/// Refuse a folder a fresh install must not go into: a path of a shape the
/// launcher never uses ([`check_path_shape`]), a path inside a UT4
/// install, a file, or a folder that already holds anything other than
/// what the launcher itself left there.
///
/// Such leftovers ([`is_own_leftover`]) count only in a root the launcher
/// made, one whose `downloads` holds [`MARKER`]. Each must be a folder or
/// file itself, not a link. In any other folder they are the player's, and
/// the folder is refused untouched. In the launcher's own folder the
/// refusal names what is in the way.
fn check_fresh_root(root: &Path) -> Result<(), String> {
    check_path_shape(root)?;
    if ncp_host::check_install(root, PathBuf::new()).is_some() {
        return Err(
            "that folder is inside your UT4 install — pick a separate folder for UT99".into(),
        );
    }
    match std::fs::symlink_metadata(root) {
        Ok(meta) if !meta.file_type().is_dir() && !meta.file_type().is_file() => {
            return Err(
                "that folder is a link to another folder — pick a real folder for UT99".into(),
            );
        }
        _ => {}
    }
    match std::fs::read_dir(root) {
        Ok(entries) => {
            let owned = std::fs::symlink_metadata(owner::marker_path(root))
                .is_ok_and(|m| m.file_type().is_file());
            for entry in entries {
                let entry = entry.map_err(|e| e.to_string())?;
                // The entry's own type: a link to a folder is not a folder.
                let leftover = owned
                    && entry.file_type().is_ok_and(|t| {
                        (t.is_dir() || t.is_file())
                            && is_own_leftover(root, &entry.file_name(), t.is_file())
                    });
                if !leftover && owned {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    return Err(format!(
                        "the launcher can't install beside {name} in that folder — move {name} out of it and click Install again, or pick another folder for UT99"
                    ));
                }
                if !leftover {
                    return Err(
                        "that folder isn't empty — pick an empty folder (or a new one) for UT99"
                            .into(),
                    );
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if root.is_file() => Err(format!("that path is a file, not a folder ({e})")),
        Err(e) => Err(format!("can't use that folder: {e}")),
    }
}

/// The one message for a root the launcher can't prove it made (`e`), or
/// one that is gone. The reason goes into the log.
fn not_ours(root: &Path, e: &NotOurs) -> String {
    tracing::info!(root = %root.display(), reason = %e, "UT99 folder not used");
    if std::fs::symlink_metadata(root).is_err() {
        return gone(root);
    }
    format!(
        "The UT99 folder {} wasn't made by this launcher, so the launcher won't install into it, start the game from it or change it. Nothing in it was changed. Pick another folder, or install a fresh copy.",
        root.display()
    )
}

/// The message for an install whose game is no longer in its folder.
fn gone(root: &Path) -> String {
    format!(
        "UT99 isn't in {} any more. Install it again, there or in another folder.",
        root.display()
    )
}

/// Where [`ut99_install`] works.
#[derive(Debug, PartialEq, Eq)]
enum RootChoice {
    /// A build of the launcher's is installed here: update it in place.
    Update(PathBuf),
    /// No build is installed: validate this root as fresh, record it, and
    /// install into it.
    Fresh(PathBuf),
    /// An earlier install of the launcher made this root and its game: take
    /// it over as it is.
    Adopt(PathBuf),
}

/// Decide where an install goes. `recorded` is the root the state names,
/// with what [`owner::check`] found there (after recovery).
///
/// - A recorded root with the launcher's game in it is updated; `picked` is
///   ignored.
/// - A recorded root prepared for a fresh install and still without a game,
///   or one that is not there any more, is installed into again, unless the
///   player picked another folder.
/// - A recorded root the launcher can't prove it made is left alone, as if
///   none were recorded.
/// - Otherwise `picked`, else `default`. A folder there that holds a game
///   the launcher built earlier is taken over ([`RootChoice::Adopt`]); any
///   other gets a fresh install, which [`check_fresh_root`] then checks.
fn choose_root(
    recorded: Option<(&Path, &Result<Owned, NotOurs>)>,
    picked: Option<PathBuf>,
    default: PathBuf,
) -> RootChoice {
    let fresh_or_adopt = |target: PathBuf| match owner::check(&target) {
        Ok(Owned::Installed(_) | Owned::Switching) => RootChoice::Adopt(target),
        Ok(Owned::Prepared | Owned::Absent) | Err(_) => RootChoice::Fresh(target),
    };
    match recorded {
        Some((root, Ok(Owned::Installed(_) | Owned::Switching))) => {
            RootChoice::Update(root.to_path_buf())
        }
        Some((root, Ok(Owned::Prepared | Owned::Absent))) => {
            fresh_or_adopt(picked.unwrap_or_else(|| root.to_path_buf()))
        }
        Some((_, Err(_))) | None => fresh_or_adopt(picked.unwrap_or(default)),
    }
}

/// Validate `root` for a fresh install ([`check_fresh_root`]), create it with
/// its `downloads` folder and [`MARKER`], and record it as the install root
/// (with no build yet) in the state file at `state_file`, before anything is
/// downloaded.
fn prepare_fresh_root(state_file: &Path, root: &Path) -> Result<(), String> {
    check_fresh_root(root)?;
    let downloads = root.join(DOWNLOADS);
    make_downloads(&downloads)
        .map_err(|e| format!("couldn't create the UT99 folder {}: {e}", root.display()))?;
    if !ncp_host::dir_writable(&downloads) {
        return Err(
            "can't install there — that's a protected folder. Pick a normal folder you own, not Program Files or a drive root."
                .into(),
        );
    }
    let marker = downloads.join(MARKER);
    if !marker.is_file() {
        std::fs::write(&marker, MARKER_TEXT)
            .map_err(|e| format!("couldn't prepare the UT99 folder {}: {e}", root.display()))?;
    }
    state::update(state_file, |s| {
        s.install_path = Some(root.to_path_buf());
        s.installed_build = None;
        s.preset_applied = None;
    })?;
    Ok(())
}

/// Take over the root at `root`, which [`owner::check`] proved an earlier
/// install of the launcher made, with its game: finish or undo a switch that
/// was interrupted there (only with the game closed, see [`recover_owned`]),
/// then record the root and the build in use, with the boxes that selected
/// it and its preset. Nothing in the tree changes otherwise.
fn adopt(state_file: &Path, root: &Path, game_running: impl Fn() -> bool) -> Result<(), String> {
    recover_owned(root, game_running)?;
    let record = owner::installed(root).map_err(|e| not_ours(root, &e))?;
    state::update(state_file, |s| {
        s.install_path = Some(root.to_path_buf());
        went_back_to(s, &record);
        s.preset_applied = record.settings_origin().and_then(|from| from.preset);
    })?;
    super::content::tree_changed();
    tracing::info!(root = %root.display(), tag = %record.tag, arch = ?record.arch, "UT99 install taken over");
    Ok(())
}

/// The game program of the tree at `game`, checked against the tree's record so
/// a tree the launcher did not build is never started.
fn game_exe(game: &Path, record: &BuildRecord) -> Result<PathBuf, String> {
    if !record.owns(GAME_EXE) {
        return Err(format!(
            "the installed build has no {GAME_EXE} — update or reinstall UT99"
        ));
    }
    Ok(GAME_EXE
        .split('/')
        .fold(game.to_path_buf(), |p, c| p.join(c)))
}

fn arch_label(arch: Arch) -> &'static str {
    match arch {
        Arch::WindowsAmd64 => "windows-amd64",
        Arch::WindowsX86 => "windows-x86",
    }
}

/// File name the CD image with digest `sha256` is kept under.
fn image_file_name(sha256: &Sha256Digest) -> String {
    format!("UT_GOTY_CD1-{}.iso", &sha256.to_string()[..12])
}

/// File name the settings preset with digest `sha256` is downloaded under.
/// Deleted with the patch archives no longer needed once the install is done.
fn preset_file_name(sha256: &Sha256Digest) -> String {
    format!("preset-{}.zip", &sha256.to_string()[..16])
}

/// File name the patch archive of a build is kept under.
fn patch_file_name(tag: &str, arch: Arch, sha256: &Sha256Digest) -> String {
    let tag: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "{tag}-{}-{}.zip",
        arch_label(arch),
        &sha256.to_string()[..12]
    )
}

/// Which files of the downloads folder to delete: every patch archive,
/// settings preset and runtime files zip (or partial one) not named in
/// `keep`. Only names the launcher gives its own downloads count
/// ([`is_launcher_download`]); any other file there is never deleted. The CD
/// image is never pruned.
fn patches_to_prune<'a>(names: impl IntoIterator<Item = &'a str>, keep: &[String]) -> Vec<String> {
    names
        .into_iter()
        .filter(|name| {
            let base = name.strip_suffix(".part").unwrap_or(name);
            is_launcher_download(base) && !keep.iter().any(|k| k == base)
        })
        .map(str::to_owned)
        .collect()
}

/// Whether `name` has the form the launcher gives a zip it downloads:
/// [`patch_file_name`], [`preset_file_name`] or [`runtime_files_name`], each
/// ending in the start of the file's SHA-256 in lower-case hex.
fn is_launcher_download(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".zip") else {
        return false;
    };
    if stem
        .strip_prefix("preset-")
        .is_some_and(|hex| is_hex(hex, 16))
        || stem
            .strip_prefix("vc-runtime-")
            .is_some_and(|hex| is_hex(hex, 12))
    {
        return true;
    }
    let Some((rest, hex)) = stem.rsplit_once('-') else {
        return false;
    };
    is_hex(hex, 12)
        && [Arch::WindowsAmd64, Arch::WindowsX86]
            .into_iter()
            .any(|arch| {
                rest.strip_suffix(arch_label(arch))
                    .and_then(|tag| tag.strip_suffix('-'))
                    .is_some_and(|tag| {
                        !tag.is_empty()
                            && tag
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                    })
            })
}

/// Whether `text` is `len` lower-case hex digits.
fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Space a built tree takes: the image's game folders plus the unpacked patch
/// and the decompressed maps, generously estimated from the download sizes.
fn tree_estimate(image_size: u64, patch_size: u64) -> u64 {
    image_size.saturating_add(patch_size.saturating_mul(3))
}

/// Space still needed before downloading: what is left to download, the
/// tree to build, and headroom.
fn space_before_download(downloads_left: u64, tree: u64) -> u64 {
    downloads_left.saturating_add(tree).saturating_add(HEADROOM)
}

/// Refuse, before anything is downloaded, an install the drive can't hold.
/// The downloads land before an earlier build in `game.new` or
/// `game.retired` is deleted ([`reclaimable`]), so they must fit in what is
/// free now; that space counts only for the build, which starts after the
/// delete.
fn check_space_before_download(
    free: Option<u64>,
    reclaimable: u64,
    downloads_left: u64,
    tree: u64,
) -> Result<(), String> {
    check_space(
        free,
        downloads_left.saturating_add(HEADROOM),
        "downloading UT99",
    )?;
    check_space(
        free.map(|free| free.saturating_add(reclaimable)),
        space_before_download(downloads_left, tree),
        "downloading and building UT99",
    )
}

/// Refuse when `free` (when readable) is below `needed`.
fn check_space(free: Option<u64>, needed: u64, doing: &str) -> Result<(), String> {
    match free {
        Some(free) if free < needed => Err(format!(
            "not enough free space on that drive — {doing} needs ~{:.1} GB, have {:.1} GB. Free up space and try again.",
            needed as f64 / 1e9,
            free as f64 / 1e9,
        )),
        _ => Ok(()),
    }
}

/// One plain sentence for what [`recover`] did in `root`, or `None` when it
/// did nothing. `clean` is whether a Reinstall's clean tree
/// ([`BuildRecord::clean_install`]) took part: for a finished switch the tree
/// in use now, into which only the player's demos and screenshots were
/// carried; for a finished going back the tree left, whose files the
/// recovery says it carried into the game or kept ([`Recovered`]).
fn recovery_sentence(recovered: &Recovered, root: &Path, clean: bool) -> Option<String> {
    if let (Recovery::Finished(Operation::Revert), true) = (recovered.recovery, clean) {
        return Some(went_back_from_clean(recovered, root));
    }
    let text = match recovered.recovery {
        Recovery::Nothing => return None,
        Recovery::Finished(Operation::Switch) if clean => {
            "A Reinstall that was interrupted has been finished. Your demos and screenshots are in the new install. Your settings, maps and other files are still in the previous build. They stay there until you click Delete previous build, or until a later update or Reinstall replaces that build."
        }
        Recovery::Finished(Operation::Switch) => {
            "An update that was interrupted has been finished. Your files were carried over to the new build; any that clashed with it are in the kept folder."
        }
        Recovery::Finished(Operation::Revert) => {
            "Going back to the previous build was interrupted and has now been finished."
        }
        Recovery::RolledBack(Operation::Switch) => {
            "An update that was interrupted has been undone; you are on the build you had before."
        }
        Recovery::RolledBack(Operation::Revert) => {
            "Going back to the previous build was interrupted and has been undone; you are still on the newer build."
        }
    };
    Some(text.to_string())
}

/// What a finished going back from a clean reinstall in `root` says: where
/// the recovery put the clean tree's files, only the places it used.
fn went_back_from_clean(recovered: &Recovered, root: &Path) -> String {
    let done = "Going back to the previous build was interrupted and has now been finished.";
    let kept = recovered.kept_in.as_deref().map(|folder| {
        let shown = folder.strip_prefix(root).unwrap_or(folder);
        format!(
            "Your settings, maps and other files from the clean reinstall are in {} in your install folder",
            shown.display()
        )
    });
    match (kept, recovered.carried > 0) {
        (Some(kept), true) => format!(
            "{done} {kept}, and its demos and screenshots are in the game. Click Open folder to find them."
        ),
        (Some(kept), false) => format!("{done} {kept}. Click Open folder to find them."),
        (None, true) => {
            format!("{done} The demos and screenshots from the clean reinstall are in the game.")
        }
        (None, false) => done.to_string(),
    }
}

/// The installed build named by `record`.
fn installed_from(record: &BuildRecord) -> InstalledBuild {
    InstalledBuild {
        tag: record.tag.clone(),
        arch: record.arch,
        sha256: record.sha256,
    }
}

/// What the system folder holds of the Visual C++ runtime, the worst of its
/// three files. Only Windows (or Wine) has one; `None` elsewhere.
pub(super) fn system_runtime() -> Option<RuntimeState> {
    vcruntime::system_dir().map(|dir| vcruntime::check(&dir).state())
}

/// What the tree at `game`, a build of `arch`, needs before it can start, with
/// `system` from [`system_runtime`] (passed in so tests do not depend on the
/// machine they run on). Only the 64-bit build needs the runtime.
pub(super) fn runtime_remedy(game: &Path, arch: Arch, system: Option<RuntimeState>) -> Remedy {
    if arch != Arch::WindowsAmd64 {
        return Remedy::Nothing;
    }
    vcruntime::remedy(vcruntime::check(&game.join("System")), system)
}

/// Download for a fresh game folder with no local runtime files. The installer
/// is downloaded before Windows asks for permission to run it.
pub(super) fn fresh_runtime_bytes(
    manifest: &Ut99Manifest,
    arch: Arch,
    system: Option<RuntimeState>,
) -> u64 {
    if arch != Arch::WindowsAmd64 {
        return 0;
    }
    match vcruntime::remedy(vcruntime::FolderCheck([RuntimeState::Missing; 3]), system) {
        Remedy::GameFiles => manifest
            .vc_runtime_files_amd64
            .as_ref()
            .filter(|files| vcruntime::approved_runtime_files(&files.sha256))
            .map_or(0, |files| files.size_bytes),
        Remedy::Installer => manifest
            .vc_redist_amd64
            .as_ref()
            .filter(|redist| vcruntime::approved(&redist.sha256))
            .map_or(0, |redist| redist.size_bytes),
        Remedy::Nothing => 0,
    }
}

/// Build the tab's status from the UT99 state and what is on disk.
/// `vc_runtime` is [`runtime_remedy`] for the tree in use.
fn build_status(
    state: &Ut99State,
    default_install_path: &Path,
    busy: bool,
    can_revert: bool,
    recovered: Option<String>,
    vc_runtime: Remedy,
) -> Ut99Status {
    Ut99Status {
        install_path: state
            .install_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        default_install_path: default_install_path.to_string_lossy().into_owned(),
        installed: state.installed_build.as_ref().map(|b| Ut99Installed {
            tag: b.tag.clone(),
            arch: b.arch,
            weak_frame_limiter: super::weak_frame_limiter(&b.tag),
        }),
        testing_channel: state.testing_channel,
        prefer_32bit: state.prefer_32bit,
        high_priority: state.high_priority,
        busy,
        can_revert,
        kept_moved: 0,
        set_aside: None,
        vc_runtime_missing: state.installed_build.is_some() && vc_runtime == Remedy::Installer,
        runtime_files_missing: state.installed_build.is_some() && vc_runtime == Remedy::GameFiles,
        runtime_note: None,
        files_note: None,
        build_note: None,
        recovered,
        settings: None,
        frame_cap_note: None,
        display: None,
        refused: None,
        adopted: false,
        game_running: false,
        dismissed: state.dismissed_lines().into_iter().collect(),
        backups_kept: state.backups_kept,
        confirm_previous: None,
        offer_changed: None,
        files_only: false,
        settings_note: None,
    }
}

// ---- state and disk ---------------------------------------------------------

/// Files under `dir`, recursively; 0 when it does not exist.
fn count_files(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => count_files(&entry.path()),
            Ok(_) => 1,
            Err(_) => 0,
        })
        .sum()
}

/// The number of files in the kept folder of the install the state file
/// names, taken before an operation, so its answer can say how many of the
/// player's files that operation moved there ([`Ut99Status::kept_moved`]).
/// Nothing in the launcher takes files out of that folder.
pub(super) struct KeptBefore(u64);

impl KeptBefore {
    /// The count now, for the install `state_file` names; 0 with none.
    pub(super) fn count(state_file: &Path) -> Self {
        Self(kept_count(state_file))
    }

    /// How many files came into the kept folder since [`Self::count`].
    pub(super) fn moved(&self, state_file: &Path) -> u64 {
        kept_count(state_file).saturating_sub(self.0)
    }
}

/// Files in the kept folder of the install `state_file` names; 0 with none.
fn kept_count(state_file: &Path) -> u64 {
    state::read(state_file)
        .ok()
        .and_then(|s| s.install_path)
        .map_or(0, |root| count_files(&kept_dir(&root)))
}

/// Bytes of the files under `dir`, recursively, without following links;
/// 0 when it does not exist.
fn tree_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => tree_bytes(&entry.path()),
            Ok(t) if t.is_file() => entry.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// Space an install frees in `root` before it builds: an earlier build left
/// in `game.new` and a tree left at `game.retired`, both deleted first
/// ([`clear_for_staging`]). Their demos and screenshots are moved rather
/// than deleted, so this can be more than is freed; the check right before
/// the build counts what is free by then.
fn reclaimable(root: &Path) -> u64 {
    tree_bytes(&staging_dir(root)).saturating_add(tree_bytes(&retired_dir(root)))
}

/// What a command says when a switch that was interrupted is waiting to be
/// finished and the game is open.
const PENDING_WHILE_OPEN: &str = "An update of UT99 was interrupted and has to be finished first. Close Unreal Tournament, then try again.";

/// Why [`recover_owned`] did not put an interrupted switch in order.
#[derive(Debug, PartialEq, Eq)]
enum RecoverError {
    /// A switch is pending and the game is open: its trees can't move under
    /// it.
    GameOpen,
    /// Anything else, with its message.
    Failed(String),
}

impl From<String> for RecoverError {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

impl From<RecoverError> for String {
    fn from(e: RecoverError) -> Self {
        match e {
            RecoverError::GameOpen => PENDING_WHILE_OPEN.to_string(),
            RecoverError::Failed(e) => e,
        }
    }
}

/// Finish or undo a switch that was interrupted at `root` ([`recover`]), once
/// [`owner::check`] has proved the root the launcher's: a root it can't
/// prove is refused before anything in it is touched.
///
/// Every recovery goes through here, and this is where the game must be
/// closed: recovery moves whole trees and the player's files between them,
/// and a running game holds files in them open and writes its settings back
/// when it closes. `game_running` is asked only while a journal is pending,
/// so a root with nothing to put in order never looks for the game.
fn recover_owned(root: &Path, game_running: impl Fn() -> bool) -> Result<Recovered, RecoverError> {
    recover_owned_in(root, &CallerHolds, game_running)
}

/// [`recover_owned`] with `slot`, the install slot the caller holds.
fn recover_owned_in(
    root: &Path,
    slot: &dyn SlotHeld,
    game_running: impl Fn() -> bool,
) -> Result<Recovered, RecoverError> {
    recover_owned_looking(root, slot, game_running, |path| {
        std::fs::symlink_metadata(path).map(drop)
    })
}

/// What a command says when it can't tell whether a switch is pending.
const JOURNAL_UNREADABLE: &str = "Couldn't check whether an earlier update of UT99 was interrupted, so nothing was changed. Try again in a moment.";

/// [`recover_owned_in`] with `look` asked whether anything is at the
/// journal's name.
fn recover_owned_looking(
    root: &Path,
    slot: &dyn SlotHeld,
    game_running: impl Fn() -> bool,
    look: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<Recovered, RecoverError> {
    owner::check(root).map_err(|e| not_ours(root, &e))?;
    // Anything at the journal's name counts as pending, a broken link
    // included: `recover` decides what it is, and only with the game closed.
    // Without one there is nothing to put in order and the game is not
    // looked for (the status asks this on every refresh). One that can't be
    // looked at may be pending: nothing goes ahead, and the journal and the
    // trees stay for the next try.
    match look(&journal_path(root)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Recovered::NOTHING),
        Err(e) => {
            tracing::warn!(root = %root.display(), error = %e, "UT99 switch journal can't be looked at");
            return Err(RecoverError::Failed(JOURNAL_UNREADABLE.into()));
        }
    }
    let probe = |_: &Path| game_running();
    let recovery =
        match boundary::with_closed_owned_game(root, slot, &probe, Ownership::Root, recover) {
            Ok(done) => done,
            Err(Refused::GameRunning) => Err(SwitchError::GameRunning),
            Err(Refused::NotOurs(e)) => return Err(not_ours(root, &e).into()),
        };
    let recovery = match recovery {
        Ok(recovery) => recovery,
        Err(SwitchError::GameRunning) => {
            tracing::info!(root = %root.display(), "UT99 switch pending; waiting for the game to close");
            return Err(RecoverError::GameOpen);
        }
        Err(e) => return Err(e.to_string().into()),
    };
    if recovery.recovery != Recovery::Nothing {
        super::content::tree_changed();
    }
    Ok(recovery)
}

/// Finish or undo an interrupted switch in `root` ([`recover_owned`], which
/// proves the root the launcher's first and refuses while the game runs),
/// then make the recorded build match the tree in use. Returns the sentence
/// for the tab.
fn recover_and_sync_with(
    state_file: &Path,
    root: &Path,
    game_running: impl Fn() -> bool,
) -> Result<Option<String>, RecoverError> {
    let recovered = recover_owned(root, game_running)?;
    let recovery = recovered.recovery;
    let live = owner::installed(root).ok();
    if let Some(live) = &live {
        // After a revert the tree that was left sits where a staged one would.
        let aside = BuildRecord::load(&staging_dir(root)).ok();
        state::update(state_file, |s| {
            if s.install_path.as_deref() == Some(root) {
                sync_to(s, &recovery, live, aside.as_ref());
            }
        })?;
    }
    // A settings step a stopped launcher left under way is settled before
    // anything reads or changes the settings files again.
    super::backup::settle_left_step(state_file, root, recovery);
    let clean = match recovery {
        Recovery::Finished(Operation::Revert) => {
            BuildRecord::load(&staging_dir(root)).is_ok_and(|left| left.clean_install)
        }
        _ => live.is_some_and(|live| live.clean_install),
    };
    Ok(recovery_sentence(&recovered, root, clean))
}

/// [`recover_and_sync_with`], looking for the game in `root` itself, for
/// tests here and in the other modules of the tab.
#[cfg(test)]
pub(super) fn recover_and_sync(state_file: &Path, root: &Path) -> Result<Option<String>, String> {
    recover_and_sync_with(state_file, root, || game_running_in(root)).map_err(String::from)
}

/// What the commands that use the installed game say without one.
pub(super) const NOT_INSTALLED: &str = "UT99 isn't installed";

/// The root of the installed game, for a command that reads it for use or
/// writes to it; the caller holds the install slot. A switch that was
/// interrupted is put in order first ([`recover_and_sync_with`], which proves the
/// root the launcher's before it recovers, and refuses while the game runs),
/// and the game in use must then be one the launcher built
/// ([`owner::installed`]). Returns the root and the game's record.
pub(super) fn installed_root(state_file: &Path) -> Result<(PathBuf, BuildRecord), String> {
    installed_root_with(state_file, game_running_in)
}

/// [`installed_root`], with `game_running` asked whether the game is open
/// in the recorded root (only while a switch is pending).
pub(super) fn installed_root_with(
    state_file: &Path,
    game_running: impl Fn(&Path) -> bool,
) -> Result<(PathBuf, BuildRecord), String> {
    let root = state::read(state_file)?.install_path.ok_or(NOT_INSTALLED)?;
    recover_and_sync_with(state_file, &root, || game_running(&root))?;
    if state::read(state_file)?.installed_build.is_none() {
        return Err(NOT_INSTALLED.into());
    }
    let record = owner::installed(&root).map_err(|e| not_ours(&root, &e))?;
    Ok((root, record))
}

/// Make the state match `live`, the record of the tree in use after
/// `recovery`. After a revert the player is on the previous build, so the
/// boxes follow it; otherwise only the build is synced.
///
/// A revert is known two ways: recovery just finished one, or it finished
/// before a crash that came ahead of the state write. The second leaves no
/// journal, but it does leave the state naming the build that now sits aside
/// (`aside`, the record of `game.new`) while another one is in use.
fn sync_to(
    s: &mut Ut99State,
    recovery: &Recovery,
    live: &BuildRecord,
    aside: Option<&BuildRecord>,
) {
    let recorded = s.installed_build.as_ref();
    let unrecorded_revert = recorded != Some(&installed_from(live))
        && aside.is_some_and(|a| recorded == Some(&installed_from(a)));
    if matches!(recovery, Recovery::Finished(Operation::Revert)) || unrecorded_revert {
        went_back_to(s, live);
    } else {
        s.installed_build = Some(installed_from(live));
    }
    // The record says where the settings of the tree in use came from; one
    // recorded before that was kept says nothing about it.
    take_settings_origin(s, live);
}

/// Take where the settings of the tree with `record` came from into the
/// state, when its record says.
fn take_settings_origin(s: &mut Ut99State, record: &BuildRecord) {
    if let Some(from) = record.settings_origin() {
        s.preset_applied = from.preset;
    }
}

/// Where the settings of a tree being built come from: the preset written
/// into it (`written`, or none) when it is `fresh` (a first install or a
/// reinstall, which carry nothing over); otherwise, the settings being
/// carried over from the tree in use (`live`), where those came from, or
/// what the state knows (`known`) when its record can't say.
fn new_tree_settings(
    fresh: bool,
    written: Option<Sha256Digest>,
    live: Option<&BuildRecord>,
    known: Option<Sha256Digest>,
) -> SettingsFrom {
    if fresh {
        return SettingsFrom { preset: written };
    }
    live.and_then(BuildRecord::settings_origin)
        .unwrap_or(SettingsFrom { preset: known })
}

/// Record that the player is now on `record`, the build kept from before. The
/// boxes go back to what selected it; otherwise they would still select the
/// build just left and the tab would offer it again. A tree built before the
/// boxes were recorded with it still says one thing: a 64-bit build was never
/// selected with the 32-bit box ticked.
fn went_back_to(s: &mut Ut99State, record: &BuildRecord) {
    s.installed_build = Some(installed_from(record));
    match record.options {
        Some(options) => {
            s.testing_channel = options.testing_channel;
            s.prefer_32bit = options.prefer_32bit;
        }
        None if record.arch == Arch::WindowsAmd64 => s.prefer_32bit = false,
        None => {}
    }
    take_settings_origin(s, record);
}

/// The status for the tab, reading the state file at `state_file`. Nothing
/// in the install folder is read for the status (its kept files, previous
/// build, runtime files, settings) unless the game in it is one the
/// launcher built.
pub(super) fn current_status(
    state_file: &Path,
    recovered: Option<String>,
) -> Result<Ut99Status, String> {
    current_status_with(state_file, recovered, system_runtime(), game_running_in)
}

/// [`current_status`] with `system` from [`system_runtime`] and `running`
/// asked whether the game runs from a root (passed in so tests do not
/// depend on the machine they run on).
fn current_status_with(
    state_file: &Path,
    recovered: Option<String>,
    system: Option<RuntimeState>,
    running: impl FnOnce(&Path) -> bool,
) -> Result<Ut99Status, String> {
    let mut state = state::read(state_file)?;
    let default = default_root(&default_base());
    let mut refused = None;
    let mut live = None;
    if let Some(root) = state.install_path.clone() {
        match owner::check(&root) {
            Ok(Owned::Installed(_)) => live = Some(root),
            Ok(Owned::Switching) => {}
            Ok(Owned::Prepared | Owned::Absent) => {
                if state.installed_build.take().is_some() {
                    refused = Some(gone(&root));
                }
            }
            Err(e) => {
                refused = Some(not_ours(&root, &e));
                state.install_path = None;
                state.installed_build = None;
            }
        }
    }
    let root = live.as_deref();
    let can_revert = root.is_some_and(|r| old_dir(r).join(RECORD_FILE).is_file());
    let vc_runtime = match (root, &state.installed_build) {
        (Some(root), Some(build)) => runtime_remedy(&game_dir(root), build.arch, system),
        _ => Remedy::Nothing,
    };
    let mut status = build_status(
        &state,
        &default,
        INSTALLING.load(Ordering::Acquire),
        can_revert,
        recovered,
        vc_runtime,
    );
    status.refused = refused;
    status.game_running = state.install_path.as_deref().is_some_and(running);
    if let Some(root) = root.filter(|_| state.installed_build.is_some()) {
        status.display = pc::display();
        status.settings = installed_settings(&game_dir(root), status.display.as_ref());
        if status.settings.is_none() {
            status.settings_note =
                linked_settings_file(&game_dir(root), SettingsFile::UnrealTournament);
        }
        // Without a readable ini there is no limit box to point to: only the
        // driver note can be due.
        status.frame_cap_note =
            state
                .installed_build
                .as_ref()
                .and_then(|b| match &status.settings {
                    Some(set) => frame_cap_note(&b.tag, set.frame_rate_limit),
                    None => super::weak_frame_limiter(&b.tag).then_some(FrameCapNote::Driver),
                });
    }
    Ok(status)
}

/// The settings the tab shows outside the advanced options ([`Ut99Settings`])
/// of the game tree at `game` on the desktop `display`, read from its
/// `UnrealTournament.ini`; `None` when that can't be read.
fn installed_settings(game: &Path, display: Option<&Display>) -> Option<Ut99Settings> {
    GameSettings::load(&game.join("System"))
        .ok()
        .map(|s| Ut99Settings::from_game(&s, display))
}

/// Make the launcher's `downloads` folder `dir` (`<root>/downloads`) when it
/// is missing, refused when it or the root above it is a link or junction or
/// a file ([`plain_downloads`], looked at before and after).
pub(super) fn make_downloads(dir: &Path) -> io::Result<()> {
    plain_downloads(dir)?;
    std::fs::create_dir_all(dir)?;
    plain_downloads(dir)
}

/// Refuse the launcher's `downloads` folder `dir` when it, or the install
/// root above it, is a link or junction or a file, looked at now
/// ([`ncp_host::ut99::links::plain_below`]): nothing is written, renamed or
/// deleted behind one. Asked right before each such change in it; a folder
/// not there yet is fine.
pub(super) fn plain_downloads(dir: &Path) -> io::Result<()> {
    ncp_host::ut99::links::plain_below(dir.parent().unwrap_or(dir), dir)
}

/// Delete the launcher's own file `path` of its `downloads` folder, best
/// effort, unless that folder is a link now ([`plain_downloads`]).
fn remove_download(path: &Path) {
    let folder = path.parent().unwrap_or(path);
    match plain_downloads(folder) {
        Ok(()) => {
            let _ = std::fs::remove_file(path);
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "a download is kept, its folder is a link")
        }
    }
}

/// Delete the patch archives in `downloads` that belong to neither `current`
/// nor the build kept in `<root>/game.old`. Best-effort.
fn prune_downloads(root: &Path, downloads: &Path, current: String) {
    let mut keep = vec![current];
    if let Ok(old) = BuildRecord::load(&old_dir(root)) {
        keep.push(patch_file_name(&old.tag, old.arch, &old.sha256));
    }
    let Ok(entries) = std::fs::read_dir(downloads) else {
        return;
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for name in patches_to_prune(names.iter().map(String::as_str), &keep) {
        remove_download(&downloads.join(name));
    }
}

/// Runs `UCC.exe` like [`ProcessRunner`] unless [`ut99_cancel`] was called,
/// so a cancel stops a build at its next map instead of after all of them.
struct CancellableRunner(ProcessRunner);

impl UccRunner for CancellableRunner {
    fn run(&mut self, program: &Path, args: &[OsString], cwd: &Path) -> io::Result<()> {
        if CANCEL.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        self.0.run(program, args, cwd)
    }
}

fn download_error(e: ncp_net::NetError) -> String {
    match e {
        ncp_net::NetError::Cancelled => "cancelled".to_string(),
        ncp_net::NetError::Io(io)
            if io.raw_os_error() == Some(5) || io.kind() == io::ErrorKind::PermissionDenied =>
        {
            "couldn't write the download to the UT99 folder — it may be write-protected or blocked by antivirus.".to_string()
        }
        other => other.to_string(),
    }
}

/// One file to have verified in the downloads folder.
struct Download {
    sha256: Sha256Digest,
    size: u64,
    path: PathBuf,
    download_phase: &'static str,
    verify_phase: &'static str,
}

impl Download {
    fn part(&self) -> PathBuf {
        PathBuf::from(format!("{}.part", self.path.to_string_lossy()))
    }

    /// Its folder looked at right before a file in it is written, renamed
    /// or deleted ([`plain_downloads`]).
    fn plain(&self) -> Result<(), String> {
        plain_downloads(self.path.parent().unwrap_or(&self.path)).map_err(|e| e.to_string())
    }

    /// Whether the kept file is still exactly the signed one. A file that is
    /// not is deleted.
    async fn kept_is_good(&self, app: &AppHandle) -> Result<bool, String> {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return Ok(false);
        };
        if meta.len() == self.size {
            let app_v = app.clone();
            let phase = self.verify_phase;
            let digest = ncp_net::hash_file(&self.path, move |d, t| emit(&app_v, phase, d, t))
                .await
                .map_err(|e| e.to_string())?;
            if digest == self.sha256 {
                return Ok(true);
            }
        }
        self.plain()?;
        std::fs::remove_file(&self.path).map_err(|e| e.to_string())?;
        Ok(false)
    }

    /// Bytes still to download.
    fn left(&self) -> u64 {
        let have = std::fs::metadata(self.part()).map_or(0, |m| m.len());
        self.size.saturating_sub(have.min(self.size))
    }

    /// Download (resuming any partial), verify, and rename into place.
    async fn fetch(
        &self,
        url: &str,
        app: &AppHandle,
        client: &ncp_net::Client,
    ) -> Result<(), String> {
        let app = app.clone();
        self.fetch_with(url, client, move |phase, d, t| emit(&app, phase, d, t))
            .await
    }

    /// Try each mirror in `urls` in order until one gives the signed file.
    /// Mirrors carry the same signed bytes and the digest is checked over the
    /// whole file, so a partial one mirror left is resumed from the next, and
    /// the partial the last one left stays for the next try.
    async fn fetch_from_mirrors(
        &self,
        urls: &[String],
        client: &ncp_net::Client,
        progress: impl Fn(&'static str, u64, u64) + Clone + Send + Sync + 'static,
    ) -> Result<(), String> {
        let mut last = Err("the manifest names no download for the game image".to_string());
        for url in urls {
            last = self.fetch_with(url, client, progress.clone()).await;
            if last.is_ok() || CANCEL.load(Ordering::Relaxed) {
                break;
            }
        }
        last
    }

    /// [`Self::fetch`] reporting progress to `progress` as `(phase, done,
    /// total)`. A failure keeps the partial for the next try to resume,
    /// unless its bytes are proven wrong: more or fewer bytes than signed,
    /// or another digest.
    async fn fetch_with(
        &self,
        url: &str,
        client: &ncp_net::Client,
        progress: impl Fn(&'static str, u64, u64) + Clone + Send + Sync + 'static,
    ) -> Result<(), String> {
        let part = self.part();
        let phase = self.download_phase;
        let report = progress.clone();
        tracing::info!(phase, url, bytes = self.size, "download starts");
        self.plain()?;
        // A cancel ends the download at once, also while the server sends
        // nothing; the partial stays for the next try.
        let fetched = super::content::until_stopped(
            super::log::scope(ncp_net::download_resumable(
                client,
                url,
                self.size,
                &part,
                &CANCEL,
                move |d, t| report(phase, d, t),
            )),
            || CANCEL.load(Ordering::Relaxed),
        )
        .await
        .unwrap_or(Err(ncp_net::NetError::Cancelled));
        if let Err(e) = fetched {
            if matches!(
                e,
                ncp_net::NetError::OversizeBody { .. } | ncp_net::NetError::SizeMismatch { .. }
            ) && self.plain().is_ok()
            {
                let _ = std::fs::remove_file(&part);
            }
            let e = download_error(e);
            tracing::warn!(phase, url, error = %e, "download failed");
            return Err(e);
        }

        let phase = self.verify_phase;
        let digest = ncp_net::hash_file(&part, move |d, t| progress(phase, d, t))
            .await
            .map_err(|e| e.to_string())?;
        if digest != self.sha256 {
            tracing::warn!(
                phase,
                url,
                "download does not match the signed manifest, discarded"
            );
            if self.plain().is_ok() {
                let _ = std::fs::remove_file(&part);
            }
            return Err(
                "the download failed verification (its contents don't match the signed manifest) — it was discarded. Try again."
                    .into(),
            );
        }
        self.plain()?;
        std::fs::rename(&part, &self.path).map_err(|e| e.to_string())
    }
}

// ---- commands ---------------------------------------------------------------

/// The UT99 tab's install status. No network. When an install is recorded in
/// a folder the launcher can prove it made, and nothing else is running, a
/// switch that was interrupted there is finished or undone first, once the
/// game is closed; a folder it can't prove is left as it is and the status
/// says so. Read on a blocking thread: finishing a switch moves folders.
#[tauri::command]
pub async fn ut99_status(app: AppHandle) -> Result<Ut99Status, String> {
    status_off_main(state::path(&app)?, game_running_in).await
}

/// [`ut99_status`] with the state file `state_file` and `running` asked
/// whether the game runs from a root.
async fn status_off_main(
    state_file: PathBuf,
    running: fn(&Path) -> bool,
) -> Result<Ut99Status, String> {
    tauri::async_runtime::spawn_blocking(move || status_at(&state_file, running))
        .await
        .map_err(|e| format!("reading the UT99 status failed to run: {e}"))?
}

/// What [`status_off_main`] runs on its blocking thread. The install slot is
/// claimed and released here, never held across an await.
fn status_at(path: &Path, running: fn(&Path) -> bool) -> Result<Ut99Status, String> {
    let root = state::read(path)?.install_path;
    let recovered = match root {
        Some(root)
            if matches!(
                owner::check(&root),
                Ok(Owned::Installed(_) | Owned::Switching)
            ) =>
        {
            match InstallSlot::claim() {
                Ok(_slot) => status_recovery(path, &root, || running(&root))?,
                Err(_) => None,
            }
        }
        _ => None,
    };
    current_status_with(path, recovered, system_runtime(), running)
}

/// The status's recovery in `root` ([`recover_and_sync_with`]); the caller holds
/// the install slot. While the game runs a pending switch waits: the status
/// is still shown, and a later one puts the switch in order once the game is
/// closed.
fn status_recovery(
    state_file: &Path,
    root: &Path,
    game_running: impl Fn() -> bool,
) -> Result<Option<String>, String> {
    match recover_and_sync_with(state_file, root, game_running) {
        Ok(sentence) => Ok(sentence),
        Err(RecoverError::GameOpen) => Ok(None),
        Err(RecoverError::Failed(e)) => Err(e),
    }
}

/// Save the testing and 32-bit boxes. Takes effect at the next install or
/// update.
#[tauri::command]
pub fn ut99_set_options(
    app: AppHandle,
    testing_channel: bool,
    prefer_32bit: bool,
) -> Result<Ut99Status, String> {
    let path = state::path(&app)?;
    state::update(&path, |s| {
        s.testing_channel = testing_channel;
        s.prefer_32bit = prefer_32bit;
    })?;
    tracing::info!(
        testing_builds = testing_channel,
        prefer_32bit,
        "UT99 options saved"
    );
    current_status(&path, None)
}

/// Cancel a running install or update. The game in use is not changed.
/// What is already downloaded is kept so the next attempt resumes it; a
/// first install also keeps the folder it prepared, with its downloads. A
/// cancel taken before the install chose its folder ends it there: no folder
/// is taken over, put in order or prepared after it. Returns whether the
/// cancel was taken: `false` when no install runs or it is past its point of
/// no return (the switch, or taking over a folder), after which it finishes.
#[tauri::command]
pub fn ut99_cancel() -> bool {
    let _gate = CANCEL_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !cancellable() {
        return false;
    }
    CANCEL.store(true, Ordering::Relaxed);
    // An Update that only repairs is cancellable while it fetches PG's
    // files: their download stops at once too.
    super::content::stop_step();
    true
}

/// Install UT99, or update the recorded install to the build the manifest
/// selects for this player.
///
/// With no build installed yet, `path` is the root to install into (empty or
/// not there yet, apart from what an earlier unfinished attempt of the
/// launcher left in a root it made; `None` takes the recorded root, or by
/// default a folder of the player's own). A folder that holds a game an
/// earlier install of the launcher made is taken over as it is instead of
/// installed into, and nothing is downloaded. The root is recorded before
/// anything is downloaded, so a crash after the game is switched in still
/// leaves an install the launcher finds again. Picking another folder while
/// an earlier install is unfinished records the new one instead; the old
/// folder is left on disk as it is (it may hold a download that can still be
/// resumed). With a build installed, `path` is ignored and the install is
/// updated in place. A recorded folder the launcher can't prove it made is
/// never touched: it is treated as if none were recorded.
/// On a first install, when the manifest names a settings preset for the
/// build, it is downloaded and verified with the rest and written into the
/// new tree before the switch, followed by this PC's values; when that fails
/// the install fails and no game is put in place.
/// When the build is the 64-bit one and this PC lacks the Visual C++ runtime,
/// the runtime is installed before the game is built (building it runs the
/// patch's `UCC.exe`, which needs the runtime); if that fails or is declined,
/// nothing is built, the downloads are kept and the install stops with what
/// to do. Where the runtime's files belong next to the game (Wine), they are
/// put there after the switch; if that fails, the install still stands and
/// the status says so.
/// Emits `ut99-progress` events.
///
/// `offer` is what the tab offered when it was clicked ([`Ut99Offer`]):
/// when what the fresh manifest selects now differs, nothing is done and
/// the status carries the check's answer for now
/// ([`Ut99Status::offer_changed`]).
/// With `backup`, an update that builds another tree backs the settings of
/// the game in use up first, before anything is downloaded or built.
#[tauri::command]
pub async fn ut99_install(
    app: AppHandle,
    path: Option<String>,
    offer: OfferArg,
    backup: bool,
) -> Result<Ut99Status, Ut99InstallError> {
    install(app, path, false, backup, offer).await
}

/// Reinstall the build the manifest selects for this player: a complete new
/// tree with PG's settings preset, built exactly as a first install builds
/// one, switched in with only the player's demos and screenshots carried over
/// from the tree in use (not their settings, cache or downloaded maps). That
/// tree is kept as the previous build, as after an update, so
/// [`ut99_revert`] goes back to it as it was and [`ut99_discard_previous`]
/// deletes it. Emits `ut99-progress` events. `offer` as for
/// [`ut99_install`]. With `backup`, the settings of the install in use are
/// backed up first, before anything is downloaded or built: a backup that
/// fails refuses the reinstall with nothing done. Once the new build is
/// switched in, that backup is the latest settings step.
#[tauri::command]
pub async fn ut99_reinstall(
    app: AppHandle,
    offer: OfferArg,
    backup: bool,
) -> Result<Ut99Status, Ut99InstallError> {
    install(app, None, true, backup, offer).await
}

/// What Install, Update and Clean reinstall take as the tab's offer: always
/// a build or files only. When the tab can't tell which, it shows Check for
/// updates instead of the button.
pub(super) type OfferArg = Ut99Offer;

/// What the tab offered when Install, Update or Clean reinstall was
/// clicked.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ut99Offer {
    /// Only what is missing next to the current build: PG's files and the
    /// runtime files.
    Files,
    /// This game build: release tag, architecture and patch archive.
    Build {
        tag: String,
        arch: Arch,
        sha256: Sha256Digest,
    },
}

/// What an install would do now with `manifest` and `state`: only put
/// files back when `files_only` ([`repair_only`]), else build the selected
/// build (`None` when none fits this PC).
fn would_do(manifest: &Ut99Manifest, state: &Ut99State, files_only: bool) -> Option<Ut99Offer> {
    if files_only {
        return Some(Ut99Offer::Files);
    }
    let sel = manifest.select_build(
        state.testing_channel,
        machine_64bit() && !state.prefer_32bit,
    )?;
    Some(Ut99Offer::Build {
        tag: sel.build.tag.clone(),
        arch: sel.arch,
        sha256: sel.artifact.sha256,
    })
}

/// Whether what was `offered` is still what an install would do.
fn offer_holds(
    offered: &Ut99Offer,
    manifest: &Ut99Manifest,
    state: &Ut99State,
    files_only: bool,
) -> bool {
    would_do(manifest, state, files_only).as_ref() == Some(offered)
}

/// The status of an install that did nothing because the offer changed,
/// with the check's answer for now. The caller has released the install
/// slot: PG's files are checked as the tab's check checks them.
async fn offer_changed(state_file: &Path, manifest: &Ut99Manifest) -> Result<Ut99Status, String> {
    let state = state::read(state_file)?;
    tracing::info!("UT99 install: what is on offer changed since the check; nothing was done");
    let (files, files_error) = if state.installed_build.is_some() {
        match super::content::check_files(state_file, manifest.content.as_ref()).await {
            Ok(files) => (files, None),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, None)
    };
    let selected = manifest.select_build(
        state.testing_channel,
        machine_64bit() && !state.prefer_32bit,
    );
    let runtime = selected
        .filter(|sel| sel.arch == Arch::WindowsAmd64)
        .and_then(|_| system_runtime());
    let content = super::content::fresh_install_bytes(
        manifest.content.as_ref(),
        selected.is_some() && state.installed_build.is_none(),
    )
    .await;
    let mut status = current_status(state_file, None)?;
    status.offer_changed = Some(super::Ut99ManifestStatus {
        files,
        files_error,
        ..super::status(manifest, &state, machine_64bit(), runtime, content)
    });
    Ok(status)
}

/// Where [`settle_root`] left an install.
#[derive(Debug)]
enum Settled {
    /// A folder an earlier install of the launcher made was taken over; the
    /// install is done.
    Adopted,
    /// Install or update in `root`, with the state as read after a recovery
    /// there.
    Work {
        root: PathBuf,
        first_install: bool,
        state: Box<Ut99State>,
    },
}

/// Decide where an install works ([`choose_root`]) with `state` from the
/// manifest's fetch, and do what has to happen there before anything is
/// downloaded: put an interrupted switch in the recorded root in order, take
/// over a picked folder an earlier install made, or prepare a fresh root.
///
/// The cancel is open from the start of the install, the fetch included, so
/// each of these steps is ordered against it: a cancel taken first ends the
/// install with nothing changed, and none is taken while a step runs. Taking
/// a folder over ends the install, so it is its point of no return
/// ([`commit`]). Recovery refuses while the game runs ([`recover_owned`]),
/// and an update or a take-over also waits for the game to close.
fn settle_root(
    state_file: &Path,
    mut state: Ut99State,
    picked: Option<PathBuf>,
    reinstall: bool,
    game_running: impl Fn(&Path) -> bool,
) -> Result<Settled, String> {
    // The recorded root is proved the launcher's before anything touches it,
    // recovery included. A switch finished just before a crash leaves a game
    // the state does not name yet; it is picked up before deciding whether
    // this is an update.
    let recorded_root = state.install_path.clone();
    let mut recorded = recorded_root.as_deref().map(owner::check);
    if let (Some(root), Some(Ok(Owned::Installed(_) | Owned::Switching))) =
        (&recorded_root, &recorded)
    {
        unless_cancelled(|| {
            recover_and_sync_with(state_file, root, || game_running(root)).map_err(String::from)
        })?;
        state = state::read(state_file)?;
        recorded = Some(owner::check(root));
    }

    // A picked path is judged by its shape before anything looks at what is
    // there: a folder with a launcher-built game in it is taken over, and a
    // drive, a share or a path that steps up must never be.
    if let Some(picked) = &picked {
        check_path_shape(picked)?;
    }
    let choice = choose_root(
        recorded_root.as_deref().zip(recorded.as_ref()),
        picked,
        default_root(&default_base()),
    );
    match choice {
        RootChoice::Update(root) => {
            if game_running(&root) {
                return Err("Close Unreal Tournament first — updating replaces its files.".into());
            }
            previous_build_ours(&root, reinstall)?;
            Ok(Settled::Work {
                root,
                first_install: false,
                state: Box::new(state),
            })
        }
        RootChoice::Fresh(_) | RootChoice::Adopt(_) if reinstall => {
            Err(match (&recorded_root, &recorded) {
                (Some(root), Some(Err(e))) => not_ours(root, e),
                _ => "UT99 isn't installed yet — install it first.".into(),
            })
        }
        RootChoice::Adopt(root) => {
            if game_running(&root) {
                return Err(
                    "Close Unreal Tournament first — the launcher has to check that folder's game."
                        .into(),
                );
            }
            commit()?;
            adopt(state_file, &root, || game_running(&root))?;
            Ok(Settled::Adopted)
        }
        RootChoice::Fresh(root) => {
            unless_cancelled(|| prepare_fresh_root(state_file, &root))?;
            Ok(Settled::Work {
                root,
                first_install: true,
                state: Box::new(state),
            })
        }
    }
}

/// What an install says when the game was started while it downloaded or
/// built, so the new build was not switched in.
const STARTED_DURING_INSTALL: &str = "Unreal Tournament was started before the new build could be put in place, so your game wasn't changed. Close the game and try again. What was already downloaded is kept.";

/// What an Update or a Switch says when `game.old` is not a previous build
/// the launcher made. Both buttons run the same command, so it names neither.
const FOREIGN_OLD_UPDATE: &str = "The folder game.old in your install folder was not made by the launcher, so it was left as it is. Move it out or rename it, then try again.";

/// What a Reinstall says when `game.old` is not a previous build the
/// launcher made.
const FOREIGN_OLD_REINSTALL: &str = "The folder game.old in your install folder was not made by the launcher, so it was left as it is. Move it out or rename it, then click Clean reinstall again.";

/// Refuse an update or reinstall in `root` whose `game.old` is not a previous
/// build the launcher made ([`check_previous_build`], which only reads). The
/// switch replaces `game.old`, and a folder of someone else's there must not
/// be found only at the switch, after `game.new` was cleared (which moves its
/// demos and screenshots into the game in use) and a new tree was built. A
/// root without `game.old` passes, so a first install is never stopped here.
fn previous_build_ours(root: &Path, reinstall: bool) -> Result<(), String> {
    check_previous_build(root).map_err(|e| {
        tracing::warn!(root = %root.display(), error = %e, "UT99 previous build refused");
        match e {
            SwitchError::Refused { .. } if reinstall => FOREIGN_OLD_REINSTALL.to_string(),
            SwitchError::Refused { .. } => FOREIGN_OLD_UPDATE.to_string(),
            other => format!("couldn't check the previous build: {other}. Nothing was changed."),
        }
    })
}

/// What a Repair says when the previous build changed after the player
/// agreed to replace it, found right before the switch.
const PREVIOUS_CHANGED: &str =
    "Your previous build changed, so Repair didn't replace it. Nothing was changed.";

/// What an Update or Repair that would replace the previous build says when
/// its folder can't be identified. Delete previous build does not need to
/// identify it, so it is the way out.
pub(super) const PREVIOUS_UNIDENTIFIED: &str = "The launcher can't identify the folder of your previous build (game.old), so it won't replace it. Nothing was changed. Click Delete previous build under Advanced options, then try again.";

/// The previous build in `root` a switch would replace and the player has
/// not agreed to replace (`agreed`, as they were shown it): `None` when
/// there is none, or it is exactly the one agreed to. Only reads.
pub(super) fn unagreed_previous(
    root: &Path,
    agreed: Option<&PreviousBuild>,
) -> Result<Option<PreviousBuild>, String> {
    previous_build_ours(root, false)?;
    let found = previous_build_now(root)
        .map_err(|e| format!("couldn't check the previous build: {e}. Nothing was changed."))?;
    judge_previous(found, agreed)
}

/// [`unagreed_previous`] once the previous build there (`found`) is read:
/// one whose folder can't be identified is refused outright, since asking
/// the player again could never match it.
fn judge_previous(
    found: Option<PreviousBuild>,
    agreed: Option<&PreviousBuild>,
) -> Result<Option<PreviousBuild>, String> {
    if found.as_ref().is_some_and(|found| found.tree.is_none()) {
        return Err(PREVIOUS_UNIDENTIFIED.to_string());
    }
    Ok(found.filter(|found| !agreed.is_some_and(|agreed| found.is_the_one(agreed))))
}

/// What [`switch_and_settle`] needs about the player's settings files: the
/// tab's state file, whether nothing of the player's is carried (`fresh`: a
/// first install or a clean reinstall), the build switched to, PG's
/// settings list for a build tag, and for a clean reinstall the settings
/// step it is, with the backup it took (`Some(None)`: none).
struct Carry<'a> {
    state_file: &'a Path,
    fresh: bool,
    to: ncp_host::ut99::backup::Build,
    list_for: &'a dyn Fn(&str) -> super::fill::List,
    settings_step: Option<Option<String>>,
}

/// [`build_and_switch`] for the tab: right before the switch, what is owed
/// to the settings files carried into another build is noted
/// ([`super::fill::owe`]); once switched, the state records the build and
/// the owed fill is settled ([`super::fill::settle_held`]), which never
/// fails the switch. A clean reinstall's settings step is recorded once
/// the tree is built, before the switch (a record that fails switches
/// nothing), and settled by whether the switch was made; one that stopped
/// with the switch half-made is settled by its recovery.
#[allow(clippy::too_many_arguments)]
fn switch_and_settle(
    carry: &Carry<'_>,
    root: &Path,
    reinstall: bool,
    may: MayReplace<'_>,
    pg_list: Option<Sha256Digest>,
    slot: &dyn SlotHeld,
    game_running: impl Fn() -> bool,
    build: impl FnOnce(&Path) -> Result<BuildRecord, String>,
    switching: impl Fn(u64),
) -> Result<BuildRecord, Ut99InstallError> {
    let under_way = std::cell::RefCell::new(None);
    let built = |staging: &Path| {
        let record = build(staging)?;
        if let Some(backup) = &carry.settings_step {
            // The mark of the tree built here, which it keeps once in use,
            // tells a later recovery whether the switch happened.
            let tree = super::backup::tree_mark(staging);
            let begun = super::backup::begin_switch_step(
                carry.state_file,
                root,
                backup.as_deref(),
                tree.as_deref(),
            )
            .map_err(|e| not_noted(&e))?;
            *under_way.borrow_mut() = Some(begun);
        }
        Ok(record)
    };
    let switched = build_and_switch(
        root,
        reinstall,
        may,
        pg_list,
        slot,
        &game_running,
        built,
        |done| {
            if done == 0 {
                let from = (!carry.fresh)
                    .then(|| owner::installed(root).ok())
                    .flatten();
                super::fill::owe(
                    carry.state_file,
                    root,
                    FillStep::Update,
                    from.as_ref(),
                    carry.to.clone(),
                );
            }
            switching(done);
        },
    );
    let step = under_way.into_inner();
    let record = match switched {
        Ok(record) => record,
        Err(e) => {
            // Without a journal the tree in use is the one before the step.
            if let Some(step) = step.filter(|_| !journal_path(root).exists()) {
                if let Err(note) = step.settle_switch(false) {
                    tracing::warn!(error = %note, "the reinstall that stopped couldn't be noted");
                }
            }
            return Err(e.into());
        }
    };
    if let Some(step) = step {
        if let Err(note) = step.settle_switch(true) {
            tracing::warn!(error = %note, "the reinstall's settings step couldn't be noted");
        }
    }
    // The game is switched in: a failure from here on is no proof that
    // nothing changed.
    state::update(carry.state_file, |s| {
        s.install_path = Some(root.to_path_buf());
        s.installed_build = Some(installed_from(&record));
        take_settings_origin(s, &record);
    })
    .map_err(|e| Ut99InstallError::switched(e, Vec::new()))?;
    super::fill::settle_held(carry.state_file, carry.list_for, |_| game_running());
    Ok(record)
}

/// The build step of an install in `root`, on a thread of its own: put a
/// pending switch in order ([`recover_owned`]), check that a previous build
/// there is the launcher's ([`previous_build_ours`]; `reinstall` picks the
/// wording) and one `may` allows to replace, clear the way for the new tree
/// ([`clear_for_staging`]), `build` it into the folder it is given, then
/// pass the point of no return ([`commit`]) and switch it in, calling
/// `switching` with 0 before and 1 after. `slot` is the install slot this
/// thread holds itself ([`InstallSlot::share`]), so it stays held while the
/// trees move even when the command that claimed it is gone.
///
/// `game_running` is asked again right before the trees move, after the
/// long download and build: before clearing (which moves an earlier build's
/// demos and screenshots into the game in use) and at the switch's boundary
/// entry. While it runs nothing is switched; a built tree waits in
/// `game.new`, and the next attempt clears it. The previous build is checked
/// again here too, and by the switch itself: the folder can change during
/// the download.
#[allow(clippy::too_many_arguments)]
fn build_and_switch(
    root: &Path,
    reinstall: bool,
    may: MayReplace<'_>,
    pg_list: Option<Sha256Digest>,
    slot: &dyn SlotHeld,
    game_running: impl Fn() -> bool,
    build: impl FnOnce(&Path) -> Result<BuildRecord, String>,
    switching: impl Fn(u64),
) -> Result<BuildRecord, String> {
    recover_owned_in(root, slot, &game_running)?;
    if game_running() {
        return Err(STARTED_DURING_INSTALL.into());
    }
    previous_build_ours(root, reinstall)?;
    if let MayReplace::Only(agreed) = may {
        if unagreed_previous(root, agreed)?.is_some() {
            return Err(PREVIOUS_CHANGED.into());
        }
    }
    let probe = |_: &Path| game_running();
    clear_for_staging(root, slot, &probe)?;
    let record = build(&staging_dir(root))?;
    if game_running() {
        return Err(STARTED_DURING_INSTALL.into());
    }
    // The point of no return: a cancel that came first stops here, and none
    // is taken after it.
    commit()?;
    switching(0);
    boundary::with_closed_owned_game(root, slot, &probe, Ownership::Root, |inside| {
        switch_listed(inside, may, &|| {
            still_listed(pg_list, super::content::authorized).is_ok()
        })
    })
    .map_err(|e| refused_text(root, &e, STARTED_DURING_INSTALL))?
    .map_err(|e| match e {
        SwitchError::GameRunning => STARTED_DURING_INSTALL.to_string(),
        SwitchError::ListChanged => PG_CHANGED_SINCE_VERIFY.to_string(),
        SwitchError::NotAgreed { .. } => PREVIOUS_CHANGED.to_string(),
        SwitchError::Unidentified { .. } => PREVIOUS_UNIDENTIFIED.to_string(),
        other => other.to_string(),
    })?;
    super::content::tree_changed();
    switching(1);
    Ok(record)
}

/// The environment variable that lets an operator build a tree for which
/// PG has not published a file list yet: set to `1` for the launcher
/// process. Such a build is logged at warn level and the tab says it was
/// not checked. Nothing in the tab offers it, and with a list published it
/// changes nothing: the list is always checked.
pub(super) const REFERENCE_BUILD_VAR: &str = "NCP_UT99_REFERENCE_BUILD";

/// Whether [`REFERENCE_BUILD_VAR`] is `1` for this process.
pub(super) fn reference_build() -> bool {
    std::env::var_os(REFERENCE_BUILD_VAR).is_some_and(|v| v == "1")
}

/// What an install, update, switch or repair says when PG has published no
/// file list for the build it would make, or one made for another patch
/// archive.
pub(super) const NO_TREE_LIST: &str =
    "PG hasn't published the file list for this game build yet, so it can't be checked. Try again later.";

/// What the tab adds after a build made without a published file list
/// ([`REFERENCE_BUILD_VAR`]).
pub(super) const REFERENCE_NOTE: &str =
    "This build was made without a published file list to check it against.";

/// PG's file list for the build `tag` / `arch` from the patch archive
/// `patch_sha256`, as the signed manifest names it: downloaded through
/// `fetch` (url, most bytes) and checked ([`tree::verify_list`]). Asked for
/// before anything else of the build is downloaded.
///
/// When the manifest names none, the build is refused ([`NO_TREE_LIST`])
/// without a fetch, unless `reference` ([`reference_build`]), which gives
/// `Ok(None)`. A list made for another build or patch archive is refused
/// the same way, `reference` or not. Errors are the tab's text.
pub(super) async fn tree_list_for<F, Fut>(
    manifest: &Ut99Manifest,
    tag: &str,
    arch: Arch,
    patch_sha256: Sha256Digest,
    reference: bool,
    fetch: F,
) -> Result<Option<TreeList>, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    let Some(entry) = manifest.build_by_tag(tag).and_then(|b| b.tree(arch)) else {
        if reference {
            tracing::warn!(tag, arch = ?arch, "reference build: no published file list to check against");
            return Ok(None);
        }
        tracing::warn!(tag, arch = ?arch, "UT99 build refused: no published file list");
        return Err(NO_TREE_LIST.into());
    };
    let limit = tree::download_limit(entry)
        .map_err(|e| format!("{e}. Nothing was changed. Try again later."))?;
    let bytes = fetch(entry.url.clone(), limit).await.map_err(|e| {
        format!(
            "Couldn't get PG's file list of the game: {}. Nothing was changed.",
            super::metadata_error(e)
        )
    })?;
    let build = ListedBuild {
        tag,
        arch,
        patch_sha256,
    };
    tree::verify_list(entry, &bytes, &build)
        .map(Some)
        .map_err(|e| {
            tracing::warn!(tag, arch = ?arch, error = %e, "UT99 file list refused");
            match e {
                TreeListError::OtherBuild(_) => NO_TREE_LIST.to_string(),
                other => format!("{other}. Nothing was changed. Try again later."),
            }
        })
}

/// Fetch a file list over the network, the request ending after
/// [`super::METADATA_TIMEOUT`].
pub(super) async fn fetch_tree_list(url: String, limit: u64) -> Result<Vec<u8>, ncp_net::NetError> {
    let client = super::metadata_client(super::METADATA_TIMEOUT)?;
    super::log::scope(ncp_net::fetch_bytes(&client, &url, limit)).await
}

/// Refuse the tree just built at `staging`, whose record is `record`, when
/// it differs from PG's `list` (a file missing, one too many, or one with
/// other bytes), naming up to a few files. The tree's record is removed
/// with the refusal, so the tree is never switched in and the next attempt
/// builds anew. No list (a reference build) passes.
fn check_against_list(
    staging: &Path,
    record: &BuildRecord,
    list: Option<&TreeList>,
) -> Result<(), String> {
    let Some(list) = list else {
        return Ok(());
    };
    let found = tree::compare(&record.hashes, list);
    if found.is_empty() {
        tracing::info!(
            files = record.hashes.len(),
            "UT99 built tree matches PG's file list"
        );
        return Ok(());
    }
    tracing::warn!(count = found.len(), first = ?found.first(), "UT99 built tree differs from PG's file list");
    let _ = std::fs::remove_file(staging.join(RECORD_FILE));
    Err(format!(
        "The new game build doesn't match PG's file list ({}), so it wasn't put in place. Nothing was changed. Try again.",
        tree::describe(&found)
    ))
}

/// What [`build_tree`] builds a tree from.
pub(super) struct BuildInputs {
    /// The checked CD image and its digest.
    pub image: PathBuf,
    pub image_sha256: Sha256Digest,
    /// The checked patch archive, its release tag, architecture and digest.
    pub patch: PathBuf,
    pub tag: String,
    pub arch: Arch,
    pub patch_sha256: Sha256Digest,
    /// The boxes that selected the build.
    pub options: BuildOptions,
    /// Space the tree takes ([`tree_estimate`]).
    pub tree_bytes: u64,
    /// PG's file list the tree must match; `None` only for a reference
    /// build ([`reference_build`]).
    pub list: Option<TreeList>,
    /// PG's settings preset to write into it, and its digest.
    pub preset: Option<(PathBuf, Sha256Digest)>,
    /// A first install or a reinstall: nothing of the player's is carried
    /// into it.
    pub fresh: bool,
    /// A reinstall's clean tree ([`BuildRecord::clean_install`]).
    pub clean: bool,
    /// Where the settings in use came from, as the state knows it.
    pub state_preset: Option<Sha256Digest>,
}

/// Build a tree at `staging` in `root` from `inputs`, for
/// [`build_and_switch`]: stage it, check it against PG's file list, write
/// the preset when one is given, and record where its settings come from.
/// Errors are the tab's text; a cancel is "cancelled".
pub(super) fn build_tree(
    app: &AppHandle,
    root: &Path,
    staging: &Path,
    inputs: &BuildInputs,
) -> Result<BuildRecord, String> {
    check_space(
        ncp_host::disk::available_space(root),
        inputs.tree_bytes.saturating_add(HEADROOM),
        "building UT99",
    )?;
    let mut runner = CancellableRunner(ProcessRunner::new());
    let staged = stage(
        &inputs.image,
        &inputs.image_sha256,
        &PatchArchive {
            path: &inputs.patch,
            tag: &inputs.tag,
            arch: inputs.arch,
            sha256: inputs.patch_sha256,
            options: inputs.options,
        },
        staging,
        &mut runner,
        |phase, done, total| emit(app, stage_phase_name(phase), done, total),
    );
    // A cancelled build is left in `game.new`; the next attempt clears it.
    if CANCEL.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let mut record = staged.map_err(|e| {
        format!("couldn't build the game: {e}. Nothing was changed and your downloads are kept. Try again.")
    })?;
    check_against_list(staging, &record, inputs.list.as_ref())?;
    // Before the switch, so a preset that can't be written never leaves a
    // game in place without it: the tree's record is removed with the error,
    // the tree stays unpublished and the next attempt builds anew.
    if let Some((preset_path, preset_sha)) = &inputs.preset {
        emit(app, "preset", 0, 0);
        // Right after the preset lands, before the game ever starts. What
        // can't be read keeps the preset's value; never an error.
        let pc = PcSettings::detect();
        record = apply_to_staged(staging, preset_path, preset_sha, &pc)
            .map_err(|e| {
                format!("couldn't write PG's settings into the new install ({e}). Nothing was installed. Try again.")
            })?
            .0;
    }
    // Where the tree's settings come from, recorded with it.
    let live = BuildRecord::load(&game_dir(root)).ok();
    record.settings_from = Some(new_tree_settings(
        inputs.fresh,
        record.preset,
        live.as_ref(),
        inputs.state_preset,
    ));
    // A reinstall's tree is clean: the switch carries nothing into it, and
    // going back from it carries nothing out (see `ncp_host::ut99::switch`).
    // Recorded in the tree, so it holds across a crash at any point of the
    // switch.
    record.clean_install = inputs.clean;
    record.save(staging).map_err(|e| {
        let _ = std::fs::remove_file(staging.join(RECORD_FILE));
        format!("couldn't prepare the new install ({e}). Nothing was changed. Try again.")
    })?;
    Ok(record)
}

/// Back the settings of the game in use at `root` up for a step that swaps
/// the game folder, for `backup` (`None`: no backup; the game closed and the
/// install the launcher's, `free` the drive's free space), then run `then`,
/// the step's first download or move. A backup that fails is the answer and
/// `then` never runs. A game without any settings file yet gets none. The
/// caller holds the install slot.
pub(super) async fn backed_up_then<T, Fut>(
    state_file: &Path,
    root: &Path,
    backup: Option<ncp_host::ut99::backup::Reason>,
    free: fn(&Path) -> Option<u64>,
    game_running: fn(&Path) -> bool,
    then: impl FnOnce() -> Fut,
) -> Result<(Option<ncp_host::ut99::backup::Taken>, T), String>
where
    Fut: Future<Output = Result<T, String>>,
{
    let taken = match backup {
        Some(reason) => switch_backup(state_file, root, reason, free, game_running)?,
        None => None,
    };
    Ok((taken, then().await?))
}

/// The settings backup of a step that swaps the game folder
/// ([`backed_up_then`]); `None` when the game has no settings file yet.
fn switch_backup(
    state_file: &Path,
    root: &Path,
    reason: ncp_host::ut99::backup::Reason,
    free: fn(&Path) -> Option<u64>,
    game_running: fn(&Path) -> bool,
) -> Result<Option<ncp_host::ut99::backup::Taken>, String> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let limit = || state::backups_limit(state_file);
    let keys = super::backup::session_keys(state_file);
    let plan = ncp_host::ut99::backup::Plan {
        now: chrono::Utc::now(),
        stamp: &stamp,
        limit: &limit,
        free: &free,
        keys: keys.as_ref(),
    };
    let taken = boundary::with_closed_owned_game(
        root,
        &CallerHolds,
        &game_running,
        Ownership::Installed,
        |inside| {
            let held = ncp_host::ut99::backup::read_now(inside)?;
            if held.files.iter().all(|(_, _, bytes)| bytes.is_none()) {
                return Ok(None);
            }
            ncp_host::ut99::backup::capture(inside, reason, &plan, &[]).map(Some)
        },
    )
    .map_err(|e| refused_text(root, &e, SWITCH_GAME_RUNNING))?
    .map_err(|e| e.to_string())?;
    if let Some(t) = &taken {
        tracing::info!(backup = %t.id, pruned = ?t.pruned, "settings backed up before the game folder is swapped");
    }
    Ok(taken)
}

/// Why a step that swaps the game folder backs the settings up: a clean
/// reinstall, or an update to `tag` on `arch`; `None` when `backup` is false.
fn switch_reason(
    backup: bool,
    reinstall: bool,
    tag: &str,
    arch: Arch,
) -> Option<ncp_host::ut99::backup::Reason> {
    use ncp_host::ut99::backup::Reason;
    backup.then(|| {
        if reinstall {
            Reason::CleanReinstall
        } else {
            Reason::Update {
                tag: tag.to_string(),
                arch,
            }
        }
    })
}

/// What a step that swaps the game folder says when the game runs as it
/// starts its backup.
const SWITCH_GAME_RUNNING: &str = "Close Unreal Tournament first. Nothing was changed.";

/// [`ut99_install`], or with `reinstall` [`ut99_reinstall`]; `backup` as
/// they take it.
async fn install(
    app: AppHandle,
    path: Option<String>,
    reinstall: bool,
    backup: bool,
    offer: Ut99Offer,
) -> Result<Ut99Status, Ut99InstallError> {
    let slot = InstallSlot::claim()?;
    let installing = Installing::start();
    let state_file = state::path(&app)?;
    let kept = KeptBefore::count(&state_file);
    let (manifest, state) = fetch_verify(&app).await?;
    let files_only = !reinstall && repair_only(&state, &manifest);
    if !offer_holds(&offer, &manifest, &state, files_only) {
        drop(installing);
        drop(slot);
        return Ok(offer_changed(&state_file, &manifest).await?);
    }
    if files_only {
        let (runtime_note, files_note) = repair(&app, &state_file, &manifest, &slot).await?;
        // Released first: the status reports a running install as "busy".
        drop(installing);
        drop(slot);
        let mut status = current_status(&state_file, None)?;
        status.runtime_note = runtime_note;
        status.files_note = files_note;
        status.files_only = true;
        return Ok(status);
    }
    // The image never changes: one with another digest is not even
    // downloaded, so nothing of it is ever extracted.
    if !image_approved(&manifest.base_game.sha256) {
        return Err(UNKNOWN_IMAGE.into());
    }
    let Settled::Work {
        root,
        first_install,
        state,
    } = settle_root(
        &state_file,
        state,
        path.map(PathBuf::from),
        reinstall,
        game_running_in,
    )?
    else {
        // Released first: the status reports a running install as "busy".
        drop(installing);
        drop(slot);
        let mut status = current_status(&state_file, None)?;
        status.adopted = true;
        return Ok(status);
    };
    // Putting an interrupted switch in order may have changed the build in
    // use or the boxes: what was offered must still be what is done.
    let files_only = !reinstall && repair_only(&state, &manifest);
    if !offer_holds(&offer, &manifest, &state, files_only) {
        drop(installing);
        drop(slot);
        return Ok(offer_changed(&state_file, &manifest).await?);
    }
    // Taken from the same read that selects the build, so the tree records
    // the boxes that actually chose it.
    let options = BuildOptions {
        testing_channel: state.testing_channel,
        prefer_32bit: state.prefer_32bit,
    };
    let allow_64bit = machine_64bit() && !state.prefer_32bit;
    let selected = manifest
        .select_build(state.testing_channel, allow_64bit)
        .ok_or("the current UT99 release has no build this PC can run")?;
    let tag = selected.build.tag.clone();
    let arch = selected.arch;
    tracing::info!(
        kind = if reinstall { "reinstall" } else if first_install { "install" } else { "update or switch" },
        from = ?state.installed_build.as_ref().map(|b| (&b.tag, b.arch)),
        tag = %tag,
        arch = ?arch,
        root = %root.display(),
        "UT99 install starts"
    );
    // A clean reinstall or an update backs the settings of the game in use
    // up first, then PG's file list of the build, before anything is downloaded:
    // without one the tree could not be checked, so it is not built.
    let (taken, list) = backed_up_then(
        &state_file,
        &root,
        switch_reason(backup && !first_install, reinstall, &tag, arch),
        ncp_host::disk::available_space,
        game_running_in,
        || {
            tree_list_for(
                &manifest,
                &tag,
                arch,
                selected.artifact.sha256,
                reference_build(),
                fetch_tree_list,
            )
        },
    )
    .await?;
    let build_note = list.is_none().then(|| REFERENCE_NOTE.to_string());
    let made = make_and_switch(
        &app,
        &state_file,
        &manifest,
        &slot,
        Exact {
            root: &root,
            tag,
            arch,
            patch_sha256: selected.artifact.sha256,
            patch_size: selected.artifact.size_bytes,
            patch_offered: Some(selected.artifact),
            list,
            // The settings preset goes only into a first install and a
            // reinstall. An update, a switch and going back carry the
            // player's own settings over instead.
            preset: selected
                .build
                .preset
                .as_ref()
                .filter(|_| first_install || reinstall),
            options,
            fresh: first_install || reinstall,
            clean: reinstall,
            // Where the settings of the tree in use came from, as far as
            // the state knows: an update's tree records it when the tree's
            // own record can't.
            state_preset: state.preset_applied,
            reinstall,
            agreed: Agreed::Any,
            pg_list: None,
            installer: Installer::Allowed,
            first_install,
            // A clean reinstall is the latest settings step once switched,
            // with its backup or none; an update carries the settings over.
            settings_step: reinstall.then(|| taken.as_ref().map(|t| t.id.clone())),
        },
    )
    .await;
    let made = made?;
    let (downloads, client) = (made.downloads, made.client);

    // The game is installed now. The runtime is a step of its own, checked on
    // the tree just switched in (its files may have been carried over): when
    // it fails or is declined, the tab says so instead of the install
    // failing. A Windows that lacked the runtime already got it before the
    // build, so this mostly puts the files next to the game under Wine.
    let mut runtime_note = None;
    if !CANCEL.load(Ordering::Relaxed) {
        let remedy = runtime_remedy(&game_dir(&root), arch, system_runtime());
        tracing::info!(remedy = ?remedy, "VC runtime check after the install");
        match remedy {
            Remedy::Nothing => {}
            Remedy::Installer => {
                if let Some(redist) = &manifest.vc_redist_amd64 {
                    if let Err(e) =
                        install_vc_runtime(&app, redist, &downloads, &client, no_check()).await
                    {
                        tracing::warn!(error = %e, "VC runtime install failed; the install stands");
                    }
                }
            }
            Remedy::GameFiles => {
                runtime_note =
                    place_runtime_files(&app, &manifest, &downloads, &client, &root, &slot)
                        .await
                        .err()
                        .inspect(|e| tracing::warn!(error = %e, "VC runtime files not placed"));
            }
        }
    }
    // PG's maps and files, the last step of the bar. When they can't all be
    // had, the game just installed stands and the tab says what to click.
    let step = if first_install {
        "Install"
    } else if reinstall {
        "Clean reinstall"
    } else {
        "Update"
    };
    let files_note = after_build_files_note(
        step,
        files_step(
            &app,
            &state_file,
            &root,
            &slot,
            manifest.content.as_ref(),
            step,
        )
        .await,
    );
    // Released first: the status reports a running install as "busy".
    drop(installing);
    drop(slot);
    let mut status = current_status(&state_file, None)?;
    status.runtime_note = runtime_note;
    status.files_note = files_note;
    status.build_note = build_note;
    status.kept_moved = kept.moved(&state_file);
    Ok(status)
}

/// Bring PG's maps and files into the game at `root`
/// ([`super::content::update_files`]), on the tab's progress bar, for an
/// install or Update (`step`, the button's name) that holds the install
/// slot. `Ok` with the sentence for the tab when they are not all in (the
/// game stands either way); `Err` only for the player's cancel.
async fn files_step(
    app: &AppHandle,
    state_file: &Path,
    root: &Path,
    slot: &InstallSlot,
    entry: Option<&Artifact>,
    step: &str,
) -> Result<Option<String>, String> {
    emit(app, "content", 0, 0);
    let app_p = app.clone();
    let (done, moved) = super::content::update_files(
        state_file,
        root,
        slot,
        entry,
        move |p: &ncp_host::ut99::content::Progress| {
            emit(&app_p, "content", p.bytes_done, p.bytes_total);
        },
        || CANCEL.load(Ordering::Relaxed),
    )
    .await;
    files_step_text(step, done, &moved)
}

/// The PG files sentence of `step` once its build is in (`done` from
/// [`files_step`]): the game stands either way, so a stop is a note, and a
/// cancel that put nothing in is a sentence naming the button.
fn after_build_files_note(step: &str, done: Result<Option<String>, String>) -> Option<String> {
    match done {
        Ok(note) => note,
        Err(e) if e == "cancelled" => Some(format!(
            "{step} was cancelled. None of PG's maps and files were put into the game."
        )),
        Err(e) => Some(e),
    }
}

/// The tab's sentence for how the PG files part of `step` ended (`done`),
/// having moved the files of `moved` into the game: `Ok` with what is still
/// missing (`None` when nothing), `Err` only for the player's cancel. Every
/// result that is not complete (a stop, a cancel, a download that failed
/// every try) names what went in, in the words Repair uses. A cancel that
/// moved nothing is the bare "cancelled" the tab looks for.
pub(super) fn files_step_text(
    step: &str,
    done: Result<ncp_host::ut99::content::Totals, String>,
    moved: &ncp_host::ut99::content::Downloaded,
) -> Result<Option<String>, String> {
    let went_in = |stopped| super::content::committed_text(step, stopped, moved);
    match done {
        Ok(totals) => {
            let missing = super::content::after_update(&totals);
            let short = moved.incomplete();
            if missing.is_none() && !short {
                return Ok(None);
            }
            let parts: Vec<String> = went_in(false).into_iter().chain(missing).collect();
            Ok((!parts.is_empty()).then(|| parts.join(" ")))
        }
        Err(e) if e == "cancelled" => {
            let parts = went_in(true);
            if parts.is_empty() {
                Err(e)
            } else {
                Err(std::iter::once(format!("{step} was cancelled."))
                    .chain(parts)
                    .collect::<Vec<_>>()
                    .join(" "))
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "PG files not all in the game");
            Ok(Some(
                std::iter::once(e)
                    .chain(went_in(true))
                    .collect::<Vec<_>>()
                    .join(" "),
            ))
        }
    }
}

/// What an Update that only repairs says while the game runs.
const REPAIR_WHILE_OPEN: &str =
    "Close Unreal Tournament first — Update puts files into the game folder.";

/// What an Update says when the install changed between the check and the
/// click (an interrupted switch was finished meanwhile).
const CHANGED_SINCE_CHECK: &str = "Your install changed. Click Check for updates.";

/// Whether an Update only repairs: the recorded install is one the launcher
/// built (or one it is switching) and its build is the one the manifest
/// selects for this player. Then no tree is built or switched.
fn repair_only(state: &Ut99State, manifest: &Ut99Manifest) -> bool {
    let allow_64bit = machine_64bit() && !state.prefer_32bit;
    let current = manifest
        .select_build(state.testing_channel, allow_64bit)
        .zip(state.installed_build.as_ref())
        .is_some_and(|(sel, build)| sel.artifact.sha256 == build.sha256);
    current
        && state.install_path.as_deref().is_some_and(|root| {
            matches!(
                owner::check(root),
                Ok(Owned::Installed(_) | Owned::Switching)
            )
        })
}

/// An Update whose game build already is the selected one ([`repair_only`]):
/// put back what is missing next to the build, the Visual C++ runtime files
/// where they belong next to the game and PG's maps and files, under the
/// install slot the caller holds, without building or switching any tree.
/// Returns the runtime and files sentences for the tab; `Err` when the
/// Update could not start, or for the player's cancel.
async fn repair(
    app: &AppHandle,
    state_file: &Path,
    manifest: &Ut99Manifest,
    slot: &InstallSlot,
) -> Result<(Option<String>, Option<String>), Ut99InstallError> {
    let (root, record) = installed_root(state_file)?;
    // Finishing an interrupted switch may have put another build in place.
    let state = state::read(state_file)?;
    if !repair_only(&state, manifest) {
        return Err(CHANGED_SINCE_CHECK.into());
    }
    if game_running_in(&root) {
        return Err(REPAIR_WHILE_OPEN.into());
    }
    tracing::info!(tag = %record.tag, arch = ?record.arch, "UT99 update: the build is current, only what is missing is put back");
    let files = || {
        files_step(
            app,
            state_file,
            &root,
            slot,
            manifest.content.as_ref(),
            "Update",
        )
    };
    let game = game_dir(&root);
    let runtime_note = repair_runtime(&game, record.arch, system_runtime(), || async {
        let downloads = root.join(DOWNLOADS);
        make_downloads(&downloads)
            .map_err(|e| format!("couldn't create the UT99 folder {}: {e}", root.display()))?;
        let client =
            super::net_client(ncp_net::ClientConfig::default()).map_err(|e| e.to_string())?;
        place_runtime_files(app, manifest, &downloads, &client, &root, slot).await
    })
    .await?;
    let files_note = files().await;
    with_runtime_note(runtime_note, files_note)
}

/// The answer of an Update that only repairs once its runtime part ended
/// with `runtime_note` and its PG files part with `files`: a stop of the
/// files part (the player's cancel) still says what the runtime part left.
fn with_runtime_note(
    runtime_note: Option<String>,
    files: Result<Option<String>, String>,
) -> Result<(Option<String>, Option<String>), Ut99InstallError> {
    match files {
        Ok(files_note) => Ok((runtime_note, files_note)),
        Err(e) => Err(Ut99InstallError::with_notes(
            e,
            runtime_note.into_iter().collect(),
        )),
    }
}

/// The runtime part of an Update that only repairs: when the game at `game`,
/// a build of `arch`, lacks the runtime files that belong next to it
/// (`system` from [`system_runtime`]), `place` downloads and puts them there
/// ([`place_runtime_files`]). `Ok(None)` when nothing was needed or they
/// went in, `Ok(Some(why))` when they could not be put there, `Err` for the
/// player's cancel. The system-wide installer has a button of its own:
/// Windows asks for permission.
pub(super) async fn repair_runtime<Fut>(
    game: &Path,
    arch: Arch,
    system: Option<RuntimeState>,
    place: impl FnOnce() -> Fut,
) -> Result<Option<String>, String>
where
    Fut: Future<Output = Result<(), String>>,
{
    match runtime_remedy(game, arch, system) {
        Remedy::GameFiles => match place().await {
            Ok(()) => Ok(None),
            Err(e) if e == "cancelled" => Err(e),
            Err(e) => {
                tracing::warn!(error = %e, "VC runtime files not placed");
                Ok(Some(e))
            }
        },
        Remedy::Nothing | Remedy::Installer => Ok(None),
    }
}

/// What Repair says when the installed build's patch is here or on offer
/// but PG's file list of that build no longer is: the rebuilt tree could
/// not be checked, so it is not built.
pub(super) const LIST_GONE: &str = "The game's files can't be repaired: PG no longer publishes the file list for this install's game build, so a rebuild couldn't be checked. Nothing was changed. To get the build on offer, click Check for updates.";

/// What a same-build repair of the installed build `record` is made from,
/// decided before anything is downloaded: the patch archive's size (from
/// the manifest when it still offers that exact archive, else from the
/// copy kept in the downloads folder, `kept_size`) and PG's file list of
/// the build ([`tree_list_for`], fetched through `fetch`). Neither patch:
/// [`PATCH_GONE`]. No list for the build: [`LIST_GONE`], which says the list
/// and not the patch is what is missing.
async fn repair_sources<F, Fut>(
    manifest: &Ut99Manifest,
    record: &BuildRecord,
    kept_size: Option<u64>,
    reference: bool,
    fetch: F,
) -> Result<(u64, Option<TreeList>), String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    let offered = manifest.patch_offered(&record.tag, record.arch, &record.sha256);
    let Some(patch_size) = offered.map(|a| a.size_bytes).or(kept_size) else {
        return Err(PATCH_GONE.into());
    };
    let list = tree_list_for(
        manifest,
        &record.tag,
        record.arch,
        record.sha256,
        reference,
        fetch,
    )
    .await
    .map_err(|e| {
        if e == NO_TREE_LIST {
            LIST_GONE.to_string()
        } else {
            e
        }
    })?;
    Ok((patch_size, list))
}

/// What Repair says when the patch archive the installed build was made
/// from is neither kept in the downloads folder nor offered by the signed
/// manifest: the same build can't be made again, and Repair never moves to
/// another build.
pub(super) const PATCH_GONE: &str = "The game's files can't be repaired: the OldUnreal patch this install was built from is no longer here or on offer, and Repair doesn't switch to another build. Nothing was changed. To get the build on offer, click Check for updates.";

/// Where the patch archive of a build comes from: the one kept in the
/// downloads folder (`cached`, its digest checked: `Ok(None)`), else the
/// exact archive the manifest offers (`offered`). Neither is
/// [`PATCH_GONE`], which only a same-build repair can meet: an install
/// always has the archive it selected.
fn patch_source(cached: bool, offered: Option<&Artifact>) -> Result<Option<&Artifact>, String> {
    if cached {
        return Ok(None);
    }
    offered.map(Some).ok_or_else(|| PATCH_GONE.to_string())
}

/// Which previous build the switch of a [`make_and_switch`] may replace.
enum Agreed {
    /// Whatever is there: the action says it replaces the previous build.
    Any,
    /// Only the one the player was shown and agreed to; `None`: none.
    Only(Option<PreviousBuild>),
}

impl Agreed {
    fn may(&self) -> MayReplace<'_> {
        match self {
            Self::Any => MayReplace::Any,
            Self::Only(agreed) => MayReplace::Only(agreed.as_ref()),
        }
    }
}

/// Whether a [`make_and_switch`] may run Microsoft's runtime installer
/// before a 64-bit build when Windows lacks the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Installer {
    /// The action's own steps say it installs the runtime.
    Allowed,
    /// Only with the player's yes to the question, given with this request.
    Asked(bool),
}

/// What a stop says once the runtime installer ran at the player's request
/// and the build then stopped with the tab's text `error`. Windows has
/// changed. The game's files have not, unless a switch in `root` stopped
/// part-way and left its journal: then the switch's own text says where
/// everything is, and Windows' change is told after it, apart.
/// What a stop after the game was switched in adds once the runtime
/// installer ran at the player's request.
const RUNTIME_INSTALLED_TOO: &str = "Microsoft's Visual C++ runtime was installed in Windows too.";

/// [`after_runtime_installed`] for a stop `e` of the build and switch in
/// `root`; a stop after the switch was made keeps saying so, with the
/// runtime told after it.
fn after_runtime_stop(e: Ut99InstallError, root: &Path) -> Ut99InstallError {
    match e {
        Ut99InstallError::Plain(e) => after_runtime_installed(&e, root).into(),
        Ut99InstallError::Told(mut f) => {
            f.notes.push(RUNTIME_INSTALLED_TOO.to_string());
            Ut99InstallError::Told(f)
        }
    }
}

fn after_runtime_installed(error: &str, root: &Path) -> String {
    let windows = "Microsoft's Visual C++ runtime was installed in Windows";
    if std::fs::symlink_metadata(journal_path(root)).is_ok() {
        return format!("{error} Separately, {windows}.");
    }
    let what = format!("{windows}, but the game's files weren't changed");
    if error == "cancelled" {
        format!("Repair was cancelled. {what}. Click Verify to check again.")
    } else if error == PREVIOUS_CHANGED {
        format!("{what}: the previous build changed meanwhile. Click Verify to check again.")
    } else if error == PG_CHANGED_SINCE_VERIFY {
        format!(
            "{what}: PG's list of maps and files changed meanwhile. Click Verify to check again."
        )
    } else {
        format!("{error} {what}. Click Verify to check again.")
    }
}

/// Whether Microsoft's installer runs before a build of `arch`, with
/// `system` from [`system_runtime`]: only a 64-bit build on a Windows
/// without a usable runtime needs it (the 32-bit build never does).
/// Refused with [`RUNTIME_NOT_AGREED`], before anything is downloaded,
/// when it is needed and the player did not agree to it.
fn installer_first(
    arch: Arch,
    system: Option<RuntimeState>,
    installer: Installer,
) -> Result<bool, String> {
    if arch != Arch::WindowsAmd64 || !vcruntime::needed_before_build(system) {
        return Ok(false);
    }
    match installer {
        Installer::Allowed | Installer::Asked(true) => Ok(true),
        Installer::Asked(false) => Err(RUNTIME_NOT_AGREED.into()),
    }
}

/// What a Repair says when Windows needs the runtime it was not agreed to
/// install; Repair asks the question again.
pub(super) const RUNTIME_NOT_AGREED: &str =
    "Repair has to install Microsoft's Visual C++ runtime first. Click Repair again to be asked.";

/// A check made right before Microsoft's installer process starts, with
/// nothing awaited between it and the start.
type BeforeStart = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// The check that the previous build the switch may replace is still the
/// one `agreed` in `root`, and that PG's list a Repair checked PG's files
/// against (`pg_list`) is still the session's ([`still_listed`] with
/// `authorized`), so Windows is never changed for a Repair the player would
/// be asked about again or that could not finish: [`PREVIOUS_CHANGED`] or
/// [`PG_CHANGED_SINCE_VERIFY`] when it is not.
fn still_agreed(
    root: &Path,
    agreed: &Agreed,
    pg_list: Option<Sha256Digest>,
    authorized: fn(&Sha256Digest) -> bool,
) -> BeforeStart {
    let previous = match agreed {
        Agreed::Any => None,
        Agreed::Only(agreed) => Some((root.to_path_buf(), agreed.clone())),
    };
    Box::new(move || {
        still_listed(pg_list, authorized)?;
        match previous {
            Some((root, agreed)) => match unagreed_previous(&root, agreed.as_ref())? {
                Some(_) => Err(PREVIOUS_CHANGED.into()),
                None => Ok(()),
            },
            None => Ok(()),
        }
    })
}

/// Whether PG's list with the digest `pg_list` (`None`: no PG work was
/// asked for) is still the one the newest verified manifest of the session
/// names, as `authorized` answers from what is known: a newer manifest that
/// names the same list is fine, another list or none is
/// [`PG_CHANGED_SINCE_VERIFY`].
fn still_listed(
    pg_list: Option<Sha256Digest>,
    authorized: fn(&Sha256Digest) -> bool,
) -> Result<(), String> {
    match pg_list {
        Some(digest) if !authorized(&digest) => Err(PG_CHANGED_SINCE_VERIFY.into()),
        _ => Ok(()),
    }
}

/// `build`, then [`still_listed`]: a tree built while PG's list changed is
/// not switched in, and waits in `game.new` like any build that stopped.
fn built_then_listed(
    build: impl FnOnce(&Path) -> Result<BuildRecord, String>,
    pg_list: Option<Sha256Digest>,
    authorized: fn(&Sha256Digest) -> bool,
) -> impl FnOnce(&Path) -> Result<BuildRecord, String> {
    move |staging: &Path| {
        let record = build(staging)?;
        still_listed(pg_list, authorized)?;
        Ok(record)
    }
}

/// No check before the installer starts.
fn no_check() -> BeforeStart {
    Box::new(|| Ok(()))
}

/// Prepare the installer (`prepare`: its download and checks), then on a
/// blocking thread run `before` and, at once after it, `run`, the process.
/// The outer error: the installer was not started (nothing in Windows
/// changed); the inner one is the run's.
async fn start_installer<T: Send + 'static>(
    prepare: impl Future<Output = Result<(), String>>,
    before: BeforeStart,
    run: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<Result<T, String>, String> {
    prepare.await?;
    tauri::async_runtime::spawn_blocking(move || before().map(|()| run()))
        .await
        .map_err(|e| format!("the runtime install step failed to run: {e}"))?
}

/// One exact build to make in `root` and switch in, as its entry point
/// decided it: [`install`] for a first install, an update or a Clean
/// reinstall, [`repair_game`] for the installed build made again.
struct Exact<'a> {
    root: &'a Path,
    tag: String,
    arch: Arch,
    /// The patch archive's digest and size.
    patch_sha256: Sha256Digest,
    patch_size: u64,
    /// That exact archive as the manifest offers it, downloaded when no
    /// checked copy is kept; `None`: only a kept copy will do.
    patch_offered: Option<&'a Artifact>,
    /// PG's file list the tree must match; `None` only for a reference
    /// build.
    list: Option<TreeList>,
    /// PG's settings preset to write into the tree.
    preset: Option<&'a Artifact>,
    /// The boxes that selected the build.
    options: BuildOptions,
    /// Nothing of the player's is carried in (a first install or a
    /// reinstall), and a reinstall's clean tree ([`BuildInputs`]).
    fresh: bool,
    clean: bool,
    /// Where the settings in use came from, as the state knows it.
    state_preset: Option<Sha256Digest>,
    /// A Clean reinstall, for the wording of a previous build refused.
    reinstall: bool,
    agreed: Agreed,
    /// The digest of PG's list a Repair checked PG's files against, when
    /// PG's files are repaired with the game's: still the session's list
    /// right before Microsoft's installer starts and before the switch, or
    /// neither happens. `None` otherwise.
    pg_list: Option<Sha256Digest>,
    /// Whether Microsoft's runtime installer may run before the build.
    installer: Installer,
    /// No game in the root yet: one started from another folder holds none
    /// of the files the switch moves.
    first_install: bool,
    /// A clean reinstall: the settings step it is once switched, with the
    /// backup it took (`Some(None)`: none). `None` otherwise.
    settings_step: Option<Option<String>>,
}

/// Why Install, Update, Clean reinstall or Repair stopped: a sentence for
/// the tab ("cancelled" for the player's cancel), sent as that string
/// alone; or, when there is more to say, an object: `switched`, the game
/// was changed but the launcher couldn't record it; `notes`, sentences
/// about files that stayed or where they are.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(untagged))]
pub enum Ut99InstallError {
    /// A sentence alone.
    Plain(String),
    /// A sentence with what the tab adds to it.
    Told(InstallFailure),
}

/// [`Ut99InstallError::Told`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct InstallFailure {
    /// The sentence, or "cancelled".
    pub message: String,
    /// The player cancelled.
    pub cancelled: bool,
    /// The game was switched, but the launcher couldn't record it.
    pub switched: bool,
    /// Sentences about files that stayed, or where they are.
    pub notes: Vec<String>,
}

impl Ut99InstallError {
    /// The sentence.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Plain(m) => m,
            Self::Told(f) => &f.message,
        }
    }

    /// The game was switched in, then `error` stopped the step.
    fn switched(error: String, notes: Vec<String>) -> Self {
        Self::Told(InstallFailure {
            message: error,
            cancelled: false,
            switched: true,
            notes,
        })
    }

    /// `error`, with `notes` after it ("cancelled" read as the cancel).
    fn with_notes(error: String, notes: Vec<String>) -> Self {
        if notes.is_empty() {
            return Self::Plain(error);
        }
        Self::Told(InstallFailure {
            cancelled: error == "cancelled",
            message: error,
            switched: false,
            notes,
        })
    }
}

impl Serialize for Ut99InstallError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Plain(m) => serializer.serialize_str(m),
            Self::Told(f) => f.serialize(serializer),
        }
    }
}

impl From<String> for Ut99InstallError {
    fn from(error: String) -> Self {
        Self::Plain(error)
    }
}

impl From<&str> for Ut99InstallError {
    fn from(error: &str) -> Self {
        Self::Plain(error.to_string())
    }
}

impl PartialEq<&str> for Ut99InstallError {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Self::Plain(m) if m == other)
    }
}

impl PartialEq<String> for Ut99InstallError {
    fn eq(&self, other: &String) -> bool {
        *self == other.as_str()
    }
}

impl std::fmt::Display for Ut99InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// What [`make_and_switch`] leaves for the steps after the switch.
struct Made {
    downloads: PathBuf,
    client: ncp_net::Client,
}

/// Everything after the build is chosen, the same for every entry point:
/// the runtime installer a 64-bit build needs before it is built (decided
/// before anything is downloaded), the downloads (each reused when its kept
/// copy checks out), the space check, the build and switch on a thread of
/// its own ([`build_and_switch`]), the state and pruning the downloads.
/// The caller holds the install slot and an [`Installing`] mark. Errors are
/// the tab's text; "cancelled" for a cancel.
async fn make_and_switch(
    app: &AppHandle,
    state_file: &Path,
    manifest: &Ut99Manifest,
    slot: &InstallSlot,
    exact: Exact<'_>,
) -> Result<Made, Ut99InstallError> {
    let root = exact.root.to_path_buf();
    let downloads = root.join(DOWNLOADS);
    // Building a 64-bit tree runs its `UCC.exe`, which loads Microsoft's
    // runtime, so a Windows without it gets the installer before the build,
    // when the entry point may run it ([`installer_first`]). An installer
    // that can't be had stops before the image is fetched.
    let runtime_first = if installer_first(exact.arch, system_runtime(), exact.installer)? {
        Some(installer_before_build(manifest)?)
    } else {
        None
    };
    make_downloads(&downloads)
        .map_err(|e| format!("couldn't create the UT99 folder {}: {e}", root.display()))?;

    let base = &manifest.base_game;
    let image = Download {
        sha256: base.sha256,
        size: base.size_bytes,
        path: downloads.join(image_file_name(&base.sha256)),
        download_phase: "download_image",
        verify_phase: "verify_image",
    };
    let patch_name = patch_file_name(&exact.tag, exact.arch, &exact.patch_sha256);
    let patch = Download {
        sha256: exact.patch_sha256,
        size: exact.patch_size,
        path: downloads.join(&patch_name),
        download_phase: "download_patch",
        verify_phase: "verify_patch",
    };
    let preset = exact.preset.map(|p| Download {
        sha256: p.sha256,
        size: p.size_bytes,
        path: downloads.join(preset_file_name(&p.sha256)),
        download_phase: "download_preset",
        verify_phase: "verify_preset",
    });

    let image_ok = image.kept_is_good(app).await?;
    let patch_ok = patch.kept_is_good(app).await?;
    let fetch_patch = patch_source(patch_ok, exact.patch_offered)?;
    let preset_ok = match &preset {
        Some(preset) => preset.kept_is_good(app).await?,
        None => true,
    };
    let tree = tree_estimate(image.size, patch.size);
    check_space_before_download(
        ncp_host::disk::available_space(&downloads),
        reclaimable(&root),
        (if image_ok { 0 } else { image.left() })
            .saturating_add(if patch_ok { 0 } else { patch.left() })
            .saturating_add(
                preset
                    .as_ref()
                    .filter(|_| !preset_ok)
                    .map_or(0, Download::left),
            )
            .saturating_add(runtime_first.map_or(0, |redist| redist.size_bytes)),
        tree,
    )?;

    let client = super::net_client(ncp_net::ClientConfig::default()).map_err(|e| e.to_string())?;
    if !image_ok {
        let app = app.clone();
        image
            .fetch_from_mirrors(&base.urls, &client, move |phase, d, t| {
                emit(&app, phase, d, t);
            })
            .await?;
    }
    if let Some(artifact) = fetch_patch {
        patch.fetch(&artifact.url, app, &client).await?;
    }
    if let (Some(preset), Some(artifact)) = (&preset, exact.preset) {
        if !preset_ok {
            preset.fetch(&artifact.url, app, &client).await?;
        }
    }
    if CANCEL.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    // PG's list a Repair checked against changed or was withdrawn while the
    // downloads ran: nothing is built.
    still_listed(exact.pg_list, super::content::authorized)?;
    if let Some(redist) = runtime_first {
        runtime_before_build(
            app,
            redist,
            &downloads,
            &client,
            still_agreed(
                &root,
                &exact.agreed,
                exact.pg_list,
                super::content::authorized,
            ),
        )
        .await?;
    }
    // Windows changed at the player's request: a later stop says so.
    let installed_on_request = runtime_first.is_some() && exact.installer == Installer::Asked(true);

    // The build switched to, and whether the player's files are carried into
    // it: what is owed to them is noted right before the switch.
    let to = ncp_host::ut99::backup::Build {
        tag: exact.tag.clone(),
        arch: exact.arch,
    };
    let fresh = exact.fresh;
    let owe_file = state_file.to_path_buf();
    let inputs = BuildInputs {
        image: image.path.clone(),
        image_sha256: image.sha256,
        patch: patch.path.clone(),
        tag: exact.tag,
        arch: exact.arch,
        patch_sha256: exact.patch_sha256,
        options: exact.options,
        tree_bytes: tree,
        list: exact.list,
        preset: preset.as_ref().map(|p| (p.path.clone(), p.sha256)),
        fresh: exact.fresh,
        clean: exact.clean,
        state_preset: exact.state_preset,
    };
    let (reinstall, first_install, agreed) = (exact.reinstall, exact.first_install, exact.agreed);
    let settings_step = exact.settings_step;
    let pg_list = exact.pg_list;
    let app_bg = app.clone();
    let root_bg = root.clone();
    let record = on_worker(slot, move |held| {
        let root = root_bg;
        let open = || !first_install && game_running_in(&root);
        let carry = Carry {
            state_file: &owe_file,
            fresh,
            to,
            list_for: &super::fill::session_list,
            settings_step,
        };
        switch_and_settle(
            &carry,
            &root,
            reinstall,
            agreed.may(),
            pg_list,
            held,
            open,
            built_then_listed(
                |staging| build_tree(&app_bg, &root, staging, &inputs),
                pg_list,
                super::content::authorized,
            ),
            |done| emit(&app_bg, "switch", done, 1),
        )
    })
    .await
    .map_err(|e| Ut99InstallError::from(format!("the build step failed to run: {e}")))
    .and_then(|built| built)
    .map_err(|e| {
        if installed_on_request {
            after_runtime_stop(e, &root)
        } else {
            e
        }
    })?;

    tracing::info!(tag = %record.tag, arch = ?record.arch, preset = record.preset.is_some(), settings_from = ?record.settings_from, "UT99 build switched in");
    prune_downloads(&root, &downloads, patch_name);
    Ok(Made { downloads, client })
}

/// Run `work` on a blocking thread with its own handle of the install slot
/// `slot` ([`InstallSlot::share`]): the slot stays held until `work`
/// returns, even when the command that claimed it is gone.
fn on_worker<T: Send + 'static>(
    slot: &InstallSlot,
    work: impl FnOnce(&dyn SlotHeld) -> T + Send + 'static,
) -> tauri::async_runtime::JoinHandle<T> {
    let held = slot.share();
    tauri::async_runtime::spawn_blocking(move || work(&held))
}

/// What a Repair of the game's files did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum GameRepair {
    /// The build was made again and switched in; the tab's sentence for a
    /// reference build.
    Done(Option<String>),
    /// Nothing was changed: the player has to answer these first.
    Ask(RepairQuestions),
}

/// The questions a Repair of the game's files needs answered before it
/// changes anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct RepairQuestions {
    /// The previous build the switch would replace, not agreed to.
    pub previous: Option<Box<PreviousBuild>>,
    /// Microsoft's Visual C++ runtime has to be installed first, not agreed
    /// to.
    pub runtime: bool,
}

/// The questions for a Repair of a build of `arch`, from one look at the
/// install: Windows' runtime as `system` holds it now (the files next to
/// the game don't count: the build runs from a fresh folder without them),
/// with `runtime_agreed`, and the previous build not agreed to (`unagreed`).
/// `None` when there is nothing to ask.
pub(super) fn repair_questions(
    arch: Arch,
    system: Option<RuntimeState>,
    runtime_agreed: bool,
    unagreed: Option<PreviousBuild>,
) -> Option<RepairQuestions> {
    let runtime =
        !runtime_agreed && installer_first(arch, system, Installer::Asked(false)).is_err();
    (runtime || unagreed.is_some()).then(|| RepairQuestions {
        previous: unagreed.map(Box::new),
        runtime,
    })
}

/// Where a Repair of the game's files starts, before the manifest's
/// sources or anything else is looked at: the installed game ([`installed_root`],
/// which finishes an interrupted switch first) and its record, and the
/// previous build its switch would replace without the player's agreement
/// (`agreed`), if any. A previous build the launcher did not make stops it
/// here, as it stops an Update before its downloads.
fn repair_start(
    state_file: &Path,
    agreed: Option<&PreviousBuild>,
) -> Result<(PathBuf, BuildRecord, Option<PreviousBuild>), String> {
    let (root, record) = installed_root(state_file)?;
    let unagreed = unagreed_previous(&root, agreed)?;
    Ok((root, record, unagreed))
}

/// How a Repair of the game's files begins ([`repair_begin`]).
pub(super) enum RepairBegun {
    /// Nothing was done: the player has to answer these first.
    Ask(RepairQuestions),
    /// Every answer is in, the settings backed up when asked: the installed
    /// game and its record, and the backup this Repair has.
    Go {
        root: PathBuf,
        record: Box<BuildRecord>,
        taken: Option<RepairTaken>,
    },
}

/// The settings backup a Repair took, and the older backups deleted after
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RepairTaken {
    /// The install root.
    pub root: PathBuf,
    /// The backup's folder name.
    pub backup: String,
    /// Older backups deleted after it.
    pub pruned: Vec<String>,
}

/// The backup of a Repair that stopped to ask again: the renewed Repair of
/// the same install, sent with that backup's name as the question showed it,
/// uses it instead of taking another, while the settings files still hold
/// what it holds. Any other Repair of the install drops it when it starts.
static REPAIR_TAKEN: std::sync::Mutex<Option<RepairTaken>> = std::sync::Mutex::new(None);

/// What the Repair of `root` that stopped to ask again already did: the
/// backup it took and the older backups deleted after it; `None` when it
/// took none, or that backup is no longer there.
pub(super) fn repair_taken(root: &Path) -> Option<RepairTaken> {
    REPAIR_TAKEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .filter(|t| t.root == root)
        .filter(|t| {
            ncp_host::ut99::backup::list(root)
                .is_ok_and(|list| list.iter().any(|b| b.id == t.backup))
        })
}

/// Note what the Repair that stops to ask again took (`None`: nothing).
fn note_repair_taken(taken: Option<RepairTaken>) {
    *REPAIR_TAKEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = taken;
}

/// The record of the Repair that stopped to ask again, taken out: returned
/// only when this request, for `root`, continues that question, `shown`
/// being the backup the question named. Anything else is dropped.
fn continued_repair(root: &Path, shown: Option<&str>) -> Option<RepairTaken> {
    REPAIR_TAKEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .filter(|t| t.root == root && shown == Some(t.backup.as_str()))
}

/// The settings files of the game at `root` hold exactly what the backup
/// `id` holds: each file there with the same bytes, each one it lacks
/// absent. Anything that can't be read: no.
fn backup_holds_now(root: &Path, id: &str, game_running: fn(&Path) -> bool) -> bool {
    let Some(kept) = ncp_host::ut99::backup::list(root)
        .ok()
        .and_then(|list| list.into_iter().find(|b| b.id == id))
    else {
        return false;
    };
    let copies = ncp_host::ut99::backup::backups_dir(root)
        .join(id)
        .join("System");
    let now = boundary::with_closed_owned_game(
        root,
        &CallerHolds,
        &game_running,
        Ownership::Installed,
        ncp_host::ut99::backup::read_now,
    );
    let Ok(Ok(held)) = now else {
        return false;
    };
    held.files.iter().all(|(file, _, bytes)| {
        let entry = kept.meta.files.iter().find(|e| e.name == file.name());
        match (bytes, entry) {
            (None, None) => true,
            (None, Some(e)) => !e.present,
            (Some(bytes), Some(e)) if e.present => {
                std::fs::read(copies.join(file.name())).is_ok_and(|copy| &copy == bytes)
            }
            (Some(_), _) => false,
        }
    })
}

/// The start of a Repair of the game's files ([`repair_start`]): with a
/// question still open nothing is done; once every answer is in, the
/// settings of the game in use are backed up when `backup`, before anything
/// is downloaded or installed. A Repair that continues a question asked
/// after it had taken a backup (`shown`, the backup the question named)
/// uses that backup while the settings files still hold what it holds; any
/// other Repair drops it. `system` is the runtime as Windows has it.
#[allow(clippy::too_many_arguments)]
fn repair_begin(
    state_file: &Path,
    agreed: Option<&PreviousBuild>,
    runtime_agreed: bool,
    system: Option<RuntimeState>,
    backup: bool,
    shown: Option<&str>,
    free: fn(&Path) -> Option<u64>,
    game_running: fn(&Path) -> bool,
) -> Result<RepairBegun, String> {
    let (root, record, unagreed) = repair_start(state_file, agreed)?;
    let earlier = continued_repair(&root, shown);
    if let Some(questions) = repair_questions(record.arch, system, runtime_agreed, unagreed) {
        // Still the same question's continuation: what it took stays told.
        note_repair_taken(earlier);
        return Ok(RepairBegun::Ask(questions));
    }
    let taken = if backup {
        match earlier.filter(|t| backup_holds_now(&root, &t.backup, game_running)) {
            Some(earlier) => {
                tracing::info!(backup = %earlier.backup, "the repair uses the backup it took before it asked again");
                Some(earlier)
            }
            None => switch_backup(
                state_file,
                &root,
                ncp_host::ut99::backup::Reason::RepairGame,
                free,
                game_running,
            )?
            .map(|t| RepairTaken {
                root: root.clone(),
                backup: t.id,
                pruned: t.pruned,
            }),
        }
    } else {
        None
    };
    Ok(RepairBegun::Go {
        root,
        record: Box::new(record),
        taken,
    })
}

/// Rebuild the installed build exactly as it was made (same release tag,
/// architecture and patch archive digest, from its record) and switch it in
/// as an update is switched in ([`make_and_switch`]): the player's settings
/// and own files are carried over, and the tree in use with the damaged
/// files is kept as the previous build. The caller holds the install slot
/// and an [`Installing`] mark, so a cancel stops it until the switch.
///
/// The previous build that switch replaces must be `agreed`, the one the
/// player was shown and agreed to replace: asked before anything is
/// downloaded and again by the switch itself. A 64-bit build on a Windows
/// without a usable runtime needs Microsoft's installer before the build,
/// which runs only with `runtime_agreed`, the player's yes given with this
/// request, and only while the agreed previous build is still there.
/// Both are decided together before anything is downloaded
/// ([`repair_questions`]); when either is missing nothing is changed and
/// the answer holds the questions. When PG's files are repaired with the
/// game's, `pg_list` is the digest of PG's list Verify checked them against:
/// another list or none in the session stops it before Microsoft's
/// installer starts and before the switch.
///
/// The patch is the one kept in the downloads folder, else downloaded from
/// the manifest when it still offers that exact archive; else nothing is
/// changed ([`PATCH_GONE`]). PG's file list of the build is required as for
/// an install ([`tree_list_for`]). Errors are the tab's text; "cancelled"
/// for a cancel.
pub(super) async fn repair_game(
    app: &AppHandle,
    state_file: &Path,
    manifest: &Ut99Manifest,
    slot: &InstallSlot,
    consent: super::verify::Consent<'_>,
    pg_list: Option<Sha256Digest>,
) -> Result<GameRepair, Ut99InstallError> {
    let (agreed, runtime_agreed) = (consent.previous, consent.runtime);
    if !image_approved(&manifest.base_game.sha256) {
        return Err(UNKNOWN_IMAGE.into());
    }
    let (root, record, taken) = match repair_begin(
        state_file,
        agreed,
        runtime_agreed,
        system_runtime(),
        consent.backup,
        consent.shown,
        ncp_host::disk::available_space,
        game_running_in,
    )? {
        RepairBegun::Ask(questions) => return Ok(GameRepair::Ask(questions)),
        RepairBegun::Go {
            root,
            record,
            taken,
        } => (root, *record, taken),
    };
    let state = state::read(state_file)?;
    let kept_size = std::fs::metadata(root.join(DOWNLOADS).join(patch_file_name(
        &record.tag,
        record.arch,
        &record.sha256,
    )))
    .ok()
    .filter(std::fs::Metadata::is_file)
    .map(|m| m.len());
    let (patch_size, list) = repair_sources(
        manifest,
        &record,
        kept_size,
        reference_build(),
        fetch_tree_list,
    )
    .await?;
    let build_note = list.is_none().then(|| REFERENCE_NOTE.to_string());
    tracing::info!(tag = %record.tag, arch = ?record.arch, "UT99 repair: the installed build is made again");
    let recordings = recordings_in(&game_dir(&root));
    let made = make_and_switch(
        app,
        state_file,
        manifest,
        slot,
        Exact {
            root: &root,
            tag: record.tag.clone(),
            arch: record.arch,
            patch_sha256: record.sha256,
            patch_size,
            patch_offered: manifest.patch_offered(&record.tag, record.arch, &record.sha256),
            list,
            preset: None,
            options: record.options.unwrap_or(BuildOptions {
                testing_channel: state.testing_channel,
                prefer_32bit: state.prefer_32bit,
            }),
            fresh: false,
            clean: false,
            state_preset: state.preset_applied,
            reinstall: false,
            agreed: Agreed::Only(agreed.cloned()),
            pg_list,
            installer: Installer::Asked(runtime_agreed),
            first_install: false,
            settings_step: None,
        },
    )
    .await;
    match made {
        Ok(_) => Ok(GameRepair::Done(build_note)),
        // Something a question is about changed meanwhile, before anything
        // outside the downloads folder did: the tab asks again, and what
        // this Repair already took is kept for the renewed one.
        Err(e) if e == PREVIOUS_CHANGED || e == RUNTIME_NOT_AGREED => {
            let questions = repair_questions(
                record.arch,
                system_runtime(),
                runtime_agreed,
                unagreed_previous(&root, agreed)?,
            );
            match questions {
                Some(q) => {
                    note_repair_taken(taken);
                    Ok(GameRepair::Ask(q))
                }
                None => Err(e),
            }
        }
        // The swap stopped, but a backup or a move of the previous build's
        // demos and screenshots may have come first: those are told.
        Err(e) => Err(repair_stopped(
            e,
            taken.as_ref(),
            recordings_in(&game_dir(&root)) > recordings,
        )),
    }
}

/// What a Repair says when its game step stopped with `e`. When PG's list
/// changed before the game build was switched in, the build wasn't
/// switched, and what it did before that is told: the settings backup it
/// took and the old backups deleted after it (`taken`), and whether the
/// previous build's demos and screenshots moved into the game (`moved`).
pub(super) fn repair_stopped(
    e: Ut99InstallError,
    taken: Option<&RepairTaken>,
    moved: bool,
) -> Ut99InstallError {
    if e != PG_CHANGED_SINCE_VERIFY {
        return e;
    }
    let mut notes = Vec::new();
    if let Some(t) = taken {
        notes.push(REPAIR_BACKUP_MADE.to_string());
        match t.pruned.len() {
            0 => {}
            1 => notes.push(
                "To keep the number of backups you chose, the launcher deleted 1 old backup."
                    .to_string(),
            ),
            n => notes.push(format!(
                "To keep the number of backups you chose, the launcher deleted {n} old backups."
            )),
        }
    }
    if moved {
        notes.push(RECORDINGS_MOVED.to_string());
    }
    Ut99InstallError::Told(InstallFailure {
        message: PG_CHANGED_BUILD_NOT_SWITCHED.to_string(),
        cancelled: false,
        switched: false,
        notes,
    })
}

/// What a Repair says when PG's list changed before the game build it made
/// was switched in.
const PG_CHANGED_BUILD_NOT_SWITCHED: &str =
    "PG's list of maps and files changed since Verify, so the game build wasn't switched. Click Verify again.";

/// What a Repair that stopped says about the settings backup it took.
const REPAIR_BACKUP_MADE: &str = "A settings backup was made first; it is in Profiles & backups.";

/// What a Repair that stopped says when the previous build's demos and
/// screenshots moved into the game.
const RECORDINGS_MOVED: &str =
    "The previous build's demos and screenshots are in the game now. Click Open folder to find them.";

/// How many files the game at `game` has in its demos and screenshots
/// folders (names compared without regard to ASCII case); what can't be
/// read counts as none.
fn recordings_in(game: &Path) -> usize {
    fn named(dir: &Path, name: &str) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect()
    }
    fn files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => files(&e.path()),
                Ok(t) if t.is_file() => 1,
                _ => 0,
            })
            .sum()
    }
    let demos = named(game, "Demos");
    let shots = named(game, "System")
        .iter()
        .flat_map(|s| named(s, "Screenshots"))
        .collect::<Vec<_>>();
    demos.iter().chain(&shots).map(|d| files(d)).sum()
}

/// Clear the way for a new build at `game.new` in `root` and note that the
/// launcher starts one there. An earlier build is deleted only when the
/// launcher built it ([`discard_staged`]), never where it stands, and never
/// with a demo or screenshot still in it; the same for a tree left waiting
/// to be deleted. A folder of someone else's under either name stops the
/// install with a message naming it, left as it is. From the note on, a
/// build that stops part-way is still known as the launcher's. `slot` is
/// the install slot the caller holds.
fn clear_for_staging(
    root: &Path,
    slot: &dyn SlotHeld,
    probe: &dyn GameProbe,
) -> Result<(), String> {
    boundary::with_closed_owned_game(root, slot, probe, Ownership::Root, discard_staged)
        .map_err(|e| refused_text(root, &e, STARTED_DURING_INSTALL))?
        .map_err(|e| match e {
            SwitchError::Refused { .. } => e.to_string(),
            SwitchError::GameRunning => STARTED_DURING_INSTALL.to_string(),
            other => format!("couldn't clear the previous unfinished build: {other}"),
        })?;
    begin_staging(root)
        .map_err(|e| format!("couldn't prepare the new build ({e}). Nothing was changed."))
}

/// File name the Visual C++ runtime installer is downloaded under.
fn vc_redist_file_name(sha256: &Sha256Digest) -> String {
    format!("VC_redist.x64-{}.exe", &sha256.to_string()[..12])
}

/// Download Microsoft's Visual C++ runtime installer `redist` into
/// `downloads` (resumable, cancellable, verified like the patch), run it
/// silently and delete it again. Refused, before anything is downloaded, when
/// its digest is not one this launcher was built to trust. `before_start`
/// runs right before the installer process starts ([`start_installer`]).
async fn install_vc_runtime(
    app: &AppHandle,
    redist: &Artifact,
    downloads: &Path,
    client: &ncp_net::Client,
    before_start: BeforeStart,
) -> Result<vcruntime::Installed, String> {
    if !ncp_host::ut99::vcruntime::approved(&redist.sha256) {
        return Err(
            "this launcher doesn't know the Visual C++ runtime installer on offer — update the launcher"
                .into(),
        );
    }
    let file = Download {
        sha256: redist.sha256,
        size: redist.size_bytes,
        path: downloads.join(vc_redist_file_name(&redist.sha256)),
        download_phase: "runtime",
        verify_phase: "runtime",
    };
    // Nothing is read or run through a link at the installer's name.
    installer_not_linked(&file.path)?;
    let prepare = async {
        if !file.kept_is_good(app).await? {
            file.fetch(&redist.url, app, client).await?;
        }
        // A cancel is honoured up to here; a running installer is never
        // stopped half-way.
        if CANCEL.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        // No total: the installer reports no progress of its own.
        emit(app, "runtime", 0, 0);
        tracing::info!("VC runtime installer starts");
        Ok(())
    };
    let exe = file.path.clone();
    let sha256 = redist.sha256;
    let ran = start_installer(prepare, before_start, move || {
        run_checked_installer(&exe, &sha256, run_vc_installer)
    })
    .await?;
    // Only needed once; should the runtime go missing again, it is fetched again.
    remove_download(&file.path);
    let code = ran?;
    // An accepted exit code is judged by the system folder looked at again.
    let outcome = vcruntime::after_install(code, system_runtime()).map_err(|e| e.to_string());
    tracing::info!(exit_code = ?code, outcome = ?outcome, "VC runtime installer finished");
    outcome
}

/// What the tab says when the runtime installer's name in the downloads
/// folder is a link.
const INSTALLER_LINKED: &str = "The Visual C++ runtime installer in the downloads folder of your UT99 folder is a link to a file somewhere else, so it wasn't run. Delete the link, then try again.";

/// Refuse the runtime installer at `path` when that name is a link or
/// junction, looked at without following it: nothing is read or run
/// through one.
fn installer_not_linked(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(INSTALLER_LINKED.into()),
        _ => Ok(()),
    }
}

/// Run the runtime installer at `exe` with `run`, only when it is the file
/// itself, not a link, and its bytes are `sha256`: checked through a handle
/// opened without following a link ([`verified::open_no_follow`]) that
/// stays open until `run` returns. A program can only be started by its
/// path; on Windows that handle lets no one write, rename or delete the
/// file meanwhile, so what runs is what was checked. Elsewhere the installer
/// does not run at all.
fn run_checked_installer(
    exe: &Path,
    sha256: &Sha256Digest,
    run: impl FnOnce(&Path) -> Result<Option<i32>, String>,
) -> Result<Option<i32>, String> {
    installer_not_linked(exe)?;
    let _held = verified::open_no_follow(exe, sha256)
        .map_err(|e| {
            if installer_not_linked(exe).is_err() {
                INSTALLER_LINKED.to_string()
            } else {
                format!("couldn't read the Visual C++ runtime installer: {e}")
            }
        })?
        .map_err(|_| {
            "the Visual C++ runtime installer changed after it was checked — try again".to_string()
        })?;
    run(exe)
}

/// What an install says when the manifest names a CD image other than
/// [`ncp_host::ut99::stage::APPROVED_IMAGE`].
const UNKNOWN_IMAGE: &str =
    "The game image on offer isn't the one this launcher knows. Update the launcher and try again.";

/// What an install says when a 64-bit build needs the runtime before it is
/// built and the manifest offers no installer for it.
const NO_INSTALLER_BEFORE_BUILD: &str = "The 64-bit game needs Microsoft's Visual C++ runtime, and the launcher can't offer it right now. Try again later, or tick the 32-bit box, which doesn't need it.";

/// What an install says when the runtime's installer ran but the runtime is
/// still not on this PC.
const RUNTIME_STILL_MISSING: &str = "Microsoft's Visual C++ runtime installer finished, but the runtime still isn't on this PC. Restart Windows and try again. Nothing was built and your downloads are kept.";

/// The runtime installer the manifest offers, for a 64-bit build that needs
/// it before it is built ([`vcruntime::needed_before_build`]). Refused when
/// the manifest names none or one this launcher was not built to trust: the
/// build could not run then, so nothing is downloaded.
fn installer_before_build(manifest: &Ut99Manifest) -> Result<&Artifact, String> {
    let redist = manifest
        .vc_redist_amd64
        .as_ref()
        .ok_or_else(|| NO_INSTALLER_BEFORE_BUILD.to_string())?;
    if !vcruntime::approved(&redist.sha256) {
        return Err(
            "The 64-bit game needs Microsoft's Visual C++ runtime, and this launcher doesn't know the installer on offer. Update the launcher, or tick the 32-bit box, which doesn't need it."
                .into(),
        );
    }
    Ok(redist)
}

/// What an install says when the runtime it needed before the build was not
/// installed (`error` from [`install_vc_runtime`]). A cancel stays a cancel,
/// and a previous build changed before the installer started stays that, so
/// the tab asks again.
fn runtime_failed_before_build(error: &str) -> String {
    if error == "cancelled" || error == PREVIOUS_CHANGED {
        return error.to_string();
    }
    format!(
        "The 64-bit game needs Microsoft's Visual C++ runtime, and it wasn't installed: {error}. Nothing was built and your downloads are kept. Try again, or tick the 32-bit box, which doesn't need it."
    )
}

/// Install the runtime `redist` before a 64-bit tree is built, then check
/// that the system folder has it now. On failure nothing has been built and
/// the downloads are kept, so the next try comes straight back to this step.
async fn runtime_before_build(
    app: &AppHandle,
    redist: &Artifact,
    downloads: &Path,
    client: &ncp_net::Client,
    before_start: BeforeStart,
) -> Result<(), String> {
    install_vc_runtime(app, redist, downloads, client, before_start)
        .await
        .map_err(|e| runtime_failed_before_build(&e))?;
    if vcruntime::needed_before_build(system_runtime()) {
        tracing::warn!("VC runtime installer succeeded, but the system folder still lacks it");
        return Err(RUNTIME_STILL_MISSING.into());
    }
    Ok(())
}

/// What the tab says when the runtime's files are needed next to the game and
/// the manifest offers none.
const NO_RUNTIME_FILES: &str = "The game needs Microsoft's Visual C++ runtime files next to it, and the launcher can't offer them yet. Try again later.";

/// File name the runtime files zip with digest `sha256` is downloaded under.
fn runtime_files_name(sha256: &Sha256Digest) -> String {
    format!("vc-runtime-{}.zip", &sha256.to_string()[..12])
}

/// Download the zip of Microsoft's runtime files the manifest names
/// (resumable, cancellable, verified like the patch), put the three DLLs into
/// the `System` folder of the game at `root` as one set, and delete the zip
/// again. Refused, before anything is downloaded, when the manifest names
/// none or one whose digest this launcher was not built to trust. `slot` is
/// the install slot the caller holds.
pub(super) async fn place_runtime_files(
    app: &AppHandle,
    manifest: &Ut99Manifest,
    downloads: &Path,
    client: &ncp_net::Client,
    root: &Path,
    slot: &InstallSlot,
) -> Result<(), String> {
    let files = manifest
        .vc_runtime_files_amd64
        .as_ref()
        .ok_or(NO_RUNTIME_FILES)?;
    if !vcruntime::approved_runtime_files(&files.sha256) {
        return Err(vcruntime::RuntimeFilesError::Unapproved.to_string());
    }
    let file = Download {
        sha256: files.sha256,
        size: files.size_bytes,
        path: downloads.join(runtime_files_name(&files.sha256)),
        download_phase: "runtime_files",
        verify_phase: "runtime_files",
    };
    if !file.kept_is_good(app).await? {
        file.fetch(&files.url, app, client).await?;
    }
    if CANCEL.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let archive = file.path.clone();
    let sha256 = files.sha256;
    let root = root.to_path_buf();
    let held = slot.share();
    tauri::async_runtime::spawn_blocking(move || {
        place_downloaded_runtime(
            &archive,
            &root,
            &held,
            &game_running_in,
            |system| vcruntime::stage_files(&archive, &sha256, system).map_err(|e| e.to_string()),
            |inside, staged| vcruntime::commit_files(inside, staged).map_err(|e| e.to_string()),
        )
    })
    .await
    .map_err(|e| format!("the runtime files step failed to run: {e}"))?
}

/// Put the runtime files of the checked zip `archive` into the `System`
/// folder of the game at `root`: `stage` unpacks and checks them there under
/// temporary names, then `commit` puts them in place inside the boundary
/// (the game closed by `probe`, the root the launcher's). While the game
/// runs nothing is written and the zip stays for the next Update. Once
/// placing ran, or the zip turned out unusable, the zip is deleted: it is
/// only needed once, and fetched again should the files go missing again.
fn place_downloaded_runtime<S>(
    archive: &Path,
    root: &Path,
    slot: &dyn SlotHeld,
    probe: &dyn GameProbe,
    stage: impl FnOnce(&Path) -> Result<S, String>,
    commit: impl FnOnce(&Closed<'_>, S) -> Result<(), String>,
) -> Result<(), String> {
    let staged = match stage(&game_dir(root).join("System")) {
        Ok(staged) => staged,
        Err(e) => {
            remove_download(archive);
            return Err(e);
        }
    };
    let placed =
        boundary::with_closed_owned_game(root, slot, probe, Ownership::Installed, |inside| {
            commit(inside, staged)
        })
        .map_err(|e| refused_text(root, &e, REPAIR_WHILE_OPEN))?;
    remove_download(archive);
    placed
}

/// Run the runtime installer without any window of its own and wait for it.
/// Windows still shows its permission prompt.
#[cfg(windows)]
fn run_vc_installer(exe: &Path) -> Result<Option<i32>, String> {
    use std::os::windows::process::CommandExt;
    /// `CREATE_NO_WINDOW` from the Win32 process creation flags.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(exe)
        .args(["/install", "/quiet", "/norestart"])
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|status| status.code())
        .map_err(|e| format!("couldn't start the Visual C++ runtime installer: {e}"))
}

/// The runtime is a Windows program.
#[cfg(not(windows))]
fn run_vc_installer(_exe: &Path) -> Result<Option<i32>, String> {
    Err("installing the Visual C++ runtime is only supported on Windows".into())
}

/// Install Microsoft's Visual C++ runtime, which the 64-bit build needs, with
/// the installer named by the signed manifest. Windows asks the player for
/// permission once. Emits `ut99-progress` events.
#[tauri::command]
pub async fn ut99_install_vc_runtime(app: AppHandle) -> Result<Ut99Status, String> {
    let slot = InstallSlot::claim()?;
    CANCEL.store(false, Ordering::Relaxed);
    let state_file = state::path(&app)?;
    let (manifest, state) = fetch_verify(&app).await?;
    let redist = manifest
        .vc_redist_amd64
        .as_ref()
        .ok_or("there's no Visual C++ runtime installer on offer right now — try again later")?;
    let root = state
        .install_path
        .ok_or("install UT99 first — the runtime is only needed for the game")?;
    // Its downloads folder is written to: only in the launcher's own root.
    owner::installed(&root).map_err(|e| not_ours(&root, &e))?;
    let downloads = root.join(DOWNLOADS);
    make_downloads(&downloads)
        .map_err(|e| format!("couldn't create the UT99 folder {}: {e}", root.display()))?;
    let client = super::net_client(ncp_net::ClientConfig::default()).map_err(|e| e.to_string())?;
    let installed = install_vc_runtime(&app, redist, &downloads, &client, no_check()).await?;
    // Released first: the status reports a held slot as "busy".
    drop(slot);
    let mut status = current_status(&state_file, None)?;
    status.runtime_note = Some(installed_text(installed).to_string());
    Ok(status)
}

/// What Install runtime says after the installer, by what is true now.
fn installed_text(installed: vcruntime::Installed) -> &'static str {
    match installed {
        vcruntime::Installed::Ready => "Microsoft's Visual C++ runtime is installed and ready.",
        vcruntime::Installed::AlreadyThere => {
            "Microsoft's Visual C++ runtime was already on this PC. Nothing was installed."
        }
        vcruntime::Installed::RestartNeeded => {
            "Microsoft's Visual C++ runtime is installed. Restart Windows before you click Play."
        }
    }
}

/// Go back to the build kept from before the last update. With `backup`,
/// the settings of the game in use are backed up first. The trees are
/// swapped on a blocking thread.
#[tauri::command]
pub async fn ut99_revert(app: AppHandle, backup: bool) -> Result<Ut99Status, String> {
    revert_claimed(state::path(&app)?, backup, game_running_in).await
}

/// [`ut99_revert`] with the state file `state_file` and `game_running`
/// asked whether the game runs from a root. The install slot is claimed
/// first; the blocking thread holds its own handle of it, and the checks
/// that guard the swap run there, right before it ([`revert_held`]). The
/// status afterwards is read there too.
async fn revert_claimed(
    state_file: PathBuf,
    backup: bool,
    game_running: fn(&Path) -> bool,
) -> Result<Ut99Status, String> {
    let slot = InstallSlot::claim()?;
    let held = slot.share();
    let status = tauri::async_runtime::spawn_blocking(move || {
        let kept = KeptBefore::count(&state_file);
        let (root, summary) = revert_held(
            &state_file,
            &held,
            backup,
            ncp_host::disk::available_space,
            game_running,
        )?;
        drop(held);
        let mut status = current_status_with(&state_file, None, system_runtime(), game_running)?;
        status.kept_moved = kept.moved(&state_file);
        status.set_aside = summary.set_aside.map(|folder| {
            folder
                .strip_prefix(&root)
                .unwrap_or(&folder)
                .display()
                .to_string()
        });
        Ok::<_, String>(status)
    })
    .await
    .map_err(|e| format!("going back to the previous build failed to run: {e}"));
    drop(slot);
    status?
}

/// [`ut99_revert`] with the install slot `slot` held: once the previous
/// build is there to go back to, the settings of the game in use are backed
/// up when `backup` (`free` the drive's free space), then the trees swap.
fn revert_held(
    state_file: &Path,
    slot: &dyn SlotHeld,
    backup: bool,
    free: fn(&Path) -> Option<u64>,
    game_running: fn(&Path) -> bool,
) -> Result<(PathBuf, ncp_host::ut99::switch::SwitchSummary), String> {
    revert_listing(
        state_file,
        slot,
        backup,
        free,
        game_running,
        &super::fill::session_list,
        &previous_build_now,
    )
}

/// What going back says when the previous build is gone.
const NO_PREVIOUS: &str = "The previous build isn't there any more, so nothing was changed.";

/// The previous build of an install as one look at it finds it.
type PreviousNow<'a> = &'a dyn Fn(&Path) -> Result<Option<PreviousBuild>, SwitchError>;

/// [`revert_held`] with PG's settings list for a build tag from `list_for`,
/// for the settings owed after going back ([`super::fill::settle_held`]),
/// and the previous build from `previous_now`: looked at once, after the
/// recovery; a look that fails or finds none stops it with neither tree
/// moved and nothing backed up.
fn revert_listing(
    state_file: &Path,
    slot: &dyn SlotHeld,
    backup: bool,
    free: fn(&Path) -> Option<u64>,
    game_running: fn(&Path) -> bool,
    list_for: &dyn Fn(&str) -> super::fill::List,
    previous_now: PreviousNow<'_>,
) -> Result<(PathBuf, ncp_host::ut99::switch::SwitchSummary), String> {
    let root = state::read(state_file)?.install_path.ok_or(NOT_INSTALLED)?;
    if game_running(&root) {
        return Err(REVERT_WHILE_OPEN.into());
    }
    recover_owned(&root, || game_running(&root))?;
    let previous = previous_now(&root)
        .map_err(|e| e.to_string())?
        .ok_or(NO_PREVIOUS)?;
    // A backup asked for is taken, or nothing moves.
    if backup {
        switch_backup(
            state_file,
            &root,
            ncp_host::ut99::backup::Reason::RestorePrevious,
            free,
            game_running,
        )?;
    }
    let to = ncp_host::ut99::backup::Build {
        tag: previous.tag,
        arch: previous.arch,
    };
    let from = owner::installed(&root).ok();
    super::fill::owe(
        state_file,
        &root,
        FillStep::RestorePrevious,
        from.as_ref(),
        to,
    );
    let summary =
        boundary::with_closed_owned_game(&root, slot, &game_running, Ownership::Root, revert)
            .map_err(|e| refused_text(&root, &e, REVERT_WHILE_OPEN))?
            .map_err(|e| match e {
                SwitchError::GameRunning => REVERT_WHILE_OPEN.to_string(),
                other => other.to_string(),
            })?;
    super::content::tree_changed();
    let record = BuildRecord::load(&game_dir(&root)).map_err(|e| e.to_string())?;
    state::update(state_file, |s| went_back_to(s, &record))?;
    tracing::info!(tag = %record.tag, arch = ?record.arch, "UT99 went back to the previous build");
    super::fill::settle_held(state_file, list_for, game_running);
    Ok((root, summary))
}

/// Delete the build kept from before the last update, to free its disk
/// space. Deleted on a blocking thread.
#[tauri::command]
pub async fn ut99_discard_previous(app: AppHandle) -> Result<Ut99Status, String> {
    discard_claimed(state::path(&app)?, game_running_in).await
}

/// [`ut99_discard_previous`] with the state file `state_file` and
/// `game_running` asked whether the game runs from a root. The install slot
/// is claimed first; the blocking thread holds its own handle of it, and
/// the checks that guard the deletion run there, right before it
/// ([`discard_previous`]). The status afterwards is read there too.
async fn discard_claimed(
    state_file: PathBuf,
    game_running: fn(&Path) -> bool,
) -> Result<Ut99Status, String> {
    let slot = InstallSlot::claim()?;
    let held = slot.share();
    let status = tauri::async_runtime::spawn_blocking(move || {
        let kept = KeptBefore::count(&state_file);
        discard_previous(&state_file, &held, game_running)?;
        drop(held);
        let mut status = current_status_with(&state_file, None, system_runtime(), game_running)?;
        status.kept_moved = kept.moved(&state_file);
        Ok::<_, String>(status)
    })
    .await
    .map_err(|e| format!("deleting the previous build failed to run: {e}"));
    drop(slot);
    status?
}

/// What going back says while the game runs.
const REVERT_WHILE_OPEN: &str = "Close Unreal Tournament first — going back replaces its files.";

/// What Delete previous build says while the game runs.
const DISCARD_WHILE_OPEN: &str = "Close Unreal Tournament first — deleting the previous build moves its demos and screenshots into the game you play.";

/// What [`ut99_discard_previous`] does; the caller holds the install slot.
/// A pending switch is put in order first ([`recover_owned`]). The deletion
/// moves the previous build's demos and screenshots into the game in use
/// before it deletes anything, so it waits for the game to close too
/// (`game_running`).
fn discard_previous(
    state_file: &Path,
    slot: &dyn SlotHeld,
    game_running: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    let root = state::read(state_file)?.install_path.ok_or(NOT_INSTALLED)?;
    recover_owned(&root, || game_running(&root))?;
    boundary::with_closed_owned_game(&root, slot, &game_running, Ownership::Root, discard_old)
        .map_err(|e| refused_text(&root, &e, DISCARD_WHILE_OPEN))?
        .map_err(|e| match e {
            SwitchError::GameRunning => DISCARD_WHILE_OPEN.to_string(),
            other => other.to_string(),
        })?;
    tracing::info!("UT99 previous build deleted");
    Ok(())
}

/// The settings preset of the installed build `tag`: the one named by the
/// manifest's build of that tag (stable or testing), if it names one.
fn preset_for<'a>(manifest: &'a Ut99Manifest, tag: &str) -> Option<&'a Artifact> {
    [Some(&manifest.stable), manifest.testing.as_ref()]
        .into_iter()
        .flatten()
        .filter(|build| build.tag == tag)
        .find_map(|build| build.preset.as_ref())
}

/// The refusal a settings reset gives while the game runs.
const GAME_RUNNING: &str =
    "Close Unreal Tournament first — it saves its settings when it closes and would undo the reset.";

/// Claim the install slot for a settings reset. Refused while an install,
/// update, switch or Play runs, and while the game runs (`game_running`): it
/// saves its settings when it closes and would undo the reset. The game is
/// looked for only once the slot is held, so a Play (which holds the slot
/// until the game has been started) can't slip in between the two.
fn claim_for_reset(game_running: impl FnOnce() -> bool) -> Result<InstallSlot, String> {
    let slot = InstallSlot::claim()?;
    if game_running() {
        return Err(GAME_RUNNING.into());
    }
    Ok(slot)
}

/// Whether the game runs from the install the state file at `state_file`
/// names; `false` with none recorded, as there is nothing to guard. For a
/// command that holds the install slot and works on that install before it
/// has read it (the slot keeps the recorded install from changing), and for
/// the tab's Playing state. A command with its root in hand asks
/// [`game_running_in`] about that root instead.
pub(super) fn game_running_at(state_file: &Path) -> bool {
    game_running_at_with(state_file, game_running_in)
}

/// [`game_running_at`] with `running` asked about the recorded root.
fn game_running_at_with(state_file: &Path, running: impl FnOnce(&Path) -> bool) -> bool {
    state::read(state_file)
        .ok()
        .and_then(|s| s.install_path)
        .is_some_and(|root| running(&root))
}

/// Whether our copy of the game runs now, for the tab's Launching and
/// Playing states: a process lookup against the recorded install root, no
/// network and nothing else read.
#[tauri::command]
pub fn ut99_game_running(app: AppHandle) -> Result<bool, String> {
    Ok(game_running_at(&state::path(&app)?))
}

/// What [`ut99_reset_settings`] did.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99Reset {
    /// The tab's status afterwards.
    pub status: Ut99Status,
    /// The settings backup taken first; `None` when the request said no.
    pub backup: Option<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// File names of PG's packages the game already has with other bytes:
    /// the player's own files were kept, PG's were not placed.
    pub kept: Vec<String>,
}

/// Put one settings file (`InstaGibPlus.ini`, `UnrealTournament.ini` or
/// `User.ini`) of the installed game back to PG's settings: the preset the
/// manifest names for the installed build, written as a first install writes
/// it (this PC's values included), after a settings backup when `backup`
/// ([`reset_installed`]). When the preset can't be downloaded or verified,
/// nothing changes. Emits `ut99-progress` events.
#[tauri::command]
pub async fn ut99_reset_settings(
    app: AppHandle,
    file: String,
    backup: bool,
) -> Result<Ut99Reset, String> {
    let file = SettingsFile::from_name(&file)
        .ok_or_else(|| format!("{file} isn't a settings file the launcher can reset"))?;
    let state_file = state::path(&app)?;
    let slot = claim_for_reset(|| game_running_at(&state_file))?;
    CANCEL.store(false, Ordering::Relaxed);
    let (manifest, _) = fetch_verify(&app).await?;
    let (root, _) = installed_root(&state_file)?;
    let installed = state::read(&state_file)?
        .installed_build
        .ok_or(NOT_INSTALLED)?;
    tracing::info!(file = file.name(), tag = %installed.tag, "settings reset starts");
    let preset = preset_for(&manifest, &installed.tag).ok_or_else(|| {
        format!(
            "PG has no settings on offer for {} right now. Nothing was changed.",
            installed.tag
        )
    })?;
    let downloads = root.join(DOWNLOADS);
    make_downloads(&downloads)
        .map_err(|e| format!("couldn't create the UT99 folder {}: {e}", root.display()))?;
    let download = Download {
        sha256: preset.sha256,
        size: preset.size_bytes,
        path: downloads.join(preset_file_name(&preset.sha256)),
        download_phase: "download_preset",
        verify_phase: "verify_preset",
    };
    if !download.kept_is_good(&app).await? {
        let client =
            super::net_client(ncp_net::ClientConfig::default()).map_err(|e| e.to_string())?;
        download
            .fetch(&preset.url, &app, &client)
            .await
            .map_err(|e| format!("couldn't download PG's settings ({e}). Nothing was changed."))?;
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let now = chrono::Utc::now();
    let archive = download.path.clone();
    let state_bg = state_file.clone();
    let sha256 = preset.sha256;
    let limit_file = state_file.clone();
    let held = slot.share();
    let keys = super::backup::session_keys(&state_file);
    emit(&app, "preset", 0, 0);
    let reset = tauri::async_runtime::spawn_blocking(move || {
        let limit = || state::backups_limit(&limit_file);
        // Only the game's own file holds this PC's values.
        let pc = if file == SettingsFile::UnrealTournament {
            PcSettings::detect()
        } else {
            PcSettings::default()
        };
        reset_as_step(
            &state_bg,
            (&root, &held, &game_running_in),
            (&archive, &sha256),
            file,
            &pc,
            backup
                .then(|| ncp_host::ut99::backup::Plan::new(now, &stamp, &limit, keys.as_ref()))
                .as_ref(),
        )
    })
    .await;
    // Fetched again for the next reset; the install's own copy is pruned too.
    remove_download(&download.path);
    let (reset, unrecorded) = reset.map_err(|e| format!("the reset step failed to run: {e}"))??;
    tracing::info!(
        file = file.name(),
        backup = ?reset.backup,
        pruned = ?reset.pruned,
        kept = reset.kept.len(),
        "settings reset done"
    );
    let mut notes = reset.notes;
    notes.extend(unrecorded);
    // Released first: the status reports a held slot as "busy".
    drop(slot);
    Ok(Ut99Reset {
        status: current_status(&state_file, None)?,
        backup: reset.backup,
        pruned: reset.pruned,
        notes,
        kept: reset.kept,
    })
}

/// [`reset_installed`] as a settings step of the state file `state_file`:
/// recorded right before the file is replaced (a record that fails changes
/// nothing) and settled with whether it was. Returns the reset and the
/// sentence about a step that couldn't be settled after the file changed.
fn reset_as_step(
    state_file: &Path,
    (root, slot, probe): (&Path, &dyn SlotHeld, &dyn GameProbe),
    preset: (&Path, &Sha256Digest),
    file: SettingsFile,
    pc: &PcSettings,
    backup: Option<&ncp_host::ut99::backup::Plan<'_>>,
) -> Result<(Reset, Option<String>), String> {
    let mut under_way = None;
    let mut writing = |taken: Option<&str>| {
        let begun = super::backup::begin_step(state_file, root, taken, &[file.name()])
            .map_err(|e| not_noted(&e))?;
        under_way = Some(begun);
        Ok(())
    };
    let reset = reset_installed(root, slot, probe, preset, file, pc, backup, &mut writing);
    let changed: &[&str] = if reset.is_ok() { &[file.name()] } else { &[] };
    let unrecorded = under_way.and_then(|step| step.settle(changed).err());
    reset.map(|reset| (reset, unrecorded))
}

/// What [`ut99_reset_settings`] does once the preset is downloaded and
/// verified at `archive`: unpack it and make the file outside the game
/// ([`prepare_reset`]), then, inside the boundary of `root` (the game closed
/// by `probe`, the root the launcher's), take the settings backup `backup`
/// asks for and replace the file ([`commit_reset`]), asking `writing` right
/// before it is replaced (a refusal changes nothing). The game is looked
/// for after the unpacking, not before.
#[allow(clippy::too_many_arguments)]
pub(super) fn reset_installed(
    root: &Path,
    slot: &dyn SlotHeld,
    probe: &dyn GameProbe,
    (archive, sha256): (&Path, &Sha256Digest),
    file: SettingsFile,
    pc: &PcSettings,
    backup: Option<&ncp_host::ut99::backup::Plan<'_>>,
    writing: &mut dyn FnMut(Option<&str>) -> Result<(), String>,
) -> Result<Reset, String> {
    let failed = |e: ncp_host::ut99::preset::PresetError| match e {
        // Its sentence says what happened and that nothing changed.
        ncp_host::ut99::preset::PresetError::Backup(m) => m,
        e => format!("couldn't reset {}: {e}", file.name()),
    };
    let prepared = prepare_reset(archive, sha256, &game_dir(root), file, pc).map_err(failed)?;
    boundary::with_closed_owned_game(root, slot, probe, Ownership::Installed, |inside| {
        commit_reset(inside, &prepared, backup, writing)
    })
    .map_err(|e| refused_text(root, &e, GAME_RUNNING))?
    .map_err(failed)
}

/// What a command says when the boundary refused it: `running` (its own
/// sentence) for the game, else the root not proved the launcher's.
pub(super) fn refused_text(root: &Path, refused: &Refused, running: &str) -> String {
    match refused {
        Refused::GameRunning => running.to_string(),
        Refused::NotOurs(e) => not_ours(root, e),
    }
}

/// The refusal a renderer or 3D headphone audio change gives while the game
/// runs.
pub(super) const GAME_RUNNING_CHANGE: &str =
    "Close Unreal Tournament first — it saves its settings when it closes and would undo the change.";

/// Write `edits` into the installed game's ini files ([`tune::apply`]). The
/// caller holds the install slot ([`CallerHolds`]), so no install, update,
/// switch, reset or Play runs meanwhile. A switch that was interrupted is
/// put in order first ([`installed_root_with`], which looks for the game
/// itself while one is pending). The files are then read, edited and
/// written inside the boundary: refused while the game runs
/// (`game_running`, asked fresh at the entry and again right before the
/// write), because the game saves its settings when it closes and would
/// undo the change.
pub(super) fn write_installed(
    state_file: &Path,
    edits: &[Edit],
    game_running: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    write_installed_backed(state_file, edits, game_running, AsStep::No).result
}

/// Whether [`write_installed_backed`] is a settings step, and its backup.
pub(super) enum AsStep<'p> {
    /// A single setting the tab changes: no settings step.
    No,
    /// A settings step without a backup.
    Unbacked,
    /// A settings step after a backup as the plan says, for the reason.
    Backed(
        &'p ncp_host::ut99::backup::Plan<'p>,
        ncp_host::ut99::backup::Reason,
    ),
}

/// What [`write_installed_backed`] did: the backup taken first, the
/// settings files written (in order), the sentence about a settings step
/// that couldn't be recorded after files changed, and how the edit ended.
pub(super) struct Backed {
    pub taken: Option<ncp_host::ut99::backup::Taken>,
    pub written: Vec<&'static str>,
    pub unrecorded: Option<String>,
    pub result: Result<(), String>,
}

/// [`write_installed`] as a settings step (`step`): with a settings backup
/// first, inside the same boundary and complete before the first write (a
/// backup that fails writes nothing), whose bytes are the ones the edits
/// are made from and the only ones a file is replaced over; the step is
/// recorded right before the first write (a record that fails writes
/// nothing) and settled with the files written.
pub(super) fn write_installed_backed(
    state_file: &Path,
    edits: &[Edit],
    game_running: impl Fn(&Path) -> bool,
    step: AsStep<'_>,
) -> Backed {
    let root = match installed_root_with(state_file, &game_running) {
        Ok((root, _)) => root,
        Err(e) => {
            return Backed {
                taken: None,
                written: Vec::new(),
                unrecorded: None,
                result: Err(e),
            }
        }
    };
    let mut files: Vec<&str> = Vec::new();
    for edit in edits {
        if !files.contains(&edit.file.name()) {
            files.push(edit.file.name());
        }
    }
    let entered = boundary::with_closed_owned_game(
        &root,
        &CallerHolds,
        &game_running,
        Ownership::Installed,
        |inside| {
            let taken = match &step {
                AsStep::Backed(plan, reason) => {
                    match ncp_host::ut99::backup::capture(inside, reason.clone(), plan, &[]) {
                        Ok(taken) => Some(taken),
                        Err(e) => return (None, None, Err((Vec::new(), e.to_string()))),
                    }
                }
                AsStep::No | AsStep::Unbacked => None,
            };
            let mut under_way = None;
            let mut writing = || {
                if !matches!(step, AsStep::No) {
                    let id = taken.as_ref().map(|t| t.id.as_str());
                    let begun = super::backup::begin_edit_step(state_file, &root, id, &files)
                        .map_err(|e| not_noted(&e))?;
                    under_way = Some(begun);
                }
                Ok(())
            };
            let base = taken.as_ref().map(|t| &t.held);
            let written = tune::apply_from(inside, edits, base, &mut writing)
                .map_err(|stopped| stopped_text(&root, stopped));
            (taken, under_way, written)
        },
    );
    let (taken, under_way, written) = match entered {
        Ok(done) => done,
        Err(e) => (
            None,
            None,
            Err((Vec::new(), refused_text(&root, &e, GAME_RUNNING_CHANGE))),
        ),
    };
    let (written, result) = match written {
        Ok(written) => (written, Ok(())),
        Err((written, e)) => (written, Err(e)),
    };
    let unrecorded = under_way.and_then(|step| step.settle(&written).err());
    Backed {
        taken,
        written,
        unrecorded,
        result,
    }
}

/// What a settings step says when its record couldn't be written before
/// its first change (`e`): nothing was changed.
pub(super) fn not_noted(e: &str) -> String {
    format!(
        "The launcher couldn't note this change ({}), so nothing was changed.",
        e.trim_end_matches('.')
    )
}

/// What a settings change says when [`tune::apply_from`] stopped, with the
/// files it had written: as [`tune_text`] with none; otherwise which file
/// stopped it and which were saved.
fn stopped_text(root: &Path, stopped: tune::Stopped) -> (Vec<&'static str>, String) {
    let tune::Stopped { written, error } = stopped;
    let saved = match written.as_slice() {
        [] => return (written, tune_text(root, error)),
        [one] => format!("{one} was saved."),
        [rest @ .., last] => format!("{} and {last} were saved.", rest.join(", ")),
    };
    let first = match error {
        tune::TuneError::Changed { file } => {
            format!("{file} changed while the launcher was saving, so it was left as it is.")
        }
        other => format!("{}.", tune_text(root, other).trim_end_matches('.')),
    };
    (written, format!("{first} {saved}"))
}

/// What a settings change says when [`tune::apply`] wrote nothing.
pub(super) fn tune_text(root: &Path, e: tune::TuneError) -> String {
    match e {
        tune::TuneError::Refused(refused) => refused_text(root, &refused, GAME_RUNNING_CHANGE),
        // Its sentence already says what to do.
        tune::TuneError::MissingFile { .. } | tune::TuneError::Changed { .. } => e.to_string(),
        other => format!("couldn't change the setting: {other}"),
    }
}

/// [`write_installed`] with the install slot held, then the tab's status.
fn edit_installed(app: &AppHandle, edits: &[Edit]) -> Result<Ut99Status, String> {
    let slot = InstallSlot::claim()?;
    let path = state::path(app)?;
    let written = write_installed(&path, edits, game_running_in);
    // Released first: the status reports a held slot as "busy".
    drop(slot);
    written?;
    current_status(&path, None)
}

/// Make the installed game use the renderer `id`, one of
/// [`tune::RENDERERS`]: its `GameRenderDevice`, `WindowedRenderDevice` and
/// `RenderDevice` in `UnrealTournament.ini`. Any other value is refused.
#[tauri::command]
pub fn ut99_set_renderer(app: AppHandle, id: String) -> Result<Ut99Status, String> {
    let edits = tune::renderer_edits(&id)
        .ok_or_else(|| format!("{id} isn't a renderer the launcher offers"))?;
    edit_installed(&app, &edits)
}

/// What ticking the Borderless fullscreen box says when the desktop's size
/// can't be read. The game starts borderless only in a window of exactly that
/// size ([`ScreenMode`]); without it the box would give a plain window.
const NO_DESKTOP_SIZE: &str = "The launcher couldn't read your screen's size, so nothing was changed. To switch in the game, open Options, Preferences, Video and set Window Mode to Borderless.";

/// The edits of the Borderless fullscreen box, ticked (`enabled`) or not, on
/// the desktop `display`.
fn screen_mode_edits(
    enabled: bool,
    display: Option<&Display>,
) -> Result<Vec<Edit<'static>>, String> {
    if !enabled {
        return Ok(tune::fullscreen_edits().to_vec());
    }
    let d = display.ok_or(NO_DESKTOP_SIZE)?;
    Ok(tune::borderless_edits(d.width, d.height).to_vec())
}

/// Tick or untick the Borderless fullscreen box: the installed game starts in
/// a borderless window the size of the desktop, or fullscreen, as the game's
/// own Window Mode menu saves them in its `UnrealTournament.ini`.
#[tauri::command]
pub fn ut99_set_borderless(app: AppHandle, enabled: bool) -> Result<Ut99Status, String> {
    let edits = screen_mode_edits(enabled, pc::display().as_ref())?;
    let status = edit_installed(&app, &edits)?;
    tracing::info!(borderless = enabled, "UT99 screen mode saved");
    Ok(status)
}

/// Tick or untick the 3D headphone audio box: `UseHRTF=Enable` or
/// `UseHRTF=Disable` in the installed game's `UnrealTournament.ini`.
#[tauri::command]
pub fn ut99_set_hrtf(app: AppHandle, enabled: bool) -> Result<Ut99Status, String> {
    edit_installed(&app, &[tune::hrtf_edit(enabled)])
}

/// The frame rate limit a typed `limit` writes: `None` or 0 is 0 (no
/// limit); anything else must be a whole number in
/// [`tune::FRAME_RATE_LIMITS`].
fn frame_rate_limit_value(limit: Option<f64>) -> Result<u32, String> {
    let refused = || {
        format!(
            "Type a frame rate limit from {} to {}, or leave it empty for no limit.",
            tune::FRAME_RATE_LIMITS.start(),
            tune::FRAME_RATE_LIMITS.end()
        )
    };
    match limit {
        None | Some(0.0) => Ok(0),
        Some(l) if l.fract() == 0.0 && l >= 1.0 && l <= f64::from(u32::MAX) => {
            // Whole and in u32 range: the cast is exact.
            let l = l as u32;
            tune::FRAME_RATE_LIMITS
                .contains(&l)
                .then_some(l)
                .ok_or_else(refused)
        }
        Some(_) => Err(refused()),
    }
}

/// Set the game's own frame rate cap to `limit` frames per second (`None`
/// or 0: no cap): `FrameRateLimit` of `[WinDrv.WindowsClient]` and
/// `[SDLDrv.SDLClient]` in the installed game's `UnrealTournament.ini`.
#[tauri::command]
pub fn ut99_set_frame_rate_limit(app: AppHandle, limit: Option<f64>) -> Result<Ut99Status, String> {
    let limit = frame_rate_limit_value(limit)?;
    edit_installed(&app, &tune::frame_rate_limit_edits(limit))
}

/// Start the installed game. The previous build is left alone: a game that
/// starts is not proof the player is happy with it.
///
/// Play makes no network call. The 64-bit build's runtime is checked first:
/// a missing system-wide runtime stops the start (the tab offers the
/// installer), and so do missing runtime files where they belong next to the
/// game (Update puts them back).
#[tauri::command]
pub async fn ut99_launch(app: AppHandle) -> Result<(), String> {
    start_game(&app, &[], |_, inside| {
        // Only a normal Play: the aim trainer's start keeps its own game type.
        super::check::reset_practice_session(inside);
        Ok(())
    })
}

/// What Play says when the Visual C++ runtime is missing from the system.
const RUNTIME_MISSING: &str =
    "The Visual C++ runtime is missing — install it from the UT99 tab first.";

/// What Play says when the Visual C++ runtime files that belong next to the
/// game are missing.
const RUNTIME_FILES_MISSING: &str = "The Visual C++ runtime files are missing from the game folder. Click Update in the UT99 tab to put them back.";

/// What Play and Aim trainer say while the game already runs from this
/// install, started outside the launcher.
const PLAY_WHILE_RUNNING: &str = "Unreal Tournament is already running from this install.";

/// What Play says when the game program is missing from the game in use.
const EXE_MISSING: &str = "UnrealTournament.exe is missing from the game folder. Open Advanced options and click Verify, then Repair.";

/// What Play says when the game program is a link or junction.
const EXE_LINKED: &str = "UnrealTournament.exe in the game's System folder is a link to a file somewhere else. Put the file itself there in place of the link, or delete the link and then open Advanced options and click Verify, then Repair.";

/// What Play says when the game's `System` folder is a link or junction.
const SYSTEM_LINKED: &str = "The game's System folder is a link to a folder somewhere else. Put the folder itself there in place of the link.";

/// What Play says when the game folder itself is a link or junction.
const GAME_LINKED: &str = "The game folder is a link to a folder somewhere else. Put the folder itself there in place of the link.";

/// The sentence for `at`, a link or junction found in the game at `game`
/// on the way to a file Play starts or reads.
pub(super) fn linked_sentence(game: &Path, at: &Path) -> String {
    if at == game {
        return GAME_LINKED.into();
    }
    if at.parent() == Some(game) {
        return SYSTEM_LINKED.into();
    }
    let name = at
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    if name.eq_ignore_ascii_case("UnrealTournament.exe") {
        return EXE_LINKED.into();
    }
    // Repair puts the runtime files back as a set.
    if vcruntime::DLLS
        .iter()
        .any(|dll| name.eq_ignore_ascii_case(dll))
    {
        return format!("{name} in the game's System folder is a link to a file somewhere else. Put the file itself there in place of the link, or delete the link and then open Advanced options and click Verify, then Repair.");
    }
    format!("{name} in the game's System folder is a link to a file somewhere else. Put the file itself there in place of the link.")
}

/// The sentence for the settings file `file` of the game at `game` when it
/// is a link or junction, or reached through one, looked at without
/// following any; `None` otherwise (a missing file too).
pub(super) fn linked_settings_file(game: &Path, file: SettingsFile) -> Option<String> {
    match tree::plain_file(game, &format!("System/{}", file.name())) {
        Err(tree::GameCheckError::Linked(at)) => Some(linked_sentence(game, &at)),
        _ => None,
    }
}

/// [`linked_settings_file`] for the first of the settings files the
/// required settings are checked in ([`SettingsFile::ALL`]) that is a link.
pub(super) fn linked_settings(game: &Path) -> Option<String> {
    SettingsFile::ALL
        .into_iter()
        .find_map(|file| linked_settings_file(game, file))
}

/// What Play must find before it places, writes or starts anything: the
/// game program its record names, reached through the game folder and its
/// `System` folder, the settings files the required settings are checked
/// in and the Visual C++ runtime files next to the game, each the thing
/// itself and none a link or junction to somewhere else (looked at without
/// following one), so no program or runtime outside the install is started
/// and no setting goes unchecked. A missing settings or runtime file is
/// fine here. Only reads. Returns the program.
fn play_preflight(game: &Path, record: &BuildRecord) -> Result<PathBuf, String> {
    game_exe(game, record)?;
    let exe = match tree::plain_file(game, GAME_EXE) {
        Ok(Some(exe)) => exe,
        Ok(None) => return Err(EXE_MISSING.into()),
        Err(tree::GameCheckError::Linked(at)) => return Err(linked_sentence(game, &at)),
        Err(e) => return Err(e.to_string()),
    };
    if let Some(why) = linked_settings(game) {
        return Err(why);
    }
    let runtime = vcruntime::DLLS.into_iter().find_map(|dll| {
        match tree::plain_file(game, &format!("System/{dll}")) {
            Err(tree::GameCheckError::Linked(at)) => Some(linked_sentence(game, &at)),
            _ => None,
        }
    });
    match runtime {
        Some(why) => Err(why),
        None => Ok(exe),
    }
}

/// What Play does, with `args` for the game. `ready` is asked last, with
/// the game folder and the boundary's guard (always given: the start is
/// refused while the game runs from this install), after the files are
/// placed and right before the start, inside the same boundary entry as the
/// settings the launcher keeps at PG's value; an error from it stops the start. A
/// switch that was interrupted is put in order first
/// ([`recover_before_play`]). No network.
pub(super) fn start_game(
    app: &AppHandle,
    args: &[&str],
    ready: impl FnOnce(&Path, Option<&Closed<'_>>) -> Result<(), String>,
) -> Result<(), String> {
    let path = state::path(app)?;
    start_from(
        &path,
        args,
        system_runtime(),
        ready,
        |exe, work, args, high_priority| spawn_game(exe, work, args, high_priority).map(drop),
    )
}

/// [`start_game`] with the tab's state file at `state_file`, `system` from
/// [`system_runtime`], and `spawn` starting the game program in its folder.
fn start_from(
    state_file: &Path,
    args: &[&str],
    system: Option<RuntimeState>,
    ready: impl FnOnce(&Path, Option<&Closed<'_>>) -> Result<(), String>,
    spawn: impl FnOnce(&Path, &Path, &[&str], bool) -> Result<(), String>,
) -> Result<(), String> {
    start_from_with(state_file, args, system, &game_running_in, ready, spawn)
}

/// [`start_from`] with `probe` looking for the game.
fn start_from_with(
    state_file: &Path,
    args: &[&str],
    system: Option<RuntimeState>,
    probe: &dyn GameProbe,
    ready: impl FnOnce(&Path, Option<&Closed<'_>>) -> Result<(), String>,
    spawn: impl FnOnce(&Path, &Path, &[&str], bool) -> Result<(), String>,
) -> Result<(), String> {
    start_placing(
        state_file,
        args,
        system,
        probe,
        super::content::place_before_play,
        ready,
        spawn,
    )
}

/// [`start_from_with`] with `place` putting in what an earlier Update
/// downloaded and could not place yet ([`super::content::place_before_play`]).
fn start_placing(
    state_file: &Path,
    args: &[&str],
    system: Option<RuntimeState>,
    probe: &dyn GameProbe,
    place: impl FnOnce(&Path, &dyn SlotHeld, &dyn GameProbe),
    ready: impl FnOnce(&Path, Option<&Closed<'_>>) -> Result<(), String>,
    spawn: impl FnOnce(&Path, &Path, &[&str], bool) -> Result<(), String>,
) -> Result<(), String> {
    // Held until the game has been started, so a settings reset can't
    // replace a file between this check and the start.
    let slot = InstallSlot::claim()
        .map_err(|_| "wait for the UT99 install or update to finish first".to_string())?;
    // One snapshot, taken with the slot held: the priority box can't change
    // until the game has been started.
    let snapshot = state::read(state_file)?;
    let high_priority = snapshot.high_priority;
    let root = snapshot
        .install_path
        .ok_or("install UT99 first — there's nothing to launch")?;
    recover_before_play(state_file, &root, || probe.running_in(&root))?;
    // The game already runs from this install (started outside the
    // launcher): no second one, and nothing is written under it. A game
    // running from another folder is not this one.
    if probe.running_in(&root) {
        return Err(PLAY_WHILE_RUNNING.into());
    }
    let game = game_dir(&root);
    let record = owner::installed(&root).map_err(|e| not_ours(&root, &e))?;
    // Only reads, before anything is placed or written: what is started
    // must be the install's own.
    let exe = play_preflight(&game, &record)?;
    match runtime_remedy(&game, record.arch, system) {
        Remedy::Nothing => {}
        Remedy::Installer => return Err(RUNTIME_MISSING.into()),
        Remedy::GameFiles => return Err(RUNTIME_FILES_MISSING.into()),
    }
    let work = exe
        .parent()
        .ok_or("the game exe has no containing folder")?
        .to_path_buf();
    // What an earlier Update downloaded and could not place yet, from the
    // index it verified: no network. One boundary entry per file or set.
    place(&root, &slot, probe);
    // One entry for the rest: the `Demos` folder, the settings the launcher
    // keeps at PG's value and `ready`; the start itself comes after it, outside.
    let entered =
        boundary::with_closed_owned_game(&root, &slot, probe, Ownership::Installed, |inside| {
            demos_folder(inside);
            // A damaged settings file stops the start: its forced settings
            // can't be kept.
            super::check::enforce_installed(inside, "before Play")?;
            ready(&game, Some(inside))
        });
    match entered {
        Ok(done) => done?,
        // Started meanwhile: still no second one.
        Err(Refused::GameRunning) => return Err(PLAY_WHILE_RUNNING.into()),
        Err(Refused::NotOurs(e)) => return Err(not_ours(&root, &e)),
    }
    // Started while the entry ran: the last look, right before the start.
    if probe.running_in(&root) {
        return Err(PLAY_WHILE_RUNNING.into());
    }
    tracing::info!(command = %super::log::command_line(&exe, args), "Play starts the game");
    // Requested only: Windows (or Wine) may accept the flag and change nothing.
    tracing::info!(
        priority_asked = if high_priority { "high" } else { "none" },
        "Play starts the game with this priority request (none: Windows decides)"
    );
    spawn(&exe, &work, args, high_priority)
}

/// PG's preset records demos into `..\Demos\` (IG+'s `DemoPath`), and the
/// game does not create that folder: an install without it recorded none.
/// Made inside the boundary, as a plain folder of the game in use. A failure
/// only costs the demo, so it is logged: it must not stop the game.
fn demos_folder(inside: &Closed<'_>) {
    let made = inside
        .folder("Demos")
        .and_then(|dest| match std::fs::create_dir(dest.path()) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            other => other,
        });
    if let Err(e) = made {
        tracing::warn!(error = %e, "couldn't make the Demos folder");
    }
}

/// What Play says while a switch that was interrupted can't be put in order
/// because the game is open.
const PLAY_WHILE_PENDING: &str = "An update of UT99 was interrupted and has to be finished before the game starts. Close Unreal Tournament, then press Play again.";

/// Finish or undo a switch that was interrupted, before the game starts from
/// the trees it was moving, as the tab's status does ([`recover_and_sync_with`]).
/// The root is proved the launcher's first. The caller holds the install
/// slot. While a switch is pending, the game must be closed (`game_running`,
/// asked only then, by [`recover_owned`]): the trees can't move under it. A
/// recovery that can't be done stops the start with its reason, so the game
/// never starts from a half-switched install.
fn recover_before_play(
    state_file: &Path,
    root: &Path,
    game_running: impl Fn() -> bool,
) -> Result<(), String> {
    owner::check(root).map_err(|e| not_ours(root, &e))?;
    recover_and_sync_with(state_file, root, game_running).map_err(|e| match e {
        RecoverError::GameOpen => PLAY_WHILE_PENDING.to_string(),
        RecoverError::Failed(e) if e == JOURNAL_UNREADABLE => e,
        RecoverError::Failed(e) => {
            format!("UT99 can't start: an update that was interrupted couldn't be finished. {e}")
        }
    })?;
    Ok(())
}

/// The command that starts the game `exe` in `work` with `args`.
#[cfg(any(windows, test))]
pub(super) fn game_command(exe: &Path, work: &Path, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command
        .args(args)
        .current_dir(work)
        .stdin(std::process::Stdio::null());
    command
}

/// `DETACHED_PROCESS` from the Win32 process creation flags.
#[cfg(any(windows, test))]
const DETACHED_PROCESS: u32 = 0x0000_0008;
/// `HIGH_PRIORITY_CLASS` from the Win32 process creation flags. Never the
/// real-time class, which can starve the system.
#[cfg(any(windows, test))]
const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;

/// The creation flags the game starts with: always detached, plus the high
/// priority class when asked. One value, because a second `creation_flags`
/// call replaces the first.
#[cfg(any(windows, test))]
const fn game_creation_flags(high_priority: bool) -> u32 {
    if high_priority {
        DETACHED_PROCESS | HIGH_PRIORITY_CLASS
    } else {
        DETACHED_PROCESS
    }
}

/// Start the game detached from the launcher, without a console, at high
/// priority when `high_priority`.
#[cfg(windows)]
fn spawn_game(
    exe: &Path,
    work: &Path,
    args: &[&str],
    high_priority: bool,
) -> Result<std::process::Child, String> {
    use std::os::windows::process::CommandExt;
    game_command(exe, work, args)
        .creation_flags(game_creation_flags(high_priority))
        .spawn()
        .map_err(|e| format!("couldn't start UT99: {e}"))
}

/// UT99 is only started on Windows for now.
#[cfg(not(windows))]
fn spawn_game(
    _exe: &Path,
    _work: &Path,
    _args: &[&str],
    _high_priority: bool,
) -> Result<std::process::Child, String> {
    Err("launching UT99 is only supported on Windows for now".into())
}

/// What the high priority box says when changed while the game runs.
const PRIORITY_WHILE_RUNNING: &str =
    "Close Unreal Tournament first. The change takes effect the next time you press Play.";

/// Save the high priority box. Refused while the game runs, like the other
/// controls; takes effect at the next start.
#[tauri::command]
pub fn ut99_set_high_priority(app: AppHandle, on: bool) -> Result<Ut99Status, String> {
    let path = state::path(&app)?;
    set_high_priority_with(&path, on, game_running_in)?;
    current_status(&path, None)
}

/// [`ut99_set_high_priority`] with the state file at `state_file` and
/// `running` asked whether the game runs from the install root.
fn set_high_priority_with(
    state_file: &Path,
    on: bool,
    running: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    // The slot keeps the change out of a start in progress.
    let _slot = InstallSlot::claim()?;
    state::try_update(state_file, |s| {
        if s.install_path.as_deref().is_some_and(&running) {
            return Err(PRIORITY_WHILE_RUNNING.to_string());
        }
        s.high_priority = on;
        Ok(())
    })?;
    tracing::info!(high_priority = on, "UT99 priority box saved");
    Ok(())
}

/// What a number of backups to keep that isn't one says.
pub(super) const NOT_A_COUNT: &str = "Type a whole number from 0 to 100.";

/// Save how many settings backups are kept (0: none without asking). Only
/// the launcher's state changes, so it is taken at any time, also while
/// the game runs or an install works.
#[tauri::command]
pub fn ut99_set_backups_kept(
    app: AppHandle,
    count: serde_json::Value,
) -> Result<Ut99Status, String> {
    let path = state::path(&app)?;
    set_backups_kept_with(&path, &count)?;
    current_status(&path, None)
}

/// [`ut99_set_backups_kept`] with the state file at `state_file`.
pub(super) fn set_backups_kept_with(
    state_file: &Path,
    count: &serde_json::Value,
) -> Result<(), String> {
    let count = count
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n <= ncp_host::ut99::state::MOST_BACKUPS_KEPT)
        .ok_or(NOT_A_COUNT)?;
    state::update(state_file, |s| s.backups_kept = count)?;
    tracing::info!(backups_kept = count, "UT99 number of backups to keep saved");
    Ok(())
}

/// What a dismiss of a line the top note doesn't have says.
const NOT_A_LINE: &str = "That note can't be dismissed.";

/// Hide a line of the tab's top note for this install, remembered in the
/// UT99 state. Writes nothing in the game folder, so it is taken while the
/// game runs.
#[tauri::command]
pub fn ut99_dismiss(app: AppHandle, line: String) -> Result<Ut99Status, String> {
    let path = state::path(&app)?;
    dismiss_with(&path, &line)?;
    current_status(&path, None)
}

/// [`ut99_dismiss`] with the state file at `state_file`.
fn dismiss_with(state_file: &Path, line: &str) -> Result<(), String> {
    // The slot keeps the change out of an install moving the root.
    let _slot = InstallSlot::claim()?;
    state::try_update(state_file, |s| {
        if s.dismiss(line) {
            Ok(())
        } else {
            Err(NOT_A_LINE.to_string())
        }
    })?;
    tracing::info!(line, "UT99 note line dismissed");
    Ok(())
}

/// Open the UT99 install folder in the OS file manager.
#[tauri::command]
pub fn ut99_open_folder(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = state::path(&app)?;
    let root = state::read(&path)?
        .install_path
        .filter(|r| r.is_dir())
        .ok_or("the UT99 folder isn't there to open")?;
    app.opener()
        .open_path(root.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use ncp_host::ut99::state::STATE_FILE;
    use ncp_host::ut99::switch::{sentinel, switch};

    use super::*;

    fn digest(byte: u8) -> Sha256Digest {
        Sha256Digest::from_bytes([byte; 32])
    }

    #[test]
    fn the_game_starts_detached_with_or_without_high_priority() {
        assert_eq!(game_creation_flags(true), 0x0000_0088);
        assert_eq!(game_creation_flags(false), 0x0000_0008);
        for on in [true, false] {
            assert_ne!(game_creation_flags(on) & DETACHED_PROCESS, 0);
            // Never the real-time class (0x100).
            assert_eq!(game_creation_flags(on) & 0x0000_0100, 0);
        }
    }

    /// The process a real start makes has the priority class asked for: a
    /// short-lived stock program started through [`spawn_game`].
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)] // GetPriorityClass on the child and on this process.
    fn the_started_process_has_the_priority_class_asked_for() {
        use std::os::windows::io::AsRawHandle;

        // `GetPriorityClass` needs a `windows-sys` feature the launcher does
        // not otherwise enable; this one test declares it instead.
        #[link(name = "kernel32")]
        extern "system" {
            fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
        }

        let system = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
        )
        .join("System32");
        let ping = system.join("PING.EXE");
        // Without a priority flag Windows starts a child at normal priority,
        // except under a parent at idle (0x40) or below-normal (0x4000)
        // priority, whose class the child then takes over.
        // SAFETY: the pseudo-handle of this process, valid for its lifetime.
        let own = unsafe { GetPriorityClass(GetCurrentProcess()) };
        let unasked = if matches!(own, 0x0000_0040 | 0x0000_4000) {
            own
        } else {
            0x0000_0020
        };
        for (on, class) in [(true, 0x0000_0080), (false, unasked)] {
            let mut child = spawn_game(&ping, &system, &["-n", "3", "127.0.0.1"], on).unwrap();
            // SAFETY: the handle is the child's own, open until `child` drops.
            let got = unsafe { GetPriorityClass(child.as_raw_handle().cast()) };
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(got, class, "high priority {on}");
        }
    }

    /// [`set_high_priority_with`] with the game running or not.
    fn set_priority(state_file: &Path, on: bool, running: bool) -> Result<(), String> {
        set_high_priority_with(state_file, on, |_| running)
    }

    #[test]
    fn the_priority_box_is_saved_only_while_the_game_is_closed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(dir.path().join("UT99"))
        })
        .unwrap();
        assert_eq!(
            set_priority(&state_file, false, true),
            Err(PRIORITY_WHILE_RUNNING.to_string())
        );
        assert!(state::read(&state_file).unwrap().high_priority);
        set_priority(&state_file, false, false).unwrap();
        assert!(!state::read(&state_file).unwrap().high_priority);
        set_priority(&state_file, true, false).unwrap();
        assert!(state::read(&state_file).unwrap().high_priority);
    }

    #[test]
    fn a_dismissed_line_is_saved_for_this_install_and_refused_when_unknown() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(dir.path().join("UT99"))
        })
        .unwrap();
        assert_eq!(
            dismiss_with(&state_file, "not-a-line"),
            Err(NOT_A_LINE.to_string())
        );
        assert!(state::read(&state_file).unwrap().dismissed.is_none());
        dismiss_with(&state_file, "old-ini").unwrap();
        dismiss_with(&state_file, "frame-driver").unwrap();
        let read = state::read(&state_file).unwrap();
        assert_eq!(
            build_status(&read, dir.path(), false, false, None, Remedy::Nothing).dismissed,
            vec!["frame-driver".to_string(), "old-ini".to_string()]
        );
        // Another install root shows every line again.
        let moved = state::update(&state_file, |s| {
            s.install_path = Some(dir.path().join("Other"))
        })
        .unwrap();
        assert!(
            build_status(&moved, dir.path(), false, false, None, Remedy::Nothing)
                .dismissed
                .is_empty()
        );
    }

    #[test]
    fn the_number_of_backups_is_saved_even_while_the_slot_is_held() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let held = InstallSlot::claim().unwrap();
        set_backups_kept_with(&state_file, &serde_json::json!(0)).unwrap();
        let read = state::read(&state_file).unwrap();
        assert_eq!(read.backups_kept, 0);
        assert_eq!(
            build_status(&read, dir.path(), false, false, None, Remedy::Nothing).backups_kept,
            0
        );
        set_backups_kept_with(&state_file, &serde_json::json!(100)).unwrap();
        drop(held);
        assert_eq!(state::read(&state_file).unwrap().backups_kept, 100);
    }

    #[test]
    fn a_number_of_backups_that_isnt_a_whole_number_from_0_to_100_is_refused() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        set_backups_kept_with(&state_file, &serde_json::json!(7)).unwrap();
        for bad in [
            serde_json::json!(101),
            serde_json::json!(2.5),
            serde_json::json!(-1),
            serde_json::json!("20"),
            serde_json::Value::Null,
        ] {
            assert_eq!(
                set_backups_kept_with(&state_file, &bad).unwrap_err(),
                "Type a whole number from 0 to 100.",
                "{bad}"
            );
        }
        assert_eq!(state::read(&state_file).unwrap().backups_kept, 7);
    }

    #[test]
    fn a_dismiss_waits_for_an_install_in_progress() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let held = InstallSlot::claim().unwrap();
        assert_eq!(
            dismiss_with(&state_file, "old-ini"),
            Err(SLOT_TAKEN.to_string())
        );
        drop(held);
        assert!(state::read(&state_file).unwrap().dismissed.is_none());
    }

    #[test]
    fn the_priority_box_waits_for_a_start_in_progress() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let held = InstallSlot::claim().unwrap();
        // A start holds the slot: the change is refused, not saved.
        assert_eq!(
            set_high_priority_with(&state_file, false, |_| false),
            Err(SLOT_TAKEN.to_string())
        );
        drop(held);
        assert!(state::read(&state_file).unwrap().high_priority);
    }

    #[test]
    fn a_start_after_the_box_is_changed_uses_the_new_value() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let (_dir, state_file, ini) = installed_with(GAME_INI);
        fs::write(ini.parent().unwrap().join("UnrealTournament.exe"), b"MZ").unwrap();
        let closed = |_: &Path| false;
        for on in [false, true] {
            set_priority(&state_file, on, false).unwrap();
            let asked = std::cell::Cell::new(None);
            start_from_with(
                &state_file,
                &[],
                None,
                &closed,
                |_, _| Ok(()),
                |_, _, _, high| {
                    asked.set(Some(high));
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(asked.get(), Some(on));
        }
    }

    fn record(files: &[&str]) -> BuildRecord {
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: digest(1),
            files: files
                .iter()
                .map(|f| (*f).to_string())
                .collect::<BTreeSet<_>>(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
    }

    fn abs(dir: &tempfile::TempDir, rel: &str) -> PathBuf {
        dir.path().join(rel)
    }

    #[test]
    fn fresh_root_absent_or_empty_is_accepted() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        assert!(check_fresh_root(&abs(&dir, "new/UnrealTournament99")).is_ok());
        assert!(check_fresh_root(dir.path()).is_ok());
    }

    /// Every folder and file under `dir`, with each file's bytes.
    fn snapshot(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(snapshot(&path));
                found.push((path, None));
            } else {
                let bytes = fs::read(&path).unwrap();
                found.push((path, Some(bytes)));
            }
        }
        found.sort();
        found
    }

    #[test]
    fn a_folder_the_launcher_never_used_is_refused_and_left_intact() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let state_file = abs(&dir, STATE_FILE);
        // A `game.new` and a `downloads` of the player's, each alone and both.
        for (staging, downloads) in [(true, false), (false, true), (true, true)] {
            let root = abs(&dir, &format!("Games-{staging}-{downloads}"));
            fs::create_dir_all(&root).unwrap();
            if staging {
                fs::create_dir(staging_dir(&root)).unwrap();
                fs::write(staging_dir(&root).join("MyBackup.dat"), b"backup").unwrap();
            }
            if downloads {
                fs::create_dir(root.join(DOWNLOADS)).unwrap();
                fs::write(root.join(DOWNLOADS).join("photos.zip"), b"photos").unwrap();
            }
            let before = snapshot(&root);

            let err = prepare_fresh_root(&state_file, &root).unwrap_err();
            assert!(err.contains("isn't empty"), "{err}");
            assert_eq!(snapshot(&root), before);
        }
        assert!(!state_file.exists(), "no folder was recorded");
    }

    #[test]
    fn a_whole_drive_is_never_the_install_folder() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for drive in [
            "C:\\",
            "C:",
            "c:/",
            "\\\\?\\D:\\",
            "/",
            "D:\\.",
            "D:\\.\\",
            "\\",
        ] {
            assert!(is_whole_drive(Path::new(drive)), "{drive}");
        }
        for folder in [
            "C:\\UnrealTournament99",
            "C:\\Games\\",
            "/home/me/ut99",
            "\\\\?\\D:\\UT",
        ] {
            assert!(!is_whole_drive(Path::new(folder)), "{folder}");
        }
        for up in ["C:\\Games\\..", "C:\\Games\\..\\UT", "/home/me/../ut99"] {
            assert!(steps_up(Path::new(up)), "{up}");
            let err = check_fresh_root(Path::new(up)).unwrap_err();
            assert!(err.contains("full folder path"), "{up}: {err}");
        }
        assert!(!steps_up(Path::new("C:\\Games\\UT..99")));
        let dir = tempfile::tempdir().unwrap();
        let state_file = abs(&dir, STATE_FILE);
        // The drive the temp folder is on, as this system spells it.
        let drive = dir.path().ancestors().last().unwrap().to_path_buf();
        for root in [drive.as_path(), Path::new("/")] {
            let err = prepare_fresh_root(&state_file, root).unwrap_err();
            assert!(
                err.contains("not a whole drive"),
                "{}: {err}",
                root.display()
            );
        }
        assert!(!state_file.exists(), "no folder was recorded");
    }

    #[test]
    fn the_launchers_own_folder_is_retried_by_its_marker_only() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let state_file = abs(&dir, STATE_FILE);
        let root = abs(&dir, "UnrealTournament99");
        prepare_fresh_root(&state_file, &root).unwrap();
        assert_eq!(
            fs::read_to_string(root.join(DOWNLOADS).join(MARKER)).unwrap(),
            MARKER_TEXT
        );
        fs::create_dir_all(staging_dir(&root).join("Maps")).unwrap();
        // A tree whose deletion stopped part-way is a leftover of its own.
        fs::create_dir_all(retired_dir(&root).join("Maps")).unwrap();
        // Picked again: the marker shows it is ours.
        assert!(check_fresh_root(&root).is_ok());
        prepare_fresh_root(&state_file, &root).unwrap();

        // The same leftovers without the marker are the player's, even in a
        // root the state names.
        let earlier = abs(&dir, "Earlier");
        fs::create_dir_all(earlier.join(DOWNLOADS)).unwrap();
        fs::create_dir_all(staging_dir(&earlier)).unwrap();
        let before = snapshot(&earlier);
        state::update(&state_file, |s| *s = pending(&earlier)).unwrap();
        assert!(check_fresh_root(&earlier).is_err());
        assert!(prepare_fresh_root(&state_file, &earlier).is_err());
        assert_eq!(snapshot(&earlier), before);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_leftover_folder_is_not_the_launchers() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        prepare_fresh_root(&abs(&dir, STATE_FILE), &root).unwrap();
        let elsewhere = abs(&dir, "elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("mine.txt"), b"mine").unwrap();
        std::os::unix::fs::symlink(&elsewhere, staging_dir(&root)).unwrap();

        let err = check_fresh_root(&root).unwrap_err();
        assert!(err.contains("beside game.new"), "{err}");
        assert_eq!(fs::read(elsewhere.join("mine.txt")).unwrap(), b"mine");
    }

    /// An install the launcher made, with a settings backup, a previous
    /// build set aside by an update, a file in kept and a download, whose
    /// `game` folder the player then deleted. Returns (root, state file).
    fn game_deleted(dir: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let root = crate::ut99::boundary_tests::installed(dir.path());
        let state_file = abs(dir, STATE_FILE);
        fs::create_dir_all(root.join(DOWNLOADS)).unwrap();
        fs::write(owner::marker_path(&root), MARKER_TEXT).unwrap();
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(installed_from(&crate::ut99::boundary_tests::record()));
        })
        .unwrap();
        switch_backup(
            &state_file,
            &root,
            ncp_host::ut99::backup::Reason::CleanReinstall,
            |_| None,
            |_| false,
        )
        .unwrap()
        .expect("a backup");
        COMMITTED.store(false, Ordering::Release);
        build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            |staging| Ok(staged(staging, &GAME_FILES)),
            |_| {},
        )
        .unwrap();
        let kept = kept_dir(&root).join("v469f-rc7").join("System");
        fs::create_dir_all(&kept).unwrap();
        fs::write(kept.join("Mine.ini"), b"[Mine]").unwrap();
        fs::write(root.join(DOWNLOADS).join("patch.zip"), b"zip").unwrap();
        fs::remove_dir_all(game_dir(&root)).unwrap();
        (root, state_file)
    }

    /// Everything in `root` but `game`, with each file's bytes.
    fn beside_game(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        snapshot(root)
            .into_iter()
            .filter(|(path, _)| !path.starts_with(game_dir(root)))
            .collect()
    }

    /// The player deleted only the `game` folder: the tab says to install
    /// there again, and Install does. The previous build, its note, kept,
    /// the backups and the downloads stay as they were; the previous build
    /// can still be restored and the backup is still listed.
    #[test]
    fn install_goes_into_the_launchers_folder_whose_game_was_deleted() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = game_deleted(&dir);
        assert!(root.join(OLD_NOTE).is_file(), "the switch wrote its note");
        let before = beside_game(&root);
        let status = current_status_with(&state_file, None, None, |_| false).unwrap();
        assert_eq!(status.refused.as_deref(), Some(gone(&root).as_str()));

        let state = state::read(&state_file).unwrap();
        let settled = settle_root(&state_file, state, None, false, |_| false).unwrap();
        assert!(matches!(
            settled,
            Settled::Work {
                first_install: true,
                ..
            }
        ));
        COMMITTED.store(false, Ordering::Release);
        build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            |staging| Ok(staged(staging, &GAME_FILES)),
            |_| {},
        )
        .unwrap();

        assert!(game_dir(&root).join(RECORD_FILE).is_file());
        assert_eq!(
            beside_game(&root),
            before,
            "nothing beside the game changed"
        );
        assert_eq!(ncp_host::ut99::backup::list(&root).unwrap().len(), 1);
        let status = current_status_with(&state_file, None, None, |_| false).unwrap();
        assert!(
            status.can_revert,
            "the previous build can still be restored"
        );
        assert!(previous_build_now(&root).unwrap().is_some());
    }

    /// The same folders without the launcher's marker are the player's: the
    /// folder is refused and nothing in it changes.
    #[test]
    fn the_same_folders_without_the_marker_are_refused() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = game_deleted(&dir);
        fs::remove_file(owner::marker_path(&root)).unwrap();
        let before = snapshot(&root);
        let err = check_fresh_root(&root).unwrap_err();
        assert!(err.contains("isn't empty"), "{err}");
        assert!(prepare_fresh_root(&state_file, &root).is_err());
        assert_eq!(snapshot(&root), before);
    }

    /// In the launcher's folder, a link under one of those names, or a
    /// previous build the launcher did not make, is refused by name and
    /// left as it is.
    #[cfg(unix)]
    #[test]
    fn a_linked_or_foreign_leftover_in_the_launchers_folder_is_refused() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = game_deleted(&dir);
        for name in ["kept", "backups", "game.old"] {
            let elsewhere = abs(&dir, &format!("elsewhere-{name}"));
            fs::rename(root.join(name), &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, root.join(name)).unwrap();
            let before = snapshot(&elsewhere);
            let err = check_fresh_root(&root).unwrap_err();
            assert!(err.contains(&format!("beside {name} ")), "{err}");
            assert!(prepare_fresh_root(&state_file, &root).is_err());
            assert_eq!(snapshot(&elsewhere), before, "{name}");
            fs::remove_file(root.join(name)).unwrap();
            fs::rename(&elsewhere, root.join(name)).unwrap();
        }
        assert!(check_fresh_root(&root).is_ok());
        fs::remove_file(old_dir(&root).join(RECORD_FILE)).unwrap();
        let err = check_fresh_root(&root).unwrap_err();
        assert!(err.contains("beside game.old "), "{err}");
    }

    #[test]
    fn network_shares_and_device_paths_are_refused() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for path in [
            r"\\server\share\UT99",
            "//server/share/UT99",
            r"\\?\UNC\server\share\UT99",
            r"\\.\C:\UT99",
            r"\\.\PhysicalDrive0",
            r"\\?\Volume{0b3f6f8a-0000-0000-0000-100000000000}\UT99",
        ] {
            let err = check_fresh_root(Path::new(path)).unwrap_err();
            assert!(err.contains("network share"), "{path}: {err}");
        }
        for path in [
            r"\\?\C:\UT99",
            r"C:\Users\p\AppData\Local\UnrealTournament99",
            "/home/p/UnrealTournament99",
        ] {
            assert!(!is_share_or_device(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn fresh_root_refuses_non_empty_file_relative_and_ut4() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        fs::write(abs(&dir, "notes.txt"), b"x").unwrap();
        assert!(check_fresh_root(dir.path())
            .unwrap_err()
            .contains("isn't empty"));
        // Even in a root the launcher made, a file of the player's is never a
        // leftover.
        fs::create_dir_all(abs(&dir, DOWNLOADS)).unwrap();
        fs::write(owner::marker_path(dir.path()), MARKER_TEXT).unwrap();
        assert!(check_fresh_root(dir.path()).is_err());
        assert!(check_fresh_root(&abs(&dir, "notes.txt")).is_err());
        assert!(check_fresh_root(Path::new("UnrealTournament99")).is_err());

        let ut4 = abs(&dir, "UnrealTournament");
        let win64 = ut4.join("Engine").join("Binaries").join("Win64");
        fs::create_dir_all(&win64).unwrap();
        fs::write(win64.join("UE4-Win64-Shipping.exe"), b"fake").unwrap();
        fs::create_dir_all(ut4.join("UnrealTournament").join("Content").join("Paks")).unwrap();
        let err = check_fresh_root(&ut4.join("UT99")).unwrap_err();
        assert!(err.contains("UT4 install"), "{err}");
    }

    #[test]
    fn default_root_is_in_the_players_own_folder() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            default_root(Path::new("/base")),
            Path::new("/base/UnrealTournament99")
        );
        let profile = || Some(OsString::from(r"C:\Users\p"));
        assert_eq!(
            per_user_base(Some(OsString::from(r"C:\Users\p\AppData\Local")), profile()),
            PathBuf::from(r"C:\Users\p\AppData\Local")
        );
        // Without the variable, under the profile folder.
        assert_eq!(
            per_user_base(Some(OsString::new()), profile()),
            PathBuf::from(r"C:\Users\p").join("AppData").join("Local")
        );
        // Neither: a relative path, which the fresh check refuses.
        let nowhere = default_root(&per_user_base(None, None));
        assert!(check_fresh_root(&nowhere).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn default_base_on_windows_is_local_app_data() {
        let local = std::env::var_os("LOCALAPPDATA").expect("Windows sets LOCALAPPDATA");
        assert_eq!(default_base(), PathBuf::from(local));
    }

    #[test]
    fn exe_is_in_system_for_both_architectures() {
        let game = Path::new("/root/game");
        let mut rec = record(&["System/UnrealTournament.exe", "System/Core.dll"]);
        for arch in [Arch::WindowsAmd64, Arch::WindowsX86] {
            rec.arch = arch;
            assert_eq!(
                game_exe(game, &rec).unwrap(),
                game.join("System").join("UnrealTournament.exe")
            );
        }
        assert!(game_exe(game, &record(&["System/Core.dll"])).is_err());
    }

    #[test]
    fn prune_keeps_current_previous_and_the_image() {
        let current = patch_file_name("v469f-rc7", Arch::WindowsAmd64, &digest(1));
        let previous = patch_file_name("v469e", Arch::WindowsX86, &digest(2));
        let stale = patch_file_name("v469d", Arch::WindowsX86, &digest(3));
        let partial = format!(
            "{}.part",
            patch_file_name("v469d", Arch::WindowsAmd64, &digest(4))
        );
        let keep = vec![current.clone(), previous.clone()];
        let names: Vec<String> = vec![
            current.clone(),
            previous,
            stale.clone(),
            partial.clone(),
            format!("{current}.part"),
            "UT_GOTY_CD1-e184984ca88f.iso".into(),
            "UT_GOTY_CD1-e184984ca88f.iso.part".into(),
            "preset-0123456789abcdef.zip".into(),
            "preset-fedcba9876543210.zip.part".into(),
            runtime_files_name(&digest(5)),
            // Not named as the launcher names its downloads.
            "photos.zip".into(),
            "photos.zip.part".into(),
            "v469d-c.zip".into(),
            "preset-0123.zip".into(),
            "Backup-windows-amd64-NOTHEXNOTHEX.zip".into(),
            "-windows-x86-010101010101.zip".into(),
        ];
        assert_eq!(
            patches_to_prune(names.iter().map(String::as_str), &keep),
            vec![
                stale,
                partial,
                "preset-0123456789abcdef.zip".to_string(),
                "preset-fedcba9876543210.zip.part".to_string(),
                runtime_files_name(&digest(5)),
            ]
        );
        assert_eq!(
            preset_file_name(&digest(0xab)),
            "preset-abababababababab.zip"
        );
    }

    #[test]
    fn prune_leaves_every_file_of_the_players_alone() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let downloads = root.join(DOWNLOADS);
        fs::create_dir_all(&downloads).unwrap();
        let current = patch_file_name("v469f-rc7", Arch::WindowsAmd64, &digest(1));
        let stale = patch_file_name("v469f-rc6", Arch::WindowsAmd64, &digest(2));
        let players = [
            "photos.zip",
            "photos.zip.part",
            "v469f-backup.zip",
            "preset-mine.zip",
            MARKER,
        ];
        for name in [current.as_str(), stale.as_str()]
            .into_iter()
            .chain(players)
        {
            fs::write(downloads.join(name), name.as_bytes()).unwrap();
        }

        prune_downloads(&root, &downloads, current.clone());
        assert!(downloads.join(&current).is_file());
        assert!(!downloads.join(&stale).exists());
        for name in players {
            assert_eq!(
                fs::read(downloads.join(name)).unwrap(),
                name.as_bytes(),
                "{name}"
            );
        }
    }

    /// A manifest offering `redist` as the runtime installer.
    fn manifest_with_installer(redist: Option<&Artifact>) -> Ut99Manifest {
        let stable = ncp_manifest::ut99::Build {
            tag: "v469f-rc7".to_string(),
            windows_amd64: Some(Artifact {
                url: "https://example.test/patch".to_string(),
                sha256: digest(1),
                size_bytes: 1,
            }),
            windows_x86: None,
            preset: None,
            preset_settings: None,
            windows_amd64_tree: None,
            windows_x86_tree: None,
        };
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-17T00:00:00Z",
            "expires_at": "2027-03-17T00:00:00Z",
            "sequence": 1,
            "min_launcher_version": "1.0.0",
            "base_game": { "urls": ["https://example.test/iso"], "sha256": digest(9).to_string(), "size_bytes": 1 },
            "stable": stable,
            "vc_redist_amd64": redist,
        }))
        .unwrap()
    }

    #[test]
    fn the_runtime_needed_before_the_build_must_be_on_offer_and_trusted() {
        let approved = Artifact {
            url: "https://example.test/VC_redist.x64.exe".to_string(),
            sha256: Sha256Digest::from_hex(vcruntime::APPROVED_INSTALLERS[0]).unwrap(),
            size_bytes: 25_000_000,
        };
        let manifest = manifest_with_installer(Some(&approved));
        assert_eq!(installer_before_build(&manifest), Ok(&approved));

        let err = installer_before_build(&manifest_with_installer(None)).unwrap_err();
        assert!(err.contains("32-bit"), "{err}");
        let unknown = Artifact {
            sha256: digest(4),
            ..approved
        };
        let err = installer_before_build(&manifest_with_installer(Some(&unknown))).unwrap_err();
        assert!(err.contains("Update the launcher"), "{err}");
    }

    #[test]
    fn a_runtime_that_was_not_installed_before_the_build_says_what_to_do() {
        // A cancel is reported as one.
        assert_eq!(runtime_failed_before_build("cancelled"), "cancelled");
        let declined = runtime_failed_before_build(&vcruntime::VcError::Declined.to_string());
        assert!(declined.contains("declined"), "{declined}");
        assert!(declined.contains("downloads are kept"), "{declined}");
        assert!(declined.contains("Try again"), "{declined}");
        assert!(declined.contains("32-bit box"), "{declined}");
    }

    #[test]
    fn patch_names_differ_by_tag_arch_and_digest_and_are_safe() {
        let a = patch_file_name("v469f/rc7", Arch::WindowsAmd64, &digest(1));
        assert_eq!(a, "v469f_rc7-windows-amd64-010101010101.zip");
        assert_ne!(
            a,
            patch_file_name("v469f/rc7", Arch::WindowsX86, &digest(1))
        );
        assert_ne!(
            a,
            patch_file_name("v469f/rc7", Arch::WindowsAmd64, &digest(2))
        );
    }

    #[test]
    fn space_arithmetic_and_refusal() {
        let tree = tree_estimate(650, 100);
        assert_eq!(tree, 950);
        assert_eq!(space_before_download(30, tree), 980 + HEADROOM);
        assert!(check_space(None, u64::MAX, "x").is_ok());
        assert!(check_space(Some(5), 5, "x").is_ok());
        assert!(check_space(Some(4), 5, "building UT99")
            .unwrap_err()
            .contains("building UT99"));
    }

    #[test]
    fn an_earlier_build_left_in_the_root_counts_as_space_it_frees() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(staging_dir(root).join("Maps")).unwrap();
        fs::write(staging_dir(root).join("Maps/A.unr"), vec![0; 300]).unwrap();
        fs::write(staging_dir(root).join("B.u"), vec![0; 20]).unwrap();
        fs::create_dir_all(retired_dir(root)).unwrap();
        fs::write(retired_dir(root).join("C.u"), vec![0; 5]).unwrap();
        // The game in use and the downloads are not freed.
        fs::create_dir_all(game_dir(root)).unwrap();
        fs::write(game_dir(root).join("D.u"), vec![0; 1000]).unwrap();
        fs::create_dir_all(root.join(DOWNLOADS)).unwrap();
        fs::write(root.join(DOWNLOADS).join("x.zip"), vec![0; 1000]).unwrap();
        assert_eq!(reclaimable(root), 325);
        // A link in it is not followed.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(game_dir(root), staging_dir(root).join("Linked")).unwrap();
            assert_eq!(reclaimable(root), 325);
        }
        // Credited for the build only: the downloads need real free space.
        assert!(
            check_space_before_download(Some(HEADROOM + 400), reclaimable(root), 400, 100).is_ok()
        );
        assert!(check_space_before_download(Some(HEADROOM + 400), 0, 400, 100).is_err());
    }

    /// A large earlier build waiting to be deleted is deleted only after the
    /// downloads, so it can't make room for them.
    #[test]
    fn a_large_staged_tree_does_not_make_room_for_the_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(staging_dir(root)).unwrap();
        // 3 GB that takes no disk: only the length is counted.
        fs::File::create(staging_dir(root).join("Big.u"))
            .unwrap()
            .set_len(3_000_000_000)
            .unwrap();
        assert_eq!(reclaimable(root), 3_000_000_000);
        let patch_left = 50_000_000;
        let tree = tree_estimate(650_000_000, patch_left);

        // Less real free space than the patch download and headroom need.
        assert_eq!(
            check_space_before_download(Some(300_000_000), reclaimable(root), patch_left, tree)
                .unwrap_err(),
            "not enough free space on that drive — downloading UT99 needs ~0.6 GB, have 0.3 GB. Free up space and try again."
        );
        // Room for the downloads; the build fits once the old tree is gone.
        assert!(check_space_before_download(
            Some(1_000_000_000),
            reclaimable(root),
            patch_left,
            tree
        )
        .is_ok());
        // Without the old tree the build does not fit.
        assert_eq!(
            check_space_before_download(Some(1_000_000_000), 0, patch_left, tree).unwrap_err(),
            "not enough free space on that drive — downloading and building UT99 needs ~1.4 GB, have 1.0 GB. Free up space and try again."
        );
        assert!(check_space_before_download(None, 0, u64::MAX, u64::MAX).is_ok());
    }

    /// A local HTTP server answering each connection, in turn, with the next
    /// raw reply and then closing it. Returns its address and, when joined,
    /// the head of each request it got.
    fn serve(replies: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            replies
                .into_iter()
                .map(|reply| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        stream.read_exact(&mut byte).unwrap();
                        head.push(byte[0]);
                    }
                    stream.write_all(&reply).unwrap();
                    stream.flush().unwrap();
                    // The client writes what it got before it sees the close.
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    String::from_utf8(head).unwrap().to_ascii_lowercase()
                })
                .collect()
        });
        (base, server)
    }

    fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut reply =
            format!("HTTP/1.1 {status}\r\nConnection: close\r\n{headers}\r\n").into_bytes();
        reply.extend_from_slice(body);
        reply
    }

    fn image_download(dir: &Path, bytes: &[u8]) -> Download {
        Download {
            sha256: {
                let signed = dir.join("signed");
                fs::write(&signed, bytes).unwrap();
                tauri::async_runtime::block_on(ncp_net::hash_file(&signed, |_, _| {})).unwrap()
            },
            size: bytes.len() as u64,
            path: dir.join("image.iso"),
            download_phase: "download_image",
            verify_phase: "verify_image",
        }
    }

    /// When every mirror fails, the partial the last one left stays, and the
    /// next try resumes from it.
    #[test]
    fn a_failed_last_mirror_keeps_the_partial_for_the_next_try() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let bytes: Vec<u8> = (0..100u8).collect();
        let image = image_download(dir.path(), &bytes);
        let client = ncp_net::Client::new().unwrap();

        // The first mirror refuses; the last one breaks off after 40 bytes.
        let (base, server) = serve(vec![
            reply("404 Not Found", "Content-Length: 0\r\n", b""),
            reply("200 OK", "Content-Length: 100\r\n", &bytes[..40]),
        ]);
        let urls = [format!("{base}/a"), format!("{base}/b")];
        let failed =
            tauri::async_runtime::block_on(image.fetch_from_mirrors(&urls, &client, |_, _, _| {}));
        assert!(failed.is_err());
        server.join().unwrap();
        assert_eq!(fs::read(image.part()).unwrap(), &bytes[..40]);
        assert_eq!(image.left(), 60);

        // The next try asks the first mirror for the rest only.
        let (base, server) = serve(vec![reply(
            "206 Partial Content",
            "Content-Length: 60\r\nContent-Range: bytes 40-99/100\r\n",
            &bytes[40..],
        )]);
        let urls = [format!("{base}/a")];
        tauri::async_runtime::block_on(image.fetch_from_mirrors(&urls, &client, |_, _, _| {}))
            .unwrap();
        let heads = server.join().unwrap();
        assert!(heads[0].contains("range: bytes=40-"), "{heads:?}");
        assert_eq!(fs::read(&image.path).unwrap(), bytes);
        assert!(!image.part().exists());
    }

    /// A mirror sending more bytes than signed proves its partial wrong: it
    /// is dropped, not resumed.
    #[test]
    fn a_mirror_sending_too_much_drops_the_partial() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let bytes: Vec<u8> = (0..100u8).collect();
        let image = image_download(dir.path(), &bytes);
        let client = ncp_net::Client::new().unwrap();
        let too_much = [bytes.as_slice(), b"extra"].concat();
        let (base, server) = serve(vec![reply("200 OK", "", &too_much)]);
        let urls = [format!("{base}/a")];
        let failed =
            tauri::async_runtime::block_on(image.fetch_from_mirrors(&urls, &client, |_, _, _| {}));
        assert!(failed.is_err());
        server.join().unwrap();
        assert!(!image.part().exists());
        assert!(!image.path.exists());
    }

    /// Cancel ends a game download at once while its server sends nothing,
    /// before the headers and after the first bytes: the install slot is
    /// free again right away, the bytes that came stay, and the next try
    /// finishes from them.
    #[test]
    fn a_cancel_ends_a_stalled_download_at_once_and_the_next_try_finishes() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use crate::ut99::stalled::{self, BODY};
        use std::time::{Duration, Instant};
        let _flags = flags();
        let _turn = slot_turn();
        for (stall, kept) in stalled::STALLS {
            let dir = tempfile::tempdir().unwrap();
            let image = image_download(dir.path(), BODY);
            let part = image.part();
            let (base, served) = stall();
            let installing = Installing::start();
            let waiting = stalled::started(move || {
                let slot = InstallSlot::claim().unwrap();
                let client = ncp_net::Client::new().unwrap();
                let urls = [format!("{base}/image")];
                let done = tauri::async_runtime::block_on(image.fetch_from_mirrors(
                    &urls,
                    &client,
                    |_, _, _| {},
                ));
                drop(slot);
                (done, image)
            });
            stalled::until_served(&served, 1, Duration::from_secs(10));
            stalled::until_len(&part, kept, Duration::from_secs(10));
            let asked = Instant::now();
            assert!(ut99_cancel());
            let ((done, image), _) = waiting
                .recv_timeout(Duration::from_secs(1))
                .expect("the cancel did not end the download");
            assert!(asked.elapsed() < Duration::from_secs(1));
            assert_eq!(done, Err("cancelled".to_string()));
            drop(installing);
            drop(InstallSlot::claim().expect("the slot is free after the cancel"));
            assert_eq!(fs::metadata(&part).map_or(0, |m| m.len()), kept);

            let _retry = Installing::start();
            let (base, _) = stalled::resuming(kept as usize);
            let urls = [format!("{base}/image")];
            let client = ncp_net::Client::new().unwrap();
            tauri::async_runtime::block_on(image.fetch_from_mirrors(&urls, &client, |_, _, _| {}))
                .unwrap();
            assert_eq!(fs::read(&image.path).unwrap(), BODY);
        }
    }

    #[test]
    fn status_reflects_state_and_recovery() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = Ut99State {
            install_path: Some(PathBuf::from("/games/UnrealTournament99")),
            installed_build: Some(installed_from(&record(&[]))),
            testing_channel: true,
            ..Ut99State::default()
        };
        let finished = Recovered {
            recovery: Recovery::Finished(Operation::Switch),
            ..Recovered::NOTHING
        };
        let recovered = recovery_sentence(&finished, Path::new("/d"), false);
        let s = build_status(
            &state,
            Path::new("/d"),
            false,
            true,
            recovered,
            Remedy::Nothing,
        );
        assert_eq!(s.install_path.as_deref(), Some("/games/UnrealTournament99"));
        assert_eq!(
            s.installed,
            Some(Ut99Installed {
                tag: "v469f-rc7".to_string(),
                arch: Arch::WindowsAmd64,
                weak_frame_limiter: true,
            })
        );
        assert!(s.testing_channel && s.can_revert && !s.prefer_32bit && !s.busy);
        assert!(s.recovered.as_deref().unwrap().contains("finished"));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["installed"]["arch"], "windows-amd64");
        assert!(recovery_sentence(&Recovered::NOTHING, Path::new("/d"), false).is_none());
    }

    /// After a recovered Reinstall the tab says where the player's files
    /// are: only demos and screenshots moved, everything else is in the
    /// previous build. After an update it does not promise every file is in
    /// the new build.
    #[test]
    fn a_recovered_switch_says_where_the_files_are() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let finished = Recovered {
            recovery: Recovery::Finished(Operation::Switch),
            ..Recovered::NOTHING
        };
        let reinstall = recovery_sentence(&finished, Path::new("/d"), true).unwrap();
        assert!(reinstall.contains("Reinstall"), "{reinstall}");
        assert!(
            reinstall.contains("still in the previous build"),
            "{reinstall}"
        );
        let update = recovery_sentence(&finished, Path::new("/d"), false).unwrap();
        assert!(update.contains("kept folder"), "{update}");
        for text in [&reinstall, &update] {
            assert!(!text.contains("all in the new build"), "{text}");
        }
    }

    /// What the PG files part of an Update moved in: `placed` where no file
    /// was, and `failed` downloads that failed every try.
    fn moved_in(placed: &[&str], failed: &[&str]) -> ncp_host::ut99::content::Downloaded {
        ncp_host::ut99::content::Downloaded {
            placed: placed.iter().map(|p| (*p).to_string()).collect(),
            failed: failed
                .iter()
                .map(|p| ((*p).to_string(), "404".to_string()))
                .collect(),
            ..Default::default()
        }
    }

    /// Map A went in, then the Update stopped on map B: cancelled by the
    /// player, or B failed every download try. The result names A, in the
    /// words Repair uses, with why it stopped. A cancel that moved nothing
    /// stays the bare word the tab looks for.
    #[test]
    fn an_update_that_did_not_get_everything_names_what_went_in() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let a = moved_in(&["Maps/CTF-A.unr"], &[]);
        assert_eq!(
            files_step_text("Update", Err("cancelled".into()), &a),
            Err("Update was cancelled. Before it stopped, Update put PG's copy of Maps\\CTF-A.unr into the game.".to_string())
        );
        assert_eq!(
            files_step_text("Update", Err("cancelled".into()), &moved_in(&[], &[])),
            Err("cancelled".to_string())
        );
        let b_failed = moved_in(&["Maps/CTF-A.unr"], &["Maps/CTF-B.unr"]);
        let left = ncp_host::ut99::content::Totals {
            files_missing: 1,
            maps_missing: 1,
            absent: vec!["Maps/CTF-B.unr".into()],
            ..Default::default()
        };
        assert_eq!(
            files_step_text("Update", Ok(left), &b_failed),
            Ok(Some("Update put PG's copy of Maps\\CTF-A.unr into the game. 1 PG map couldn't be downloaded. Click Check for updates to try again.".to_string()))
        );
        let stop = "Couldn't get PG's files: disk error. Click Check for updates to try again.";
        assert_eq!(
            files_step_text("Install", Err(stop.into()), &a),
            Ok(Some(format!(
                "{stop} Before it stopped, Install put PG's copy of Maps\\CTF-A.unr into the game."
            )))
        );
        // Everything in: nothing to say.
        assert_eq!(
            files_step_text("Update", Ok(Default::default()), &a),
            Ok(None)
        );
    }

    /// An Install whose PG files step was cancelled before anything went in
    /// says so in a sentence naming the button, never the bare word; one
    /// that moved files keeps naming them.
    #[test]
    fn a_cancelled_install_that_put_nothing_in_says_so() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let nothing = files_step_text("Install", Err("cancelled".into()), &moved_in(&[], &[]));
        assert_eq!(
            after_build_files_note("Install", nothing).as_deref(),
            Some("Install was cancelled. None of PG's maps and files were put into the game.")
        );
        let some = files_step_text(
            "Install",
            Err("cancelled".into()),
            &moved_in(&["Maps/CTF-A.unr"], &[]),
        );
        assert_eq!(
            after_build_files_note("Install", some).as_deref(),
            Some("Install was cancelled. Before it stopped, Install put PG's copy of Maps\\CTF-A.unr into the game.")
        );
        assert_eq!(after_build_files_note("Install", Ok(None)), None);
    }

    /// A going back from a clean reinstall finished by the recovery names
    /// only the places it put files: the kept folder it used, the game for
    /// demos and screenshots, and nothing when no file of the player's was
    /// in the clean tree.
    #[test]
    fn a_recovered_going_back_names_only_where_files_went() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = Path::new("/games/UT99");
        let folder = root.join("kept").join("v469f-clean-reinstall-1");
        let went_back = |carried, kept_in: Option<&PathBuf>| {
            let recovered = Recovered {
                recovery: Recovery::Finished(Operation::Revert),
                carried,
                kept_in: kept_in.cloned(),
            };
            recovery_sentence(&recovered, root, true).unwrap()
        };
        let both = went_back(1, Some(&folder));
        let shown = Path::new("kept").join("v469f-clean-reinstall-1");
        assert!(both.contains(&shown.display().to_string()), "{both}");
        assert!(
            both.contains("demos and screenshots are in the game"),
            "{both}"
        );
        assert!(both.contains("Open folder"), "{both}");
        let kept_only = went_back(0, Some(&folder));
        assert!(
            kept_only.contains(&shown.display().to_string()),
            "{kept_only}"
        );
        assert!(!kept_only.contains("demos"), "{kept_only}");
        let carried_only = went_back(2, None);
        assert!(!carried_only.contains("kept"), "{carried_only}");
        assert!(carried_only.contains("in the game"), "{carried_only}");
        let nothing = went_back(0, None);
        assert_eq!(
            nothing,
            "Going back to the previous build was interrupted and has now been finished."
        );
    }

    /// The cancel flags are process-wide: every test that reaches a cancel
    /// check takes turns through this lock, and starts with no cancel taken,
    /// whatever an earlier test left behind.
    static FLAGS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn flags() -> std::sync::MutexGuard<'static, ()> {
        let guard = FLAGS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        CANCEL.store(false, Ordering::Relaxed);
        COMMITTED.store(false, Ordering::Release);
        guard
    }

    /// Cancel is taken only before the install's point of no return; once
    /// the switch has begun it is refused, and a cancel that came first stops
    /// the commit.
    #[test]
    fn cancel_is_taken_only_before_the_switch() {
        let _flags = flags();
        assert!(!ut99_cancel(), "no install runs");
        let installing = Installing::start();
        assert!(cancellable());
        commit().unwrap();
        assert!(!cancellable());
        assert!(!ut99_cancel(), "past the point of no return");
        drop(installing);

        let installing = Installing::start();
        assert!(ut99_cancel());
        assert_eq!(commit().unwrap_err(), "cancelled");
        drop(installing);
        assert!(!INSTALLING.load(Ordering::Acquire));
    }

    #[test]
    fn only_the_64bit_build_needing_the_installer_is_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir_all(game.join("System")).unwrap();
        let status = |arch, system| {
            let mut built = record(&[]);
            built.arch = arch;
            let state = Ut99State {
                installed_build: Some(installed_from(&built)),
                ..Ut99State::default()
            };
            let remedy = runtime_remedy(&game, arch, system);
            build_status(&state, Path::new("/d"), false, false, None, remedy)
        };
        assert!(status(Arch::WindowsAmd64, Some(RuntimeState::Missing)).vc_runtime_missing);
        assert!(status(Arch::WindowsAmd64, Some(RuntimeState::TooOld)).vc_runtime_missing);
        assert!(!status(Arch::WindowsAmd64, Some(RuntimeState::Ok)).vc_runtime_missing);
        assert!(!status(Arch::WindowsAmd64, None).vc_runtime_missing);
        // Under Wine the files go next to the game; there is no installer.
        assert!(!status(Arch::WindowsAmd64, Some(RuntimeState::WineBuiltin)).vc_runtime_missing);
        assert!(!status(Arch::WindowsX86, Some(RuntimeState::Missing)).vc_runtime_missing);
        let none = build_status(
            &Ut99State::default(),
            Path::new("/d"),
            false,
            false,
            None,
            Remedy::Installer,
        );
        assert!(!none.vc_runtime_missing);
    }

    #[test]
    fn reset_is_refused_while_the_install_slot_is_taken_or_the_game_runs() {
        let _turn = slot_turn();
        let held = InstallSlot::claim().unwrap();
        let err = claim_for_reset(|| false).err().unwrap();
        assert!(err.contains("busy with UT99"), "{err}");
        // The game is not even looked for while the slot is taken.
        assert!(claim_for_reset(|| panic!("looked for the game")).is_err());
        drop(held);
        let err = claim_for_reset(|| true).err().unwrap();
        assert!(err.contains("Close Unreal Tournament"), "{err}");
        // A refusal leaves the slot free.
        drop(claim_for_reset(|| false).unwrap());
    }

    /// The command that started a build worker is gone (its future dropped,
    /// its handle of the slot with it) while the worker still runs: no other
    /// command can claim the install slot until the worker is done.
    #[test]
    fn a_build_worker_keeps_the_install_slot_after_its_command_is_gone() {
        let _turn = slot_turn();
        let slot = InstallSlot::claim().unwrap();
        let (started, is_started) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let worker = on_worker(&slot, move |_held| {
            started.send(()).unwrap();
            wait.recv().unwrap();
        });
        is_started.recv().unwrap();
        drop(slot);
        assert!(InstallSlot::claim().is_err());
        go.send(()).unwrap();
        tauri::async_runtime::block_on(worker).unwrap();
        drop(InstallSlot::claim().unwrap());
    }

    #[test]
    fn reset_uses_the_preset_of_the_installed_builds_tag() {
        let artifact = |fill| Artifact {
            url: format!("https://example.test/{fill}"),
            sha256: digest(fill),
            size_bytes: 1,
        };
        let build = |tag: &str, preset| ncp_manifest::ut99::Build {
            tag: tag.to_string(),
            windows_amd64: Some(artifact(1)),
            windows_x86: None,
            preset,
            preset_settings: None,
            windows_amd64_tree: None,
            windows_x86_tree: None,
        };
        let manifest: Ut99Manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-17T00:00:00Z",
            "expires_at": "2027-03-17T00:00:00Z",
            "sequence": 1,
            "min_launcher_version": "1.0.0",
            "base_game": { "urls": ["https://example.test/iso"], "sha256": digest(9).to_string(), "size_bytes": 1 },
            "stable": build("v469f-rc7", Some(artifact(2))),
            "testing": build("v469f-rc8", None),
        }))
        .unwrap();
        assert_eq!(preset_for(&manifest, "v469f-rc7"), Some(&artifact(2)));
        // The installed build has no preset, or is no longer offered.
        assert_eq!(preset_for(&manifest, "v469f-rc8"), None);
        assert_eq!(preset_for(&manifest, "v469e"), None);
    }

    #[test]
    fn runtime_remedy_for_each_build_and_system_folder() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir_all(game.join("System")).unwrap();
        let wine = Some(RuntimeState::WineBuiltin);
        assert_eq!(
            runtime_remedy(&game, Arch::WindowsAmd64, wine),
            Remedy::GameFiles
        );
        assert_eq!(
            runtime_remedy(&game, Arch::WindowsX86, wine),
            Remedy::Nothing
        );
        // A copy next to the game that can't be read as a runtime is replaced.
        fs::write(game.join("System").join("msvcp140.dll"), b"MZ").unwrap();
        assert_eq!(
            runtime_remedy(&game, Arch::WindowsAmd64, Some(RuntimeState::Ok)),
            Remedy::GameFiles
        );
        assert_eq!(
            runtime_files_name(&digest(0xab)),
            "vc-runtime-abababababab.zip"
        );
    }

    #[test]
    fn recover_with_nothing_pending_syncs_the_live_build() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        fs::create_dir_all(game_dir(&root)).unwrap();
        record(&["System/UnrealTournament.exe"])
            .save(&game_dir(&root))
            .unwrap();
        let state_file = abs(&dir, STATE_FILE);
        state::update(&state_file, |s| s.install_path = Some(root.clone())).unwrap();

        assert_eq!(recover_and_sync(&state_file, &root).unwrap(), None);
        let state = state::read(&state_file).unwrap();
        assert_eq!(state.installed_build.unwrap().tag, "v469f-rc7");
    }

    #[test]
    fn options_write_leaves_other_state_alone() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let path = abs(&dir, STATE_FILE);
        let before = state::update(&path, |s| {
            s.highest_manifest_sequence = 7;
            s.install_path = Some(PathBuf::from("/games/UnrealTournament99"));
            s.installed_build = Some(installed_from(&record(&[])));
        })
        .unwrap();

        state::update(&path, |s| {
            s.testing_channel = true;
            s.prefer_32bit = true;
        })
        .unwrap();
        let expected = Ut99State {
            testing_channel: true,
            prefer_32bit: true,
            ..before
        };
        assert_eq!(state::read(&path).unwrap(), expected);
    }

    /// A pending root: recorded, no build installed.
    fn pending(root: &Path) -> Ut99State {
        Ut99State {
            install_path: Some(root.to_path_buf()),
            ..Ut99State::default()
        }
    }

    /// The launcher dies after the first install's switch and before it saves
    /// the build: the next status finds the game and records it.
    #[test]
    fn restart_between_switch_and_state_write_is_recovered_by_status() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let state_file = abs(&dir, STATE_FILE);
        prepare_fresh_root(&state_file, &root).unwrap();
        let staging = staging_dir(&root);
        fs::create_dir_all(staging.join("System")).unwrap();
        fs::write(staging.join("System").join("UnrealTournament.exe"), b"MZ").unwrap();
        // The 32-bit box selected this build.
        state::update(&state_file, |s| s.prefer_32bit = true).unwrap();
        BuildRecord {
            options: Some(BuildOptions {
                testing_channel: false,
                prefer_32bit: true,
            }),
            ..record(&["System/UnrealTournament.exe"])
        }
        .save(&staging)
        .unwrap();
        // A fresh root has no game yet: its marker is the proof, and the
        // build step's recovery runs there.
        assert_eq!(owner::check(&root), Ok(Owned::Prepared));
        assert_eq!(
            recover_owned(&root, || panic!("looked for the game")),
            Ok(Recovered::NOTHING)
        );
        boundary::with_closed_owned_game(
            &root,
            &crate::ut99::boundary_tests::Slot,
            &|_: &Path| false,
            Ownership::Root,
            switch,
        )
        .unwrap()
        .unwrap();
        // ... and the state write never happens.
        let mut expected = pending(&root);
        expected.prefer_32bit = true;
        assert_eq!(state::read(&state_file).unwrap(), expected);

        assert_eq!(recover_and_sync(&state_file, &root).unwrap(), None);
        let s = current_status(&state_file, None).unwrap();
        assert_eq!(s.installed.unwrap().tag, "v469f-rc7");
        // The recovered state keeps the box that selected the new build.
        assert!(state::read(&state_file).unwrap().prefer_32bit);
        assert_eq!(
            s.install_path.as_deref(),
            Some(root.to_string_lossy().as_ref())
        );
        // Now an update: a picked folder is ignored.
        let state = state::read(&state_file).unwrap();
        assert_eq!(
            choose(&state, Some(abs(&dir, "elsewhere")), abs(&dir, "d")),
            RootChoice::Update(root)
        );
    }

    /// A record whose boxes were both clear.
    fn plain_record() -> BuildRecord {
        BuildRecord {
            options: Some(BuildOptions::default()),
            ..record(&[])
        }
    }

    /// Ticking the 32-bit box, switching and going back must untick it, or
    /// the tab offers the 32-bit build again.
    #[test]
    fn going_back_puts_the_boxes_back_too() {
        let mut s = Ut99State {
            prefer_32bit: true,
            ..Ut99State::default()
        };
        went_back_to(&mut s, &plain_record());
        assert!(!s.prefer_32bit && !s.testing_channel);
        assert_eq!(s.installed_build, Some(installed_from(&plain_record())));
    }

    /// A 64-bit tree built before the boxes were recorded with it: going
    /// back to it must still untick the 32-bit box, or the tab offers the
    /// 32-bit build again.
    #[test]
    fn going_back_to_an_old_64bit_tree_unticks_the_32bit_box() {
        let mut s = Ut99State {
            testing_channel: true,
            prefer_32bit: true,
            ..Ut99State::default()
        };
        went_back_to(&mut s, &record(&[]));
        // The testing box cannot be told from such a tree and is left alone.
        assert!(s.testing_channel && !s.prefer_32bit);
        assert_eq!(s.installed_build, Some(installed_from(&record(&[]))));
    }

    #[test]
    fn going_back_to_an_old_32bit_tree_leaves_the_boxes_alone() {
        // It may be a machine that can only run the 32-bit build.
        let old = BuildRecord {
            arch: Arch::WindowsX86,
            ..record(&[])
        };
        let mut s = Ut99State::default();
        went_back_to(&mut s, &old);
        assert!(!s.testing_channel && !s.prefer_32bit);
    }

    /// Recovery that finishes an interrupted revert leaves the player on the
    /// previous build, so the boxes follow it; any other outcome leaves them.
    #[test]
    fn recovered_revert_puts_the_boxes_back_too() {
        let ticked = Ut99State {
            prefer_32bit: true,
            ..Ut99State::default()
        };
        let mut s = ticked.clone();
        sync_to(
            &mut s,
            &Recovery::Finished(Operation::Revert),
            &plain_record(),
            None,
        );
        assert!(!s.prefer_32bit);
        for recovery in [
            Recovery::Nothing,
            Recovery::Finished(Operation::Switch),
            Recovery::RolledBack(Operation::Revert),
        ] {
            let mut s = ticked.clone();
            sync_to(&mut s, &recovery, &plain_record(), None);
            assert!(s.prefer_32bit);
            assert_eq!(s.installed_build, Some(installed_from(&plain_record())));
        }
    }

    /// A crash after the revert finished (journal gone) but before the state
    /// was written: the state still names the 32-bit build, which now sits
    /// aside, and its box is still ticked.
    #[test]
    fn revert_that_crashed_before_the_state_write_puts_the_boxes_back() {
        let left = BuildRecord {
            arch: Arch::WindowsX86,
            sha256: digest(2),
            ..record(&[])
        };
        let stale = Ut99State {
            prefer_32bit: true,
            installed_build: Some(installed_from(&left)),
            ..Ut99State::default()
        };
        let mut s = stale.clone();
        sync_to(&mut s, &Recovery::Nothing, &plain_record(), Some(&left));
        assert!(!s.prefer_32bit);
        assert_eq!(s.installed_build, Some(installed_from(&plain_record())));

        // A staged tree that was never switched in is not a revert: the state
        // already names the tree in use.
        let mut s = Ut99State {
            prefer_32bit: true,
            installed_build: Some(installed_from(&plain_record())),
            ..Ut99State::default()
        };
        sync_to(&mut s, &Recovery::Nothing, &plain_record(), Some(&left));
        assert!(s.prefer_32bit);

        // A switch that crashed before its state write keeps the old tree as
        // game.old, so nothing sits aside.
        let mut s = stale;
        sync_to(&mut s, &Recovery::Nothing, &plain_record(), None);
        assert!(s.prefer_32bit);
    }

    /// A first install that crashed after its switch but before the state
    /// write still records the preset its tree names, and a later build's
    /// tree (which names none) does not clear it.
    #[test]
    fn recovery_records_the_preset_of_a_first_install() {
        let first = BuildRecord {
            preset: Some(digest(9)),
            ..plain_record()
        };
        let mut s = Ut99State::default();
        sync_to(&mut s, &Recovery::Nothing, &first, None);
        assert_eq!(s.preset_applied, Some(digest(9)));
        assert_eq!(s.installed_build, Some(installed_from(&first)));

        let update = BuildRecord {
            sha256: digest(3),
            ..plain_record()
        };
        sync_to(&mut s, &Recovery::Nothing, &update, None);
        assert_eq!(s.preset_applied, Some(digest(9)));
    }

    /// A tree's own record says where its settings came from, so the state
    /// follows it through a Reinstall without a preset, going back and
    /// recovery.
    #[test]
    fn the_settings_origin_follows_the_tree_in_use() {
        let from = |preset| BuildRecord {
            settings_from: Some(SettingsFrom { preset }),
            ..plain_record()
        };
        let mut s = Ut99State {
            preset_applied: Some(digest(9)),
            ..Ut99State::default()
        };
        // A clean reinstall whose manifest named no preset clears it.
        let clean = from(None);
        take_settings_origin(&mut s, &clean);
        assert_eq!(s.preset_applied, None);
        // Going back to the tree before it restores that tree's.
        went_back_to(&mut s, &from(Some(digest(9))));
        assert_eq!(s.preset_applied, Some(digest(9)));
        // A recovered revert, and a recovered switch, the same.
        sync_to(&mut s, &Recovery::Finished(Operation::Revert), &clean, None);
        assert_eq!(s.preset_applied, None);
        sync_to(
            &mut s,
            &Recovery::Finished(Operation::Switch),
            &from(Some(digest(4))),
            None,
        );
        assert_eq!(s.preset_applied, Some(digest(4)));
    }

    #[test]
    fn a_new_tree_records_where_its_settings_come_from() {
        let live = BuildRecord {
            settings_from: Some(SettingsFrom {
                preset: Some(digest(4)),
            }),
            ..plain_record()
        };
        let first = |p| SettingsFrom { preset: p };
        // A first install or a reinstall: the preset written, or none.
        assert_eq!(
            new_tree_settings(true, Some(digest(7)), Some(&live), Some(digest(9))),
            first(Some(digest(7)))
        );
        assert_eq!(
            new_tree_settings(true, None, Some(&live), Some(digest(9))),
            first(None)
        );
        // An update carries the settings, and where they came from, over.
        assert_eq!(
            new_tree_settings(false, None, Some(&live), Some(digest(9))),
            first(Some(digest(4)))
        );
        // A first install's tree recorded before this names its own preset.
        let old_first = BuildRecord {
            preset: Some(digest(5)),
            ..plain_record()
        };
        assert_eq!(
            new_tree_settings(false, None, Some(&old_first), Some(digest(9))),
            first(Some(digest(5)))
        );
        // A tree whose record can't say: what the state knows.
        assert_eq!(
            new_tree_settings(false, None, Some(&plain_record()), Some(digest(9))),
            first(Some(digest(9)))
        );
        assert_eq!(new_tree_settings(false, None, None, None), first(None));
    }

    #[test]
    fn pending_root_is_retried_or_moved_while_it_holds_no_game() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let other = abs(&dir, "Other");
        let default = abs(&dir, "d");
        let state_file = abs(&dir, STATE_FILE);
        prepare_fresh_root(&state_file, &root).unwrap();
        fs::write(root.join(DOWNLOADS).join("a.zip.part"), b"x").unwrap();
        fs::create_dir_all(staging_dir(&root)).unwrap();
        let state = pending(&root);

        assert_eq!(
            choose(&state, None, default.clone()),
            RootChoice::Fresh(root.clone())
        );
        assert_eq!(
            choose(&state, Some(root.clone()), default.clone()),
            RootChoice::Fresh(root.clone())
        );
        // The retry in the same folder passes the fresh check.
        assert!(check_fresh_root(&root).is_ok());
        assert_eq!(
            choose(&state, Some(other.clone()), default.clone()),
            RootChoice::Fresh(other.clone())
        );

        // Moving re-records the new root and leaves the old folder alone.
        prepare_fresh_root(&state_file, &other).unwrap();
        assert_eq!(state::read(&state_file).unwrap(), pending(&other));
        assert!(root.join(DOWNLOADS).join("a.zip.part").is_file());
    }

    /// [`choose_root`] as [`install`] calls it, for the root `state` records.
    fn choose(state: &Ut99State, picked: Option<PathBuf>, default: PathBuf) -> RootChoice {
        let recorded = state
            .install_path
            .as_deref()
            .map(|root| (root, owner::check(root)));
        choose_root(
            recorded.as_ref().map(|(root, found)| (*root, found)),
            picked,
            default,
        )
    }

    /// A tree the launcher built, with its game program, at `tree`.
    fn built(tree: &Path, record: &BuildRecord) {
        fs::create_dir_all(tree.join("System")).unwrap();
        fs::write(tree.join("System").join("UnrealTournament.exe"), b"MZ").unwrap();
        record.save(tree).unwrap();
    }

    #[test]
    fn a_recorded_root_is_used_by_what_it_holds() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let other = abs(&dir, "Other");
        let default = abs(&dir, "d");
        let state = pending(&root);

        // Gone: installed again there, or where the player picked.
        assert_eq!(
            choose(&state, None, default.clone()),
            RootChoice::Fresh(root.clone())
        );
        assert_eq!(
            choose(&state, Some(other.clone()), default.clone()),
            RootChoice::Fresh(other.clone())
        );

        // Someone else's game there: left alone, as if nothing were recorded.
        let foreign = game_dir(&root).join("System");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("UnrealTournament.exe"), b"MZ").unwrap();
        fs::write(journal_path(&root), b"{}").unwrap();
        assert_eq!(
            choose(&state, None, default.clone()),
            RootChoice::Fresh(default.clone())
        );
        assert_eq!(
            choose(&state, Some(other.clone()), default.clone()),
            RootChoice::Fresh(other.clone())
        );

        // The launcher's game there: updated, whatever was picked.
        fs::remove_dir_all(&root).unwrap();
        built(&game_dir(&root), &record(&["System/UnrealTournament.exe"]));
        assert_eq!(
            choose(&state, Some(other.clone()), default.clone()),
            RootChoice::Update(root.clone())
        );

        // Nothing recorded: a picked folder with the launcher's game in it is
        // taken over, any other gets a fresh install.
        let none = Ut99State::default();
        assert_eq!(
            choose(&none, Some(root.clone()), default.clone()),
            RootChoice::Adopt(root.clone())
        );
        assert_eq!(
            choose(&none, None, default.clone()),
            RootChoice::Fresh(default)
        );
    }

    #[test]
    fn a_folder_an_earlier_install_made_is_taken_over_as_it_is() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let state_file = abs(&dir, STATE_FILE);
        let made = BuildRecord {
            options: Some(BuildOptions {
                testing_channel: true,
                prefer_32bit: false,
            }),
            preset: Some(digest(9)),
            ..record(&["System/UnrealTournament.exe"])
        };
        built(&game_dir(&root), &made);
        fs::write(game_dir(&root).join("System").join("User.ini"), b"[mine]").unwrap();
        let before = snapshot(&root);

        assert_eq!(
            choose(&Ut99State::default(), Some(root.clone()), abs(&dir, "d")),
            RootChoice::Adopt(root.clone())
        );
        adopt(&state_file, &root, || false).unwrap();
        assert_eq!(snapshot(&root), before, "nothing in it changed");
        let state = state::read(&state_file).unwrap();
        assert_eq!(state.install_path.as_deref(), Some(root.as_path()));
        assert_eq!(state.installed_build, Some(installed_from(&made)));
        assert!(state.testing_channel);
        assert_eq!(state.preset_applied, Some(digest(9)));
        let status = current_status(&state_file, None).unwrap();
        assert_eq!(status.installed.unwrap().tag, "v469f-rc7");
        assert!(status.refused.is_none());
    }

    #[test]
    fn a_folder_an_earlier_install_left_mid_switch_is_finished_and_taken_over() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = interrupted_switch(&dir);
        let state_file = abs(&dir, "other").join(STATE_FILE);
        assert_eq!(
            choose(&Ut99State::default(), Some(root.clone()), abs(&dir, "d")),
            RootChoice::Adopt(root.clone())
        );
        adopt(&state_file, &root, || false).unwrap();
        assert!(!journal_path(&root).exists());
        assert!(game_dir(&root).join("System").join("User.ini").is_file());
        let state = state::read(&state_file).unwrap();
        assert_eq!(state.installed_build.unwrap().sha256, digest(2));
    }

    /// Someone else's UT99 folder: the game at the top, a `game` folder of
    /// theirs, and a file named like the launcher's switch journal.
    fn foreign_root(dir: &tempfile::TempDir, journal: &[u8]) -> PathBuf {
        let root = abs(dir, "UnrealTournament");
        for tree in [root.clone(), game_dir(&root)] {
            let system = tree.join("System");
            fs::create_dir_all(&system).unwrap();
            fs::write(system.join("UnrealTournament.exe"), b"MZ").unwrap();
            fs::write(system.join("UnrealTournament.ini"), GAME_INI).unwrap();
            fs::write(system.join("User.ini"), b"[Engine.PlayerPawn]\r\nBob=0\r\n").unwrap();
        }
        fs::create_dir_all(old_dir(&root).join("Maps")).unwrap();
        fs::write(old_dir(&root).join("Maps").join("CTF-Mine.unr"), b"map").unwrap();
        fs::write(journal_path(&root), journal).unwrap();
        root
    }

    #[test]
    fn a_foreign_folder_at_the_recorded_path_is_refused_and_left_byte_for_byte() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let journals: [&[u8]; 3] = [
            b"not a journal",
            br#"{"operation":"switch","incoming":"game.new","outgoing":"game.old","moves":[]}"#,
            br#"{"operation":"revert","incoming":"game.old","outgoing":"game.new","moves":[{"from":"System/User.ini","to":"System/User.ini","kept":false}]}"#,
        ];
        for journal in journals {
            let dir = tempfile::tempdir().unwrap();
            let root = foreign_root(&dir, journal);
            let state_file = abs(&dir, STATE_FILE);
            state::update(&state_file, |s| {
                s.install_path = Some(root.clone());
                s.installed_build = Some(installed_from(&record(&[])));
            })
            .unwrap();
            let saved = fs::read(&state_file).unwrap();
            let before = snapshot(&root);

            let status = current_status(&state_file, None).unwrap();
            let refused = status.refused.expect("the folder is refused");
            assert!(
                refused.contains("wasn't made by this launcher"),
                "{refused}"
            );
            assert!(status.install_path.is_none() && status.installed.is_none());
            assert!(status.settings.is_none() && !status.can_revert);

            assert!(recover_and_sync(&state_file, &root).is_err());
            assert!(recover_before_play(&state_file, &root, || false).is_err());
            assert!(installed_root(&state_file).is_err());
            let edits = tune::renderer_edits("VulkanDrv.VulkanRenderDevice").unwrap();
            assert!(write_installed(&state_file, &edits, |_| false).is_err());
            assert_eq!(
                choose(&state::read(&state_file).unwrap(), None, abs(&dir, "d")),
                RootChoice::Fresh(abs(&dir, "d"))
            );
            assert!(check_fresh_root(&root).is_err());

            assert_eq!(
                snapshot(&root),
                before,
                "{:?}",
                String::from_utf8_lossy(journal)
            );
            assert_eq!(
                fs::read(&state_file).unwrap(),
                saved,
                "the state is unchanged"
            );
        }
    }

    #[test]
    fn a_game_the_launcher_did_not_build_gets_no_setting_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(GAME_INI);
        let game = ini.parent().unwrap().parent().unwrap().to_path_buf();
        fs::remove_file(game.join(RECORD_FILE)).unwrap();
        let edits = tune::renderer_edits("VulkanDrv.VulkanRenderDevice").unwrap();
        let err = write_installed(&state_file, &edits, |_| false).unwrap_err();
        assert!(err.contains("wasn't made by this launcher"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), GAME_INI);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_game_folder_gets_no_setting_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (dir, state_file, ini) = installed_with(GAME_INI);
        let root = state::read(&state_file).unwrap().install_path.unwrap();
        let elsewhere = abs(&dir, "elsewhere");
        fs::rename(game_dir(&root), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, game_dir(&root)).unwrap();
        let edits = tune::renderer_edits("VulkanDrv.VulkanRenderDevice").unwrap();
        assert!(write_installed(&state_file, &edits, |_| false).is_err());
        assert_eq!(fs::read_to_string(&ini).unwrap(), GAME_INI);
    }

    /// An update in a valid root that finds someone else's `game.new` or
    /// `game.retired` leaves it byte for byte and says which folder.
    #[test]
    fn an_update_leaves_a_foreign_game_new_or_game_retired_and_names_it() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for tree in [staging_dir, retired_dir] {
            let (_dir, state_file, _) = installed_with(GAME_INI);
            let root = state::read(&state_file).unwrap().install_path.unwrap();
            let theirs = tree(&root);
            fs::create_dir_all(theirs.join("Demos")).unwrap();
            fs::write(theirs.join("MyBackup.dat"), b"backup").unwrap();
            fs::write(theirs.join("Demos").join("mine.dem"), b"demo").unwrap();
            let before = snapshot(&root);
            let err =
                clear_for_staging(&root, &crate::ut99::boundary_tests::Slot, &|_: &Path| false)
                    .unwrap_err();
            assert!(err.contains(&theirs.display().to_string()), "{err}");
            assert!(err.contains("move or rename it"), "{err}");
            assert_eq!(snapshot(&root), before);
        }
    }

    /// The launcher's own trees are still cleared: a build that stopped
    /// part-way (only its note), a tree whose deletion stopped part-way, and
    /// a complete build an earlier launcher staged (its record); their demos
    /// go into the game first.
    #[test]
    fn an_update_clears_the_launchers_own_unfinished_trees() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, _) = installed_with(GAME_INI);
        let root = state::read(&state_file).unwrap().install_path.unwrap();
        let demo = |tree: &Path, name: &str| {
            fs::create_dir_all(tree.join("Demos")).unwrap();
            fs::write(tree.join("Demos").join(name), name).unwrap();
        };
        // Killed while building, and killed while deleting an older tree.
        begin_staging(&root).unwrap();
        demo(&staging_dir(&root), "staged.dem");
        demo(&retired_dir(&root), "retired.dem");
        fs::write(sentinel(&retired_dir(&root)), "nonce").unwrap();
        fs::write(retiring_mark(&root), "nonce").unwrap();
        clear_for_staging(&root, &crate::ut99::boundary_tests::Slot, &|_: &Path| false).unwrap();
        assert!(!retired_dir(&root).exists());
        assert!(!retiring_mark(&root).exists());
        // Only the new build's folder is left, holding its sentinel alone.
        assert_eq!(fs::read_dir(staging_dir(&root)).unwrap().count(), 1);
        assert!(staging_mark(&root).is_file(), "noted for the new build");
        let game = game_dir(&root);
        assert_eq!(
            fs::read(game.join("Demos/staged.dem")).unwrap(),
            b"staged.dem"
        );
        assert_eq!(
            fs::read(game.join("Demos/retired.dem")).unwrap(),
            b"retired.dem"
        );

        // A complete build an earlier launcher staged: its record, no note.
        fs::remove_file(staging_mark(&root)).unwrap();
        fs::remove_file(sentinel(&staging_dir(&root))).unwrap();
        demo(&staging_dir(&root), "kept.dem");
        record(&[]).save(&staging_dir(&root)).unwrap();
        clear_for_staging(&root, &crate::ut99::boundary_tests::Slot, &|_: &Path| false).unwrap();
        assert!(!staging_dir(&root).join("Demos").exists());
        assert!(game.join("Demos/kept.dem").is_file());
    }

    #[test]
    fn a_failed_state_write_before_download_leaves_nothing_live() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        // The state file's folder is a file, so the write fails.
        fs::write(abs(&dir, "config"), b"x").unwrap();
        let state_file = abs(&dir, "config").join(STATE_FILE);

        assert!(prepare_fresh_root(&state_file, &root).is_err());
        assert!(!game_dir(&root).exists());
        assert!(!staging_dir(&root).exists());
        let names: Vec<_> = fs::read_dir(root.join(DOWNLOADS))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [MARKER], "nothing downloaded");
    }

    /// A root whose switch stopped after `game.new` became `game` and before
    /// the player's `System/User.ini` was carried from `game.old`. The state
    /// still names the build it left. Returns (root, state file).
    fn interrupted_switch(dir: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let root = abs(dir, "UnrealTournament99");
        let left = BuildRecord {
            sha256: digest(1),
            ..record(&["System/UnrealTournament.exe"])
        };
        let incoming = BuildRecord {
            sha256: digest(2),
            ..record(&["System/UnrealTournament.exe"])
        };
        for (tree, built) in [(game_dir(&root), &incoming), (old_dir(&root), &left)] {
            fs::create_dir_all(tree.join("System")).unwrap();
            fs::write(tree.join("System").join("UnrealTournament.exe"), b"MZ").unwrap();
            built.save(&tree).unwrap();
        }
        fs::write(old_dir(&root).join("System").join("User.ini"), b"[binds]").unwrap();
        let name = |tree: PathBuf| tree.file_name().unwrap().to_string_lossy().into_owned();
        let journal = serde_json::json!({
            "operation": "switch",
            "incoming": name(staging_dir(&root)),
            "outgoing": name(old_dir(&root)),
            "moves": [{ "from": "System/User.ini", "to": "System/User.ini", "kept": false }],
        });
        fs::write(journal_path(&root), serde_json::to_vec(&journal).unwrap()).unwrap();
        let state_file = abs(dir, STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(installed_from(&left));
        })
        .unwrap();
        (root, state_file)
    }

    #[test]
    fn play_finishes_an_interrupted_switch_before_the_start() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);

        recover_before_play(&state_file, &root, || false).unwrap();
        assert!(!journal_path(&root).exists());
        assert_eq!(
            fs::read(game_dir(&root).join("System").join("User.ini")).unwrap(),
            b"[binds]"
        );
        let state = state::read(&state_file).unwrap();
        assert_eq!(state.installed_build.unwrap().sha256, digest(2));
        // Nothing pending now: the game is not even looked for.
        recover_before_play(&state_file, &root, || panic!("looked for the game")).unwrap();
    }

    #[test]
    fn play_is_refused_while_the_game_runs_with_a_switch_pending() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);

        let err = recover_before_play(&state_file, &root, || true).unwrap_err();
        assert_eq!(err, PLAY_WHILE_PENDING);
        // Nothing moved.
        assert!(journal_path(&root).exists());
        assert!(old_dir(&root).join("System").join("User.ini").is_file());
        assert!(!game_dir(&root).join("System").join("User.ini").exists());
    }

    #[test]
    fn play_is_refused_while_an_interrupted_switch_cant_be_finished() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);
        // The player's file is now in both trees, so neither way is safe.
        fs::write(game_dir(&root).join("System").join("User.ini"), b"copy").unwrap();

        let err = recover_before_play(&state_file, &root, || false).unwrap_err();
        assert!(err.starts_with("UT99 can't start"), "{err}");
        assert!(err.contains("both at"), "{err}");
        assert!(journal_path(&root).exists());
        assert_eq!(
            fs::read(game_dir(&root).join("System").join("User.ini")).unwrap(),
            b"copy"
        );
        assert_eq!(
            fs::read(old_dir(&root).join("System").join("User.ini")).unwrap(),
            b"[binds]"
        );
        let state = state::read(&state_file).unwrap();
        assert_eq!(state.installed_build.unwrap().sha256, digest(1));
    }

    /// What is at the journal's name can't be looked at: that counts as an
    /// interrupted switch not put in order, never as none. Nothing goes
    /// ahead, and the journal and both trees stay for the next try, which
    /// finishes the switch.
    #[test]
    fn a_journal_that_cant_be_looked_at_leaves_everything_for_a_retry() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = interrupted_switch(&dir);
        let trees = snapshot(&root);
        let slot = crate::ut99::boundary_tests::Slot;
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::Other] {
            let err = recover_owned_looking(
                &root,
                &slot,
                || panic!("the game is looked for only with a journal read"),
                |_| Err(io::Error::from(kind)),
            )
            .unwrap_err();
            assert_eq!(err, RecoverError::Failed(JOURNAL_UNREADABLE.into()));
            assert_eq!(snapshot(&root), trees);
        }
        assert_eq!(
            recover_owned_in(&root, &slot, || false).unwrap().recovery,
            Recovery::Finished(Operation::Switch)
        );
        assert!(!journal_path(&root).exists());
    }

    /// A game started by hand after a switch was interrupted: the status,
    /// a setting change, Delete previous build and an update's build step
    /// leave the journal and both trees alone until it is closed.
    #[test]
    fn a_pending_switch_waits_for_the_game_to_close() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);
        let trees = snapshot(&root);
        let state = state::read(&state_file).unwrap();

        assert_eq!(status_recovery(&state_file, &root, || true), Ok(None));
        let status = current_status(&state_file, None).unwrap();
        assert!(status.recovered.is_none() && status.refused.is_none());
        let edits = tune::renderer_edits("VulkanDrv.VulkanRenderDevice").unwrap();
        assert_eq!(
            write_installed(&state_file, &edits, |_| true).unwrap_err(),
            PENDING_WHILE_OPEN
        );
        assert_eq!(
            installed_root_with(&state_file, |_| true).unwrap_err(),
            PENDING_WHILE_OPEN
        );
        assert_eq!(
            discard_previous(&state_file, &crate::ut99::boundary_tests::Slot, |_| true)
                .unwrap_err(),
            PENDING_WHILE_OPEN
        );
        let built_anyway = build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || true,
            |_| panic!("built under the game"),
            |_| panic!("switched under the game"),
        );
        assert_eq!(built_anyway.unwrap_err(), PENDING_WHILE_OPEN);

        assert!(journal_path(&root).exists());
        assert_eq!(snapshot(&root), trees, "nothing moved");
        assert_eq!(state::read(&state_file).unwrap(), state);

        // Closed: the next status finishes the switch.
        let sentence = status_recovery(&state_file, &root, || false).unwrap();
        assert!(sentence.unwrap().contains("finished"));
        assert!(!journal_path(&root).exists());
        assert_eq!(
            fs::read(game_dir(&root).join("System").join("User.ini")).unwrap(),
            b"[binds]"
        );
        // Nothing pending now: a plain status doesn't look for the game.
        assert_eq!(
            status_recovery(&state_file, &root, || panic!("looked for the game")),
            Ok(None)
        );
    }

    /// Delete previous build moves the previous build's demos and screenshots
    /// into the game in use: it waits for the game to close.
    #[test]
    fn delete_previous_build_waits_for_the_game_to_close() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);
        status_recovery(&state_file, &root, || false).unwrap();
        let demo = old_dir(&root).join("Demos").join("match.dem");
        fs::create_dir_all(demo.parent().unwrap()).unwrap();
        fs::write(&demo, b"demo").unwrap();
        fs::create_dir_all(game_dir(&root).join("Demos")).unwrap();
        let trees = snapshot(&root);

        assert_eq!(
            discard_previous(&state_file, &crate::ut99::boundary_tests::Slot, |_| true)
                .unwrap_err(),
            DISCARD_WHILE_OPEN
        );
        assert_eq!(snapshot(&root), trees, "nothing moved");

        discard_previous(&state_file, &crate::ut99::boundary_tests::Slot, |_| false).unwrap();
        assert!(!old_dir(&root).exists());
        assert_eq!(
            fs::read(game_dir(&root).join("Demos").join("match.dem")).unwrap(),
            b"demo"
        );
    }

    /// A demo of the previous build whose name the game in use already has
    /// goes into the kept folder when the previous build is deleted: that
    /// answer says one file moved. A plain status afterwards, as after a
    /// restart, says nothing about the folder, though the file is still
    /// there.
    #[test]
    fn only_the_operation_that_moved_a_file_into_kept_says_so() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);
        status_recovery(&state_file, &root, || false).unwrap();
        for (tree, bytes) in [(old_dir(&root), b"old"), (game_dir(&root), b"new")] {
            fs::create_dir_all(tree.join("Demos")).unwrap();
            fs::write(tree.join("Demos").join("match.dem"), bytes).unwrap();
        }
        let kept = KeptBefore::count(&state_file);
        discard_previous(&state_file, &crate::ut99::boundary_tests::Slot, |_| false).unwrap();
        assert_eq!(kept.moved(&state_file), 1);
        assert!(count_files(&kept_dir(&root)) >= 1);

        let later = KeptBefore::count(&state_file);
        assert_eq!(later.moved(&state_file), 0, "nothing moved since");
        let status = serde_json::to_value(current_status(&state_file, None).unwrap()).unwrap();
        assert_eq!(status["kept_moved"], 0);
        assert!(status.get("kept_files").is_none(), "{status}");
    }

    // ---- the status, Restore previous build and Delete previous build ----

    /// The threads the game was looked for on by the probes below.
    static LOOKED_ON: std::sync::Mutex<Vec<std::thread::ThreadId>> =
        std::sync::Mutex::new(Vec::new());

    fn noted(running: bool) -> bool {
        LOOKED_ON
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(std::thread::current().id());
        running
    }

    fn closed_noted(_: &Path) -> bool {
        noted(false)
    }

    fn open_noted(_: &Path) -> bool {
        noted(true)
    }

    /// The threads looked on since the last call.
    fn looked_on() -> Vec<std::thread::ThreadId> {
        std::mem::take(
            &mut *LOOKED_ON
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// A command's work as Tauri runs it: a future that may move between
    /// threads, so no guard that must stay on one is held across an await.
    fn sent<F: Future + Send>(f: F) -> F {
        f
    }

    /// The status, Restore previous build and Delete previous build do their
    /// file work, and the game checks that guard it, on a blocking thread,
    /// not on the thread that awaits them (the window's, for a command that
    /// is not async). Each frees the install slot when it is done, and a
    /// held slot refuses them at once.
    #[test]
    fn the_status_and_the_previous_build_commands_work_off_the_calling_thread() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let _turn = slot_turn();
        let here = std::thread::current().id();
        let elsewhere = |what: &str| {
            let seen = looked_on();
            assert!(!seen.is_empty(), "{what}: the game was looked for");
            assert!(!seen.contains(&here), "{what}: on the calling thread");
            assert!(!slot_held(), "{what}: the slot is free");
        };
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);
        use tauri::async_runtime::block_on;
        looked_on();

        let status = block_on(sent(status_off_main(state_file.clone(), closed_noted))).unwrap();
        assert!(status.recovered.unwrap().contains("finished"));
        assert!(status.can_revert);
        elsewhere("status");

        let trees = snapshot(&root);
        let err =
            block_on(sent(revert_claimed(state_file.clone(), false, open_noted))).unwrap_err();
        assert_eq!(err, REVERT_WHILE_OPEN);
        assert_eq!(snapshot(&root), trees, "nothing moved");
        elsewhere("Restore previous build");

        let err = block_on(sent(discard_claimed(state_file.clone(), open_noted))).unwrap_err();
        assert_eq!(err, DISCARD_WHILE_OPEN);
        assert_eq!(snapshot(&root), trees, "nothing moved");
        elsewhere("Delete previous build");

        let status = block_on(sent(discard_claimed(state_file.clone(), closed_noted))).unwrap();
        assert!(!old_dir(&root).exists());
        assert!(!status.can_revert);
        elsewhere("Delete previous build, closed");

        let other = InstallSlot::claim().unwrap();
        let refused = [
            block_on(revert_claimed(state_file.clone(), false, open_noted)),
            block_on(discard_claimed(state_file.clone(), open_noted)),
        ];
        for refused in refused {
            assert_eq!(refused.unwrap_err(), SLOT_TAKEN);
        }
        assert!(
            looked_on().is_empty(),
            "refused before anything was looked at"
        );
        drop(other);
    }

    // ---- PG's file list and the same-build repair ----

    /// A manifest offering the 64-bit patch `digest(1)` of v469f-rc7, with
    /// `tree` as its file list.
    fn manifest_with_tree(tree: Option<&Artifact>) -> Ut99Manifest {
        let mut m = manifest_with_installer(None);
        m.stable.windows_amd64_tree = tree.cloned();
        m
    }

    /// The size and digest of `bytes`, through the hasher the launcher uses.
    fn hash_of(dir: &Path, bytes: &[u8]) -> ncp_host::ut99::record::FileHash {
        let name = "hashed.bin".to_string();
        fs::write(dir.join(&name), bytes).unwrap();
        tree::hash_files(dir, &BTreeSet::from([name.clone()]), |_, _| {}).unwrap()[&name]
    }

    /// A published list of `files` (path, bytes) for v469f-rc7 64-bit from
    /// the patch `patch`, and its manifest entry.
    fn published(dir: &Path, patch: Sha256Digest, files: &[(&str, &[u8])]) -> (Artifact, Vec<u8>) {
        let listed: Vec<serde_json::Value> = files
            .iter()
            .map(|(path, bytes)| {
                let h = hash_of(dir, bytes);
                serde_json::json!({ "path": path, "size_bytes": h.size_bytes, "sha256": h.sha256.to_string() })
            })
            .collect();
        let body = serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "tag": "v469f-rc7",
            "arch": "windows_amd64",
            "patch_sha256": patch.to_string(),
            "image_sha256": ncp_host::ut99::stage::APPROVED_IMAGE,
            "files": listed,
        }))
        .unwrap();
        let h = hash_of(dir, &body);
        let entry = Artifact {
            url: "https://example.test/ut99/tree/v469f-rc7/windows_amd64/x.json".into(),
            sha256: h.sha256,
            size_bytes: h.size_bytes,
        };
        (entry, body)
    }

    const GAME_FILES: [(&str, &[u8]); 2] = [
        ("System/Core.dll", b"core"),
        ("System/UnrealTournament.exe", b"MZ"),
    ];

    /// No list for the build: refused before anything is fetched, unless
    /// the operator's variable is set; a list made for another patch is
    /// refused either way; the right one is read.
    #[test]
    fn every_build_needs_pg_s_file_list_before_anything_is_downloaded() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let fetched = std::cell::Cell::new(0);
        let list_for = |m: &Ut99Manifest, reference: bool, body: Vec<u8>| {
            tauri::async_runtime::block_on(tree_list_for(
                m,
                "v469f-rc7",
                Arch::WindowsAmd64,
                digest(1),
                reference,
                |_, _| {
                    fetched.set(fetched.get() + 1);
                    std::future::ready(Ok(body))
                },
            ))
        };
        let none = manifest_with_tree(None);
        assert_eq!(
            list_for(&none, false, Vec::new()),
            Err(NO_TREE_LIST.to_string())
        );
        assert_eq!(fetched.get(), 0, "nothing is downloaded without a list");
        assert_eq!(list_for(&none, true, Vec::new()), Ok(None));
        assert_eq!(fetched.get(), 0);

        let (other, body) = published(dir.path(), digest(4), &GAME_FILES);
        for reference in [false, true] {
            assert_eq!(
                list_for(&manifest_with_tree(Some(&other)), reference, body.clone()),
                Err(NO_TREE_LIST.to_string()),
                "a list for another patch, reference {reference}"
            );
        }
        let (entry, body) = published(dir.path(), digest(1), &GAME_FILES);
        let list = list_for(&manifest_with_tree(Some(&entry)), false, body)
            .unwrap()
            .unwrap();
        assert_eq!(list.files.len(), 2);
    }

    /// A tree built at `staging` from `files`, with its record hashing them.
    fn staged(staging: &Path, files: &[(&str, &[u8])]) -> BuildRecord {
        for (path, bytes) in files {
            let p = staging.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        let names: BTreeSet<String> = files.iter().map(|(p, _)| (*p).to_string()).collect();
        let record = BuildRecord {
            sha256: digest(2),
            hashes: tree::hash_files(staging, &names, |_, _| {}).unwrap(),
            ..record(&files.iter().map(|(p, _)| *p).collect::<Vec<_>>())
        };
        record.save(staging).unwrap();
        record
    }

    /// A tree that came out other than PG's list says (a file missing, one
    /// too many, one with other bytes) is never switched in, and its
    /// record is gone; one that matches is.
    #[test]
    fn a_built_tree_that_differs_from_pg_s_list_is_refused_before_the_switch() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (entry, body) = published(dir.path(), digest(2), &GAME_FILES);
        let list = tree::verify_list(
            &entry,
            &body,
            &ListedBuild {
                tag: "v469f-rc7",
                arch: Arch::WindowsAmd64,
                patch_sha256: digest(2),
            },
        )
        .unwrap();
        let wrong: [&[(&str, &[u8])]; 3] = [
            &[("System/UnrealTournament.exe", b"MZ")],
            &[
                ("System/Core.dll", b"core"),
                ("System/Extra.u", b"x"),
                ("System/UnrealTournament.exe", b"MZ"),
            ],
            &[
                ("System/Core.dll", b"CORE"),
                ("System/UnrealTournament.exe", b"MZ"),
            ],
        ];
        for (files, named) in wrong.into_iter().zip([
            "System\\Core.dll is missing",
            "System\\Extra.u should not be there",
            "System\\Core.dll has other bytes",
        ]) {
            let root = abs(&dir, &format!("UT99-{}", named.len()));
            let live = record(&["System/UnrealTournament.exe"]);
            built(&game_dir(&root), &live);
            let err = build_and_switch(
                &root,
                false,
                MayReplace::Any,
                None,
                &crate::ut99::boundary_tests::Slot,
                || false,
                |staging| {
                    let r = staged(staging, files);
                    check_against_list(staging, &r, Some(&list))?;
                    Ok(r)
                },
                |_| panic!("switched a tree that differs from the list"),
            )
            .unwrap_err();
            assert!(err.contains(named), "{err}");
            assert!(err.contains("wasn't put in place"), "{err}");
            assert_eq!(BuildRecord::load(&game_dir(&root)).unwrap(), live);
            assert!(BuildRecord::load(&staging_dir(&root)).is_err());
            assert!(!old_dir(&root).exists());
        }
        let root = abs(&dir, "UT99-ok");
        built(&game_dir(&root), &record(&["System/UnrealTournament.exe"]));
        COMMITTED.store(false, Ordering::Release);
        let switched = build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            |staging| {
                let r = staged(staging, &GAME_FILES);
                check_against_list(staging, &r, Some(&list))?;
                Ok(r)
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(BuildRecord::load(&game_dir(&root)).unwrap(), switched);
    }

    /// Repair of the game's files makes the same build again and switches it
    /// in like an update: the player's settings and own files are carried,
    /// the damaged tree stays as the previous build.
    #[test]
    fn a_same_build_repair_keeps_settings_and_own_files_and_the_previous_tree() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let game = game_dir(&root);
        let live = staged(&game, &GAME_FILES);
        // Damaged since, and the player's own files beside it.
        fs::write(game.join("System/Core.dll"), b"broken").unwrap();
        fs::write(game.join("System/User.ini"), b"[binds]").unwrap();
        fs::create_dir_all(game.join("Maps")).unwrap();
        fs::write(game.join("Maps/DM-Mine.unr"), b"my map").unwrap();

        let rebuilt = build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            |staging| Ok(staged(staging, &GAME_FILES)),
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (&rebuilt.tag, rebuilt.arch, rebuilt.sha256),
            (&live.tag, live.arch, live.sha256)
        );
        assert_eq!(fs::read(game.join("System/Core.dll")).unwrap(), b"core");
        assert_eq!(fs::read(game.join("System/User.ini")).unwrap(), b"[binds]");
        assert_eq!(fs::read(game.join("Maps/DM-Mine.unr")).unwrap(), b"my map");
        let check = tree::check_installed(&game, &rebuilt, None, |_, _| {}).unwrap();
        assert!(check.intact());
        // The tree that was in use is the previous build, damage and all.
        assert_eq!(BuildRecord::load(&old_dir(&root)).unwrap(), live);
        assert_eq!(
            fs::read(old_dir(&root).join("System/Core.dll")).unwrap(),
            b"broken"
        );
    }

    /// A Clean reinstall of the same release keeps the player's tree (a
    /// unique bind, a mod and a demo) as the previous build; a Repair of
    /// the game's files would replace it. Without the player's agreement to
    /// replace exactly that tree, nothing changes; with it, the Repair does
    /// what the question says: the damaged install becomes the previous
    /// build, the one before is gone but for its demo, which is kept.
    #[test]
    fn a_repair_replaces_the_previous_build_only_when_agreed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let game = game_dir(&root);
        staged(&game, &GAME_FILES);
        fs::write(game.join("System/User.ini"), b"[binds] F5=unique-bind").unwrap();
        fs::write(game.join("System/MyMod.u"), b"unique-mod").unwrap();
        fs::create_dir_all(game.join("Demos")).unwrap();
        fs::write(game.join("Demos/before.dem"), b"unique-demo").unwrap();
        build_and_switch(
            &root,
            true,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            |staging| {
                let mut clean = staged(staging, &GAME_FILES);
                clean.clean_install = true;
                clean.save(staging).map_err(|e| e.to_string())?;
                Ok(clean)
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            fs::read(old_dir(&root).join("System/MyMod.u")).unwrap(),
            b"unique-mod"
        );
        // A demo recorded on the previous build after it was set aside.
        fs::create_dir_all(old_dir(&root).join("Demos")).unwrap();
        fs::write(old_dir(&root).join("Demos/later.dem"), b"later-demo").unwrap();
        // The clean tree is damaged since.
        fs::write(game.join("System/Core.dll"), b"broken").unwrap();
        let shown = unagreed_previous(&root, None).unwrap().unwrap();
        assert_eq!(
            (shown.tag.as_str(), shown.arch),
            ("v469f-rc7", Arch::WindowsAmd64)
        );
        assert!(shown.set_aside_at.is_some());
        assert_eq!(unagreed_previous(&root, Some(&shown)).unwrap(), None);

        // Not agreed, or agreed for another tree of the same build: both
        // trees stay byte for byte, and the previous build is still the one
        // Restore previous build goes back to.
        let before = snapshot(&root);
        let other = PreviousBuild {
            note: Some("1 another tree".into()),
            ..shown.clone()
        };
        for agreed in [None, Some(&other)] {
            let err = build_and_switch(
                &root,
                false,
                MayReplace::Only(agreed),
                None,
                &crate::ut99::boundary_tests::Slot,
                || false,
                |_| panic!("built without the player's agreement"),
                |_| panic!("switched without the player's agreement"),
            )
            .unwrap_err();
            assert_eq!(err, PREVIOUS_CHANGED);
            assert_eq!(snapshot(&root), before);
            assert_eq!(unagreed_previous(&root, None).unwrap(), Some(shown.clone()));
        }

        // Agreed to the one shown.
        COMMITTED.store(false, Ordering::Release);
        build_and_switch(
            &root,
            false,
            MayReplace::Only(Some(&shown)),
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            |staging| Ok(staged(staging, &GAME_FILES)),
            |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(game.join("System/Core.dll")).unwrap(), b"core");
        assert_eq!(
            fs::read(old_dir(&root).join("System/Core.dll")).unwrap(),
            b"broken"
        );
        assert_eq!(
            fs::read(game.join("Demos/before.dem")).unwrap(),
            b"unique-demo"
        );
        assert_eq!(
            fs::read(game.join("Demos/later.dem")).unwrap(),
            b"later-demo"
        );
        let everything = snapshot(&root);
        for gone in [&b"[binds] F5=unique-bind"[..], b"unique-mod"] {
            assert!(
                !everything
                    .iter()
                    .any(|(_, bytes)| bytes.as_deref() == Some(gone)),
                "{}",
                String::from_utf8_lossy(gone)
            );
        }
        assert_ne!(
            unagreed_previous(&root, None).unwrap().unwrap().note,
            shown.note
        );
    }

    /// Repair asks before it installs Microsoft's runtime: when Windows
    /// lacks it or has an old one, whatever the files next to the game are
    /// (the build runs from a fresh folder without them); never for the
    /// 32-bit build or a usable system runtime; and both questions come
    /// from one look.
    #[test]
    fn repair_asks_before_installing_the_system_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        let system = game.join("System");
        fs::create_dir_all(&system).unwrap();
        for dll in vcruntime::DLLS {
            fs::write(system.join(dll), good_dll()).unwrap();
        }
        let amd64 = Arch::WindowsAmd64;
        for state in [RuntimeState::Missing, RuntimeState::TooOld] {
            // A healthy local trio satisfies the game, not the build.
            assert_eq!(runtime_remedy(&game, amd64, Some(state)), Remedy::Nothing);
            let q = repair_questions(amd64, Some(state), false, None).unwrap();
            assert!(q.runtime && q.previous.is_none(), "{state:?}");
            assert_eq!(repair_questions(amd64, Some(state), true, None), None);
            assert_eq!(
                installer_first(amd64, Some(state), Installer::Asked(false)).unwrap_err(),
                RUNTIME_NOT_AGREED
            );
            assert!(installer_first(amd64, Some(state), Installer::Asked(true)).unwrap());
            assert!(installer_first(amd64, Some(state), Installer::Allowed).unwrap());
            // The 32-bit build needs none.
            assert_eq!(
                repair_questions(Arch::WindowsX86, Some(state), false, None),
                None
            );
            assert!(
                !installer_first(Arch::WindowsX86, Some(state), Installer::Asked(false)).unwrap()
            );
        }
        for state in [
            None,
            Some(RuntimeState::Ok),
            Some(RuntimeState::WineBuiltin),
        ] {
            assert_eq!(repair_questions(amd64, state, false, None), None);
        }
        let previous = PreviousBuild {
            tag: "v469f-rc7".into(),
            arch: amd64,
            sha256: Sha256Digest::from_bytes([3; 32]),
            set_aside_at: None,
            note: None,
            tree: Some("tree".into()),
        };
        let both = repair_questions(
            amd64,
            Some(RuntimeState::Missing),
            false,
            Some(previous.clone()),
        )
        .unwrap();
        assert!(both.runtime && both.previous.as_deref() == Some(&previous));
        // Runtime agreed, previous build not: still asked, nothing runs.
        let rest = repair_questions(
            amd64,
            Some(RuntimeState::Missing),
            true,
            Some(previous.clone()),
        )
        .unwrap();
        assert!(!rest.runtime && rest.previous.is_some());
    }

    /// Right before the installer process starts, after its download and
    /// checks, the agreed previous build must still be the one there: one
    /// swapped meanwhile (here, while the installer is being prepared)
    /// stops it, the installer never runs and the tab asks again.
    #[test]
    fn the_installer_never_runs_for_a_previous_build_swapped_while_it_was_prepared() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let game = game_dir(&root);
        staged(&game, &GAME_FILES);
        let switch = || {
            COMMITTED.store(false, Ordering::Release);
            build_and_switch(
                &root,
                true,
                MayReplace::Any,
                None,
                &crate::ut99::boundary_tests::Slot,
                || false,
                |staging| Ok(staged(staging, &GAME_FILES)),
                |_| {},
            )
            .unwrap();
        };
        switch();
        let shown = unagreed_previous(&root, None).unwrap().unwrap();
        let ran = std::sync::Arc::new(AtomicBool::new(false));
        let run = |ran: &std::sync::Arc<AtomicBool>| {
            let ran = std::sync::Arc::clone(ran);
            move || {
                ran.store(true, Ordering::SeqCst);
                Ok(())
            }
        };
        let swapping = async {
            // The set-aside time has whole seconds: a later one is another build.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            switch();
            assert!(unagreed_previous(&root, Some(&shown)).unwrap().is_some());
            Ok(())
        };
        let agreed = Agreed::Only(Some(shown.clone()));
        let out = tauri::async_runtime::block_on(start_installer(
            swapping,
            still_agreed(&root, &agreed, None, |_| false),
            run(&ran),
        ));
        assert_eq!(out.unwrap_err(), PREVIOUS_CHANGED);
        assert!(!ran.load(Ordering::SeqCst), "Windows was not changed");
        assert_eq!(
            runtime_failed_before_build(PREVIOUS_CHANGED),
            PREVIOUS_CHANGED
        );
        // Still the one agreed, or any allowed: it starts.
        let now = unagreed_previous(&root, None).unwrap();
        for agreed in [Agreed::Only(now), Agreed::Any] {
            let ready = std::future::ready(Ok(()));
            tauri::async_runtime::block_on(start_installer(
                ready,
                still_agreed(&root, &agreed, None, |_| false),
                run(&ran),
            ))
            .unwrap()
            .unwrap();
        }
        assert!(ran.load(Ordering::SeqCst));
    }

    /// PG's list a combined Repair checked against changed or was withdrawn
    /// while the downloads ran: Microsoft's installer is not started and the
    /// tree built is not switched in. The same list at a newer manifest, or a
    /// Repair of the game's files alone, goes through.
    #[test]
    fn a_changed_pg_list_starts_neither_the_installer_nor_the_switch() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let live = record(&["System/UnrealTournament.exe"]);
        built(&game_dir(&root), &live);
        let checked = Some(Sha256Digest::from_bytes([7; 32]));
        let ran = std::sync::Arc::new(AtomicBool::new(false));
        let start = |pg_list, authorized: fn(&Sha256Digest) -> bool| {
            let ran = std::sync::Arc::clone(&ran);
            tauri::async_runtime::block_on(start_installer(
                std::future::ready(Ok(())),
                still_agreed(&root, &Agreed::Any, pg_list, authorized),
                move || {
                    ran.store(true, Ordering::SeqCst);
                    Ok(())
                },
            ))
        };
        assert_eq!(
            start(checked, |_| false).unwrap_err(),
            PG_CHANGED_SINCE_VERIFY
        );
        assert!(!ran.load(Ordering::SeqCst), "Windows was not changed");
        assert_eq!(
            runtime_failed_before_build(PG_CHANGED_SINCE_VERIFY),
            format!(
                "The 64-bit game needs Microsoft's Visual C++ runtime, and it wasn't installed: {PG_CHANGED_SINCE_VERIFY}. Nothing was built and your downloads are kept. Try again, or tick the 32-bit box, which doesn't need it."
            )
        );
        start(checked, |_| true).unwrap().unwrap();
        assert!(ran.load(Ordering::SeqCst));
        ran.store(false, Ordering::SeqCst);
        start(None, |_| false).unwrap().unwrap();
        assert!(ran.load(Ordering::SeqCst));

        let switch = |pg_list, authorized: fn(&Sha256Digest) -> bool| {
            COMMITTED.store(false, Ordering::Release);
            build_and_switch(
                &root,
                false,
                MayReplace::Any,
                None,
                &crate::ut99::boundary_tests::Slot,
                || false,
                built_then_listed(
                    |staging| Ok(staged(staging, &GAME_FILES)),
                    pg_list,
                    authorized,
                ),
                |_| panic!("switched while PG's list changed"),
            )
        };
        assert_eq!(
            switch(checked, |_| false).unwrap_err(),
            PG_CHANGED_SINCE_VERIFY
        );
        assert_eq!(BuildRecord::load(&game_dir(&root)).unwrap(), live);
        assert!(!old_dir(&root).exists());
        assert!(!journal_path(&root).exists());
        let switch = |pg_list, authorized: fn(&Sha256Digest) -> bool| {
            COMMITTED.store(false, Ordering::Release);
            build_and_switch(
                &root,
                false,
                MayReplace::Any,
                None,
                &crate::ut99::boundary_tests::Slot,
                || false,
                built_then_listed(
                    |staging| Ok(staged(staging, &GAME_FILES)),
                    pg_list,
                    authorized,
                ),
                |_| {},
            )
        };
        switch(checked, |_| true).unwrap();
        assert!(old_dir(&root).exists());
        switch(None, |_| false).unwrap();
    }

    /// Once the runtime went in at the player's request, a later stop says
    /// so, and never asks the question again.
    #[test]
    fn a_stop_after_the_runtime_went_in_says_it_went_in() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        for e in [
            "cancelled",
            PREVIOUS_CHANGED,
            PG_CHANGED_SINCE_VERIFY,
            "The build failed.",
        ] {
            let text = after_runtime_installed(e, &root);
            assert!(
                text.contains("Visual C++ runtime was installed in Windows"),
                "{text}"
            );
            assert!(text.contains("game's files weren't changed"), "{text}");
            assert!(!text.contains("Nothing was changed"), "{text}");
            assert_ne!(text, PREVIOUS_CHANGED);
            assert_ne!(text, "cancelled");
        }
    }

    /// The runtime went in, then the switch failed and putting the trees
    /// back failed too: the switch's own text, with where everything is,
    /// stands as it is, Windows' change is told apart after it, and nothing
    /// says the game's files weren't changed.
    #[test]
    fn a_switch_not_put_back_after_the_runtime_went_in_is_not_called_unchanged() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        fs::create_dir_all(&root).unwrap();
        fs::write(journal_path(&root), b"{}").unwrap();
        let error = SwitchError::NotRestored {
            error: io::Error::other("disk full"),
            rollback: io::Error::other("locked"),
            previous: old_dir(&root),
            incoming: game_dir(&root),
            stranded: vec![game_dir(&root).join("System/User.ini")],
        }
        .to_string();
        let text = after_runtime_installed(&error, &root);
        assert_eq!(
            text,
            format!("{error} Separately, Microsoft's Visual C++ runtime was installed in Windows.")
        );
        assert!(!text.contains("weren't changed"), "{text}");
    }

    /// Install A, Clean reinstall B, play on B (a unique bind, a mod, a
    /// demo, a screenshot), Restore previous build: A is back with its own
    /// settings, B's demo and screenshot with it, and B's other files in one
    /// folder of `kept`. A rebuild that fails, one that is cancelled and one
    /// that switches in all leave them there byte for byte.
    #[test]
    fn files_made_on_a_clean_reinstall_outlive_restore_and_every_rebuild_after() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let game = game_dir(&root);
        staged(&game, &GAME_FILES);
        fs::write(game.join("System/User.ini"), b"[binds] A").unwrap();
        let slot = crate::ut99::boundary_tests::Slot;
        let clean = |staging: &Path| {
            let mut clean = staged(staging, &GAME_FILES);
            clean.clean_install = true;
            clean.save(staging).map_err(|e| e.to_string())?;
            Ok(clean)
        };
        build_and_switch(
            &root,
            true,
            MayReplace::Any,
            None,
            &slot,
            || false,
            clean,
            |_| {},
        )
        .unwrap();
        let theirs: [(&str, &[u8]); 2] = [
            ("System/User.ini", b"[binds] F5=unique-bind"),
            ("System/MyMod.u", b"unique-mod"),
        ];
        let recorded: [(&str, &[u8]); 2] = [
            ("Demos/on-b.dem", b"unique-demo"),
            ("System/Screenshots/Shot00001.png", b"unique-shot"),
        ];
        for (path, bytes) in theirs.iter().chain(&recorded) {
            fs::create_dir_all(game.join(path).parent().unwrap()).unwrap();
            fs::write(game.join(path), bytes).unwrap();
        }

        let summary = boundary::with_closed_owned_game(
            &root,
            &slot,
            &|_: &Path| false,
            Ownership::Root,
            revert,
        )
        .unwrap()
        .unwrap();
        let folder = summary.set_aside.unwrap();
        assert_eq!(folder, kept_dir(&root).join("v469f-rc7-clean-reinstall-1"));
        let check = |context: &str| {
            for (path, bytes) in theirs {
                assert_eq!(
                    fs::read(folder.join(path)).unwrap(),
                    bytes,
                    "{context}: {path}"
                );
            }
            for (path, bytes) in recorded {
                assert_eq!(
                    fs::read(game.join(path)).unwrap(),
                    bytes,
                    "{context}: {path}"
                );
            }
            assert_eq!(
                fs::read(game.join("System/User.ini")).unwrap(),
                b"[binds] A",
                "{context}"
            );
        };
        check("restored");

        let failed = build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &slot,
            || false,
            |staging| {
                staged(staging, &GAME_FILES[..1]);
                Err("the build failed".to_string())
            },
            |_| {},
        );
        assert_eq!(failed.unwrap_err(), "the build failed");
        check("a rebuild that failed");

        let cancelled = build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &slot,
            || false,
            |staging| {
                let record = staged(staging, &GAME_FILES);
                CANCEL.store(true, Ordering::Relaxed);
                Ok(record)
            },
            |_| {},
        );
        assert_eq!(cancelled.unwrap_err(), "cancelled");
        CANCEL.store(false, Ordering::Relaxed);
        check("a rebuild that was cancelled");

        build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &slot,
            || false,
            |staging| Ok(staged(staging, &GAME_FILES)),
            |_| {},
        )
        .unwrap();
        check("a rebuild that switched in");
    }

    /// The previous build as Repair and an agreed Update read it: one whose
    /// folder can't be identified is a refusal with what to do, never a
    /// question (which no answer could settle); a readable one that differs
    /// from what was shown is asked about again.
    #[test]
    fn an_unidentified_previous_build_is_refused_and_a_different_one_asked_about() {
        let shown = PreviousBuild {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
            sha256: digest(2),
            set_aside_at: Some(1),
            note: Some("1 nonce".into()),
            tree: Some("1:2:3".into()),
        };
        let unidentified = PreviousBuild {
            tree: None,
            ..shown.clone()
        };
        for agreed in [None, Some(&shown), Some(&unidentified)] {
            assert_eq!(
                judge_previous(Some(unidentified.clone()), agreed),
                Err(PREVIOUS_UNIDENTIFIED.to_string())
            );
        }
        let other = PreviousBuild {
            tree: Some("1:9:3".into()),
            ..shown.clone()
        };
        assert_eq!(
            judge_previous(Some(other.clone()), Some(&shown)),
            Ok(Some(other))
        );
        assert_eq!(judge_previous(Some(shown.clone()), Some(&shown)), Ok(None));
        assert_eq!(judge_previous(None, None), Ok(None));
    }

    /// Install, Update and Clean reinstall take only a concrete offer, a
    /// build or files only: a click without one, which let an Update shown
    /// for files switch builds after a failed check, is not a request they
    /// accept.
    #[test]
    fn an_install_without_an_offer_is_not_a_request() {
        assert!(serde_json::from_value::<OfferArg>(serde_json::Value::Null).is_err());
        assert!(serde_json::from_str::<OfferArg>(r#"{"kind":"files"}"#).is_ok());
    }

    /// What the tab offered binds the click: a files-only Update that would
    /// now switch builds, another build, architecture or archive is refused
    /// for a fresh offer; a refresh of the manifest that changes none of
    /// that is not.
    #[test]
    fn an_install_does_only_what_the_tab_offered() {
        let m = manifest_with_installer(None);
        let state = Ut99State::default();
        let rc7 = Ut99Offer::Build {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
            sha256: digest(1),
        };
        assert!(offer_holds(&rc7, &m, &state, false));
        assert!(offer_holds(&Ut99Offer::Files, &m, &state, true));
        // A metadata refresh (later sequence and expiry, same build) changes
        // neither offer, a files-only retry included.
        let mut refreshed = m.clone();
        refreshed.sequence = 2;
        refreshed.expires_at += chrono::Duration::days(30);
        assert!(offer_holds(&rc7, &refreshed, &state, false));
        assert!(offer_holds(&Ut99Offer::Files, &refreshed, &state, true));

        // A new patch appeared: files only became a switch, and the build
        // offered is not the one selected.
        let mut newer = m.clone();
        newer.stable.tag = "v469f-rc8".into();
        newer.stable.windows_amd64.as_mut().unwrap().sha256 = digest(5);
        assert!(!offer_holds(&Ut99Offer::Files, &newer, &state, false));
        assert!(!offer_holds(&rc7, &newer, &state, false));
        // The same release re-issued with another archive.
        let mut reissued = m.clone();
        reissued.stable.windows_amd64.as_mut().unwrap().sha256 = digest(6);
        assert!(!offer_holds(&rc7, &reissued, &state, false));
        // Only the 32-bit build left for this PC.
        let mut x86 = m.clone();
        x86.stable.windows_x86 = x86.stable.windows_amd64.take();
        assert!(!offer_holds(&rc7, &x86, &state, false));
        // A build was offered, but only files would be put back now.
        assert!(!offer_holds(&rc7, &m, &state, true));
    }

    /// A Repair of the game's files stops at its start, before the
    /// manifest's sources or any download, on a `game.old` the launcher did
    /// not make, as an Update does; nothing in the root changes.
    #[test]
    fn a_repair_refuses_a_foreign_previous_build_before_anything_else() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let live = record(&["System/UnrealTournament.exe"]);
        built(&game_dir(&root), &live);
        fs::create_dir_all(old_dir(&root)).unwrap();
        fs::write(old_dir(&root).join("MyBackup.dat"), b"the player's backup").unwrap();
        let state_file = abs(&dir, STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(installed_from(&live));
        })
        .unwrap();
        let before = snapshot(&root);
        assert_eq!(
            repair_start(&state_file, None).unwrap_err(),
            FOREIGN_OLD_UPDATE
        );
        assert_eq!(snapshot(&root), before);

        // A previous build of the launcher's: the start names it, unless it
        // is the one agreed to.
        fs::remove_dir_all(old_dir(&root)).unwrap();
        built(&old_dir(&root), &live);
        let (_, _, unagreed) = repair_start(&state_file, None).unwrap();
        let shown = unagreed.unwrap();
        assert_eq!(shown.tag, live.tag);
        assert_eq!(repair_start(&state_file, Some(&shown)).unwrap().2, None);
    }

    /// The patch of the installed build is neither kept nor offered: Repair
    /// says so and switches to nothing else.
    #[test]
    fn a_repair_without_the_installed_build_s_patch_is_refused() {
        let offered = Artifact {
            url: "https://example.test/patch".into(),
            sha256: digest(1),
            size_bytes: 1,
        };
        assert_eq!(patch_source(true, None), Ok(None));
        assert_eq!(patch_source(true, Some(&offered)), Ok(None));
        assert_eq!(patch_source(false, Some(&offered)), Ok(Some(&offered)));
        assert_eq!(patch_source(false, None), Err(PATCH_GONE.to_string()));
        // The manifest offers only another build of the release: not it.
        let m = manifest_with_tree(None);
        assert_eq!(
            m.patch_offered("v469f-rc7", Arch::WindowsAmd64, &digest(3)),
            None
        );
        assert!(PATCH_GONE.contains("doesn't switch to another build"));
    }

    /// Before anything is downloaded, a same-build repair says which of its
    /// two sources is gone: the patch (neither kept nor offered) or PG's
    /// file list of the build (the patch is kept, the build left the
    /// manifest). Each refusal names what is true.
    #[test]
    fn a_repair_names_the_patch_or_the_list_that_is_gone() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let never = |_: String, _: u64| -> std::future::Ready<Result<Vec<u8>, ncp_net::NetError>> {
            panic!("nothing is fetched")
        };
        let sources = |m: &Ut99Manifest, r: &BuildRecord, kept: Option<u64>| {
            tauri::async_runtime::block_on(repair_sources(m, r, kept, false, never))
        };
        let no_list = manifest_with_tree(None);
        // Another patch archive than the manifest's, none kept.
        let other_patch = BuildRecord {
            sha256: digest(3),
            ..record(&["System/UnrealTournament.exe"])
        };
        assert_eq!(
            sources(&no_list, &other_patch, None),
            Err(PATCH_GONE.to_string())
        );
        // That patch kept here, the build on offer without a list.
        assert_eq!(
            sources(&no_list, &other_patch, Some(7)),
            Err(LIST_GONE.to_string())
        );
        // The build's tag left the manifest; its patch is kept.
        let left = BuildRecord {
            tag: "v469e".into(),
            ..other_patch.clone()
        };
        assert_eq!(
            sources(&no_list, &left, Some(7)),
            Err(LIST_GONE.to_string())
        );

        // Patch on offer and its list published: both are had.
        let (entry, body) = published(dir.path(), digest(1), &GAME_FILES);
        let with_list = manifest_with_tree(Some(&entry));
        let offered = record(&["System/UnrealTournament.exe"]);
        let (size, list) = tauri::async_runtime::block_on(repair_sources(
            &with_list,
            &offered,
            None,
            false,
            |_, _| std::future::ready(Ok(body.clone())),
        ))
        .unwrap();
        assert_eq!(size, 1);
        assert_eq!(list.unwrap().files.len(), 2);
    }

    /// The game is started while an update downloads and builds: the new
    /// tree is built, but it is not switched in.
    #[test]
    fn a_game_started_during_the_build_stops_the_switch() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let live = BuildRecord {
            sha256: digest(1),
            ..record(&["System/UnrealTournament.exe"])
        };
        built(&game_dir(&root), &live);
        fs::write(game_dir(&root).join("System").join("User.ini"), b"[mine]").unwrap();
        let incoming = BuildRecord {
            sha256: digest(2),
            ..record(&["System/UnrealTournament.exe"])
        };
        let running = std::cell::Cell::new(false);

        let err = build_and_switch(
            &root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || running.get(),
            |staging| {
                built(staging, &incoming);
                running.set(true);
                Ok(incoming.clone())
            },
            |_| panic!("switched under the game"),
        )
        .unwrap_err();
        assert_eq!(err, STARTED_DURING_INSTALL);
        assert_eq!(BuildRecord::load(&game_dir(&root)).unwrap(), live);
        assert_eq!(
            fs::read(game_dir(&root).join("System").join("User.ini")).unwrap(),
            b"[mine]"
        );
        assert_eq!(BuildRecord::load(&staging_dir(&root)).unwrap(), incoming);
        assert!(!journal_path(&root).exists());
        assert!(!old_dir(&root).exists());
    }

    /// Someone else's folder at `game.old` (ordinary files, a demo, a
    /// screenshot) next to a build the launcher left in `game.new`: Update
    /// and Reinstall stop before anything is cleared, built or switched.
    #[test]
    fn update_and_reinstall_stop_at_a_foreign_previous_build() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let live = record(&["System/UnrealTournament.exe"]);
        built(&game_dir(&root), &live);
        for (rel, bytes) in [
            ("notes.txt", &b"mine"[..]),
            ("Demos/final.dem", &b"demo"[..]),
            ("Screenshots/shot.png", &b"png"[..]),
        ] {
            let file = old_dir(&root).join(rel);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, bytes).unwrap();
        }
        let left = BuildRecord {
            sha256: digest(3),
            ..record(&["System/UnrealTournament.exe"])
        };
        built(&staging_dir(&root), &left);
        let demo = staging_dir(&root).join("Demos").join("left.dem");
        fs::create_dir_all(demo.parent().unwrap()).unwrap();
        fs::write(&demo, b"left").unwrap();
        let state_file = abs(&dir, STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(installed_from(&live));
        })
        .unwrap();
        let state = state::read(&state_file).unwrap();
        let trees = snapshot(&root);

        for (reinstall, refusal) in [(false, FOREIGN_OLD_UPDATE), (true, FOREIGN_OLD_REINSTALL)] {
            let err =
                settle_root(&state_file, state.clone(), None, reinstall, |_| false).unwrap_err();
            assert_eq!(err, refusal);
            let err = build_and_switch(
                &root,
                reinstall,
                MayReplace::Any,
                None,
                &crate::ut99::boundary_tests::Slot,
                || false,
                |_| panic!("built next to a foreign game.old"),
                |_| panic!("switched next to a foreign game.old"),
            )
            .unwrap_err();
            assert_eq!(err, refusal);
            assert_eq!(snapshot(&root), trees, "nothing moved");
            assert_eq!(state::read(&state_file).unwrap(), state);
        }
    }

    /// The player clicks Cancel while the install still fetches the signed
    /// manifest, and picked a folder an earlier install left mid-switch:
    /// nothing is taken over, put in order or recorded.
    #[test]
    fn a_cancel_during_the_fetch_takes_no_folder_over() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = interrupted_switch(&dir);
        let state_file = abs(&dir, "other").join(STATE_FILE);
        let trees = snapshot(&root);

        let installing = Installing::start();
        assert!(ut99_cancel(), "the fetch is still running");
        let err = settle_root(
            &state_file,
            Ut99State::default(),
            Some(root.clone()),
            false,
            |_| false,
        )
        .unwrap_err();
        drop(installing);
        assert_eq!(err, "cancelled");
        assert!(journal_path(&root).exists());
        assert_eq!(snapshot(&root), trees, "nothing moved");
        assert!(!state_file.exists(), "no folder was recorded");

        // Without a cancel the same folder is taken over, and a cancel after
        // that is refused.
        let installing = Installing::start();
        let settled = settle_root(
            &state_file,
            Ut99State::default(),
            Some(root.clone()),
            false,
            |_| false,
        );
        assert!(matches!(settled, Ok(Settled::Adopted)), "{settled:?}");
        assert!(!ut99_cancel());
        drop(installing);
        assert!(!journal_path(&root).exists());
        let state = state::read(&state_file).unwrap();
        assert_eq!(state.install_path.as_deref(), Some(root.as_path()));
    }

    /// A picked path is judged by its shape before the launcher looks at
    /// what is there: a folder it could take over, reached by a path that
    /// steps up, is refused and nothing is taken over or recorded.
    #[test]
    fn a_picked_path_of_a_shape_never_used_is_not_taken_over() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = interrupted_switch(&dir);
        let state_file = abs(&dir, "other").join(STATE_FILE);
        let trees = snapshot(&root);
        let up = root.join("..").join(root.file_name().unwrap());

        let installing = Installing::start();
        let err = settle_root(&state_file, Ut99State::default(), Some(up), false, |_| {
            false
        })
        .unwrap_err();
        drop(installing);
        assert!(err.contains("full folder path"), "{err}");
        assert!(journal_path(&root).exists());
        assert_eq!(snapshot(&root), trees, "nothing moved");
        assert!(!state_file.exists(), "no folder was recorded");
    }

    /// With no install recorded, a picked folder an earlier install made is
    /// guarded by the game running from inside THAT folder: the state names
    /// nothing yet, so a look at the recorded install would see no game.
    /// A copy of the game somewhere else does not stop the take-over.
    #[test]
    fn a_picked_folder_is_guarded_by_the_game_running_from_it() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use super::super::process::{running_in, Running};
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = interrupted_switch(&dir);
        let state_file = abs(&dir, "other").join(STATE_FILE);
        let trees = snapshot(&root);
        let ours = [Running {
            name: "UnrealTournament.exe".into(),
            exe: Some(game_dir(&root).join("System").join("UnrealTournament.exe")),
        }];
        let elsewhere = [Running {
            name: "UnrealTournament.exe".into(),
            exe: Some(
                abs(&dir, "copy")
                    .join("System")
                    .join("UnrealTournament.exe"),
            ),
        }];

        let installing = Installing::start();
        let err = settle_root(
            &state_file,
            Ut99State::default(),
            Some(root.clone()),
            false,
            |r| running_in(r, &ours, false),
        )
        .unwrap_err();
        assert_eq!(
            err,
            "Close Unreal Tournament first — the launcher has to check that folder's game."
        );
        // Its recovery refuses on its own too.
        assert_eq!(
            adopt(&state_file, &root, || running_in(&root, &ours, false)).unwrap_err(),
            String::from(RecoverError::GameOpen)
        );
        assert!(journal_path(&root).exists());
        assert_eq!(snapshot(&root), trees, "nothing moved");
        assert!(!state_file.exists(), "no folder was recorded");

        let settled = settle_root(
            &state_file,
            Ut99State::default(),
            Some(root.clone()),
            false,
            |r| running_in(r, &elsewhere, false),
        );
        drop(installing);
        assert!(matches!(settled, Ok(Settled::Adopted)), "{settled:?}");
        assert!(!journal_path(&root).exists());
        let state = state::read(&state_file).unwrap();
        assert_eq!(state.install_path.as_deref(), Some(root.as_path()));
    }

    /// A cancel taken during the fetch also stops a fresh install before its
    /// folder is made, and an update before the recorded folder's pending
    /// switch is put in order.
    #[test]
    fn a_cancel_during_the_fetch_prepares_and_recovers_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _flags = flags();
        let dir = tempfile::tempdir().unwrap();
        let fresh = abs(&dir, "new").join("UnrealTournament99");
        let fresh_state = abs(&dir, "fresh").join(STATE_FILE);
        let installing = Installing::start();
        assert!(ut99_cancel());
        let err = settle_root(
            &fresh_state,
            Ut99State::default(),
            Some(fresh.clone()),
            false,
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err, "cancelled");
        assert!(!fresh.exists(), "no folder or marker was made");
        assert!(!fresh_state.exists(), "no folder was recorded");

        let (root, state_file) = interrupted_switch(&dir);
        let trees = snapshot(&root);
        let state = state::read(&state_file).unwrap();
        let err = settle_root(&state_file, state.clone(), None, false, |_| false).unwrap_err();
        drop(installing);
        assert_eq!(err, "cancelled");
        assert!(journal_path(&root).exists());
        assert_eq!(snapshot(&root), trees, "nothing moved");
        assert_eq!(state::read(&state_file).unwrap(), state);
    }

    const GAME_INI: &str = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\nWindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n[ALAudio.ALAudioSubsystem]\r\nUseHRTF=Enable\r\n";

    /// An installed game with `game_ini` as its `UnrealTournament.ini`.
    /// Returns (dir, state file, the ini's path).
    fn installed_with(game_ini: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let system = game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        record(&["System/UnrealTournament.exe"])
            .save(&game_dir(&root))
            .unwrap();
        let ini = system.join("UnrealTournament.ini");
        fs::write(&ini, game_ini).unwrap();
        let state_file = abs(&dir, STATE_FILE);
        state::update(&state_file, |s| s.install_path = Some(root.clone())).unwrap();
        (dir, state_file, ini)
    }

    #[test]
    fn a_setting_change_is_refused_while_the_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(GAME_INI);
        let edits = tune::renderer_edits("VulkanDrv.VulkanRenderDevice").unwrap();
        let err = write_installed(&state_file, &edits, |_| true).unwrap_err();
        assert!(err.contains("Close Unreal Tournament"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), GAME_INI);

        write_installed(&state_file, &edits, |_| false).unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            GAME_INI.replace("D3D11Drv.D3D11RenderDevice", "VulkanDrv.VulkanRenderDevice")
        );
        write_installed(&state_file, &[tune::hrtf_edit(false)], |_| false).unwrap();
        let settings = installed_settings(ini.parent().unwrap().parent().unwrap(), None).unwrap();
        assert_eq!(
            settings.renderer.as_deref(),
            Some("VulkanDrv.VulkanRenderDevice")
        );
        assert!(settings.renderer_offered && !settings.headphone_audio);
    }

    #[test]
    fn the_borderless_box_writes_the_screen_mode_and_is_refused_while_the_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let desktop = Display {
            width: 2560,
            height: 1440,
            current_hz: 165,
            max_hz: 165,
        };
        let game_ini = format!("{GAME_INI}\r\n[WinDrv.WindowsClient]\r\nWindowedViewportX=1280\r\nWindowedViewportY=720\r\nStartupFullscreen=True\r\nStartupBorderless=False\r\n");
        let (_dir, state_file, ini) = installed_with(&game_ini);
        let game = ini.parent().unwrap().parent().unwrap();
        let mode = || {
            installed_settings(game, Some(&desktop))
                .unwrap()
                .screen_mode
        };
        assert_eq!(mode(), Some(ScreenMode::Fullscreen));

        let on = screen_mode_edits(true, Some(&desktop)).unwrap();
        let off = screen_mode_edits(false, Some(&desktop)).unwrap();
        for edits in [&on, &off] {
            let err = write_installed(&state_file, edits, |_| true).unwrap_err();
            assert_eq!(err, GAME_RUNNING_CHANGE);
            assert_eq!(fs::read_to_string(&ini).unwrap(), game_ini);
        }

        write_installed(&state_file, &on, |_| false).unwrap();
        assert_eq!(mode(), Some(ScreenMode::Borderless));
        write_installed(&state_file, &off, |_| false).unwrap();
        assert_eq!(mode(), Some(ScreenMode::Fullscreen));

        // Without the desktop's size only fullscreen can be chosen.
        assert_eq!(screen_mode_edits(true, None).unwrap_err(), NO_DESKTOP_SIZE);
        assert_eq!(screen_mode_edits(false, None).unwrap(), off);
    }

    #[test]
    fn a_setting_change_without_an_install_is_refused() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let state_file = abs(&dir, STATE_FILE);
        let err = write_installed(&state_file, &[tune::hrtf_edit(true)], |_| {
            panic!("looked for the game")
        })
        .unwrap_err();
        assert!(err.contains("isn't installed"), "{err}");
    }

    #[test]
    fn status_reads_a_custom_renderer_and_autodetect_from_the_ini() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let custom = GAME_INI
            .replace("D3D11Drv.D3D11RenderDevice", "SoftDrv.SoftwareRenderDevice")
            .replace("UseHRTF=Enable", "UseHRTF=Autodetect");
        let (_dir, state_file, _) = installed_with(&custom);
        recover_and_sync(
            &state_file,
            &state::read(&state_file).unwrap().install_path.unwrap(),
        )
        .unwrap();
        let s = current_status(&state_file, None).unwrap();
        let settings = s.settings.unwrap();
        assert_eq!(
            settings.renderer.as_deref(),
            Some("SoftDrv.SoftwareRenderDevice")
        );
        assert!(!settings.renderer_offered);
        assert!(!settings.headphone_audio);
        assert_eq!(settings.renderers.len(), 6);
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            json["renderers"][0]["id"],
            "ICBINDx11Drv.ICBINDx11RenderDevice"
        );
        assert_eq!(json["renderers"][0]["label"], "ICBIND (default)");
        assert_eq!(json["renderers"][3]["label"], "OpenGL");
        assert_eq!(json["renderers"][4]["label"], "XOpenGL");
        assert_eq!(json["renderers"][5]["label"], "Direct3D 9");

        // Keys that disagree name no renderer at all.
        let mixed = GAME_INI.replacen(
            "D3D11Drv.D3D11RenderDevice",
            "VulkanDrv.VulkanRenderDevice",
            1,
        );
        let (_dir, state_file, _) = installed_with(&mixed);
        let game = game_dir(&state::read(&state_file).unwrap().install_path.unwrap());
        let settings = installed_settings(&game, None).unwrap();
        assert_eq!(settings.renderer, None);
        assert!(!settings.renderer_offered);
        assert!(settings.headphone_audio);
    }

    /// The preset's frame rate lines: both client sections and a renderer
    /// section that also has the key.
    const CAPPED_INI: &str = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\nWindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\nViewportManager=WinDrv.WindowsClient\r\n\r\n[WinDrv.WindowsClient]\r\nFrameRateLimit=0\r\n\r\n[SDLDrv.SDLClient]\r\nFrameRateLimit=0\r\n\r\n[D3D9Drv.D3D9RenderDevice]\r\nFrameRateLimit=0\r\n";

    fn limit_edits(limit: Option<f64>) -> Vec<Edit<'static>> {
        tune::frame_rate_limit_edits(frame_rate_limit_value(limit).unwrap()).to_vec()
    }

    #[test]
    fn the_frame_rate_limit_writes_both_client_sections_and_nothing_else() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(CAPPED_INI);
        write_installed(&state_file, &limit_edits(Some(240.0)), |_| false).unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            CAPPED_INI.replacen("FrameRateLimit=0", "FrameRateLimit=240", 2)
        );
        let game = ini.parent().unwrap().parent().unwrap();
        assert_eq!(
            installed_settings(game, None).unwrap().frame_rate_limit,
            Some(240)
        );

        // Empty and 0 both turn it off: 0 in both sections.
        for off in [None, Some(0.0)] {
            write_installed(&state_file, &limit_edits(Some(144.0)), |_| false).unwrap();
            write_installed(&state_file, &limit_edits(off), |_| false).unwrap();
            assert_eq!(fs::read_to_string(&ini).unwrap(), CAPPED_INI);
            assert_eq!(
                installed_settings(game, None).unwrap().frame_rate_limit,
                None
            );
        }
    }

    #[test]
    fn a_frame_rate_limit_out_of_range_is_refused() {
        for bad in [29.0, 1001.0, 60.5, -1.0, f64::NAN, f64::INFINITY, 1e12] {
            let err = frame_rate_limit_value(Some(bad)).unwrap_err();
            assert_eq!(
                err, "Type a frame rate limit from 30 to 1000, or leave it empty for no limit.",
                "{bad}"
            );
        }
        assert_eq!(frame_rate_limit_value(Some(30.0)), Ok(30));
        assert_eq!(frame_rate_limit_value(Some(1000.0)), Ok(1000));
        assert_eq!(frame_rate_limit_value(Some(0.0)), Ok(0));
        assert_eq!(frame_rate_limit_value(None), Ok(0));
    }

    #[test]
    fn a_frame_rate_limit_change_is_refused_while_the_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(CAPPED_INI);
        let err = write_installed(&state_file, &limit_edits(Some(240.0)), |_| true).unwrap_err();
        assert!(err.contains("Close Unreal Tournament"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), CAPPED_INI);
    }

    /// Which frame rate note the top of the tab shows for an installed
    /// build and the game's own cap.
    #[test]
    fn the_frame_rate_note_follows_the_build_and_the_cap() {
        use FrameCapNote::{Driver, SetHere};
        for (tag, limit, note) in [
            ("v469f-rc7", None, Some(Driver)),
            ("v469f-rc7", Some(240), Some(Driver)),
            ("v469e", None, Some(Driver)),
            ("v469f-rc8", None, Some(SetHere)),
            ("v469f-rc8", Some(240), None),
            ("v469f", None, Some(SetHere)),
            ("v469f", Some(240), None),
            ("nightly", None, Some(Driver)),
            ("nightly", Some(240), Some(Driver)),
        ] {
            assert_eq!(frame_cap_note(tag, limit), note, "{tag} {limit:?}");
        }
        let json = serde_json::to_value(SetHere).unwrap();
        assert_eq!(json, "set_here");
    }

    #[test]
    fn status_carries_the_frame_rate_note_of_the_installed_build() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(CAPPED_INI);
        let root = state::read(&state_file).unwrap().install_path.unwrap();
        recover_and_sync(&state_file, &root).unwrap();
        // The test record is RC7: the driver note, whatever the cap.
        let s = current_status(&state_file, None).unwrap();
        assert_eq!(s.frame_cap_note, Some(FrameCapNote::Driver));
        assert!(s.installed.unwrap().weak_frame_limiter);
        // RC8 with the cap off, then on.
        let mut rc8 = BuildRecord::load(&game_dir(&root)).unwrap();
        rc8.tag = "v469f-rc8".to_string();
        rc8.save(&game_dir(&root)).unwrap();
        recover_and_sync(&state_file, &root).unwrap();
        let s = current_status(&state_file, None).unwrap();
        assert!(!s.installed.unwrap().weak_frame_limiter);
        assert_eq!(s.frame_cap_note, Some(FrameCapNote::SetHere));
        write_installed(&state_file, &limit_edits(Some(240.0)), |_| false).unwrap();
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("FrameRateLimit=240"));
        let s = current_status(&state_file, None).unwrap();
        assert_eq!(s.settings.unwrap().frame_rate_limit, Some(240));
        assert_eq!(s.frame_cap_note, None);
    }

    /// Bytes a runtime DLL check reads as version 14.44: a
    /// `VS_FIXEDFILEINFO` signature, its struct version, then
    /// `dwFileVersionMS`.
    fn good_dll() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x80];
        bytes.extend_from_slice(&[0xBD, 0x04, 0xEF, 0xFE]);
        bytes.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        bytes.extend_from_slice(&((14u32 << 16) | 44).to_le_bytes());
        bytes.extend_from_slice(&[0u8; 16]);
        bytes
    }

    /// [`start_from`] for a test: says whether the game program was
    /// started.
    fn play(state_file: &Path, system: Option<RuntimeState>) -> (Result<(), String>, bool) {
        let started = std::cell::Cell::new(false);
        let done = start_from(
            state_file,
            &[],
            system,
            |_, _| Ok(()),
            |_, _, _, _| {
                started.set(true);
                Ok(())
            },
        );
        (done, started.get())
    }

    /// Under Wine the 64-bit build needs Microsoft's runtime files next to
    /// it. After an install whose placing of them failed, the status says so
    /// (read from disk), Play refuses naming Update without any network
    /// call, Update puts them back, and then Play starts the game, again
    /// without any network call.
    #[test]
    fn missing_runtime_files_are_reported_refused_by_play_and_repaired_by_update() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        use super::super::net_count;
        let wine = Some(RuntimeState::WineBuiltin);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let system = game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        let built = record(&["System/UnrealTournament.exe"]);
        built.save(&game_dir(&root)).unwrap();
        fs::write(system.join("UnrealTournament.exe"), b"MZ").unwrap();
        let state_file = abs(&dir, STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(installed_from(&built));
        })
        .unwrap();

        let status = current_status_with(&state_file, None, wine, |_| false).unwrap();
        assert!(status.runtime_files_missing);
        assert!(!status.vc_runtime_missing);

        let network = net_count::now();
        let (refused, started) = play(&state_file, wine);
        assert_eq!(refused, Err(RUNTIME_FILES_MISSING.to_string()));
        assert!(!started);
        assert_eq!(net_count::now(), network, "Play made a network call");

        // Update's runtime step, its download stood in for by the files.
        let placed = tauri::async_runtime::block_on(repair_runtime(
            &game_dir(&root),
            Arch::WindowsAmd64,
            wine,
            || async {
                vcruntime::DLLS
                    .iter()
                    .try_for_each(|dll| fs::write(system.join(dll), good_dll()))
                    .map_err(|e| e.to_string())
            },
        ));
        assert_eq!(placed, Ok(None));
        assert!(
            !current_status_with(&state_file, None, wine, |_| false)
                .unwrap()
                .runtime_files_missing
        );
        // Nothing left to repair: the step does not even try.
        let again = tauri::async_runtime::block_on(repair_runtime(
            &game_dir(&root),
            Arch::WindowsAmd64,
            wine,
            || async { panic!("fetched files that are there") },
        ));
        assert_eq!(again, Ok(None));

        let network = net_count::now();
        let (played, started) = play(&state_file, wine);
        assert_eq!(played, Ok(()));
        assert!(started);
        assert_eq!(net_count::now(), network, "Play made a network call");
    }

    /// After Play the tab polls whether our game runs (Launching), shows
    /// Playing while it does, and refreshes from what is on disk once it is
    /// closed: the status and the settings check from the list this session
    /// holds. None of it makes a network call, and a copy of the game in
    /// another folder is neither Playing nor its end.
    #[test]
    fn launching_playing_and_closing_make_no_network_call() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use super::super::net_count;
        use super::super::process::{running_in, Running};
        // The settings check below keeps the required settings under the
        // install slot.
        let _turn = slot_turn();
        let (dir, state_file, _) = installed_with(GAME_INI);
        let root = abs(&dir, "UnrealTournament99");
        state::update(&state_file, |s| {
            s.installed_build = Some(installed_from(&record(&["System/UnrealTournament.exe"])));
        })
        .unwrap();
        let ours = Running {
            name: "UnrealTournament.exe".into(),
            exe: Some(game_dir(&root).join("System").join("UnrealTournament.exe")),
        };
        let elsewhere = Running {
            name: "UnrealTournament.exe".into(),
            exe: Some(
                abs(&dir, "OtherUT")
                    .join("System")
                    .join("UnrealTournament.exe"),
            ),
        };
        let with = |procs: &[Running]| {
            let procs = procs.to_vec();
            move |root: &Path| running_in(root, &procs, false)
        };
        let network = net_count::now();

        // Launching: the poll looks until the game appears.
        assert!(!game_running_at_with(
            &state_file,
            with(std::slice::from_ref(&elsewhere))
        ));
        assert!(game_running_at_with(
            &state_file,
            with(&[elsewhere.clone(), ours.clone()])
        ));
        // Playing, also in a status read meanwhile.
        let playing = current_status_with(&state_file, None, None, with(&[ours])).unwrap();
        assert!(playing.game_running);
        // Closed: the poll sees it, and the tab refreshes from disk only.
        assert!(!game_running_at_with(
            &state_file,
            with(std::slice::from_ref(&elsewhere))
        ));
        let idle = current_status_with(&state_file, None, None, with(&[elsewhere])).unwrap();
        assert!(!idle.game_running);
        // No list held this session: the last answer stays on screen.
        assert_eq!(
            super::super::check::settings_check_local(&state_file, |_| None),
            Ok(None)
        );
        assert_eq!(net_count::now(), network, "a network call on the way");
    }

    /// A setting change into a settings file that is not there says what to
    /// click, without "couldn't change the setting" in front.
    #[test]
    fn a_missing_settings_file_is_one_sentence() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, state_file, ini) = installed_with(GAME_INI);
        fs::remove_file(&ini).unwrap();
        let err = write_installed(&state_file, &[tune::hrtf_edit(true)], |_| false).unwrap_err();
        assert_eq!(
            err,
            "UnrealTournament.ini is missing. To add PG's, click Advanced options, Restore PG settings, UnrealTournament.ini."
        );
    }

    /// The game is started by hand while the runtime files download or are
    /// unpacked: right before the first move it is found running from the
    /// install, so nothing goes into `System` under its own name, the
    /// closed-game sentence is returned and the download stays. Once it is
    /// closed, the next Update places them.
    #[test]
    fn runtime_files_wait_for_a_game_started_during_their_download() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        let game = game_dir(&root);
        let system = game.join("System");
        fs::create_dir_all(&system).unwrap();
        record(&[]).save(&game).unwrap();
        let archive = abs(&dir, "vc-runtime-000000000000.zip");
        fs::write(&archive, b"zip").unwrap();
        let ours = super::super::process::Running {
            name: "UnrealTournament.exe".into(),
            exe: Some(system.join("UnrealTournament.exe")),
        };
        // Started while the files are unpacked.
        let unpacked = std::cell::Cell::new(false);
        let running = |r: &Path| {
            unpacked.get()
                && super::super::process::running_in(r, std::slice::from_ref(&ours), false)
        };
        let stage = |system: &Path| {
            unpacked.set(true);
            Ok(system.to_path_buf())
        };
        let place = |_: &Closed<'_>, system: PathBuf| {
            vcruntime::DLLS
                .iter()
                .try_for_each(|dll| fs::write(system.join(dll), good_dll()))
                .map_err(|e| e.to_string())
        };
        let slot = super::super::boundary_tests::Slot;

        let refused = place_downloaded_runtime(&archive, &root, &slot, &running, stage, |_, _| {
            panic!("wrote into a running game")
        });
        assert_eq!(refused, Err(REPAIR_WHILE_OPEN.to_string()));
        assert_eq!(fs::read_dir(&system).unwrap().count(), 0);
        assert!(archive.is_file(), "the download is kept");

        let closed = |_: &Path| false;
        assert_eq!(
            place_downloaded_runtime(&archive, &root, &slot, &closed, stage, place),
            Ok(())
        );
        assert_eq!(
            runtime_remedy(&game, Arch::WindowsAmd64, Some(RuntimeState::WineBuiltin)),
            Remedy::Nothing
        );
        assert!(!archive.exists(), "the download is deleted once placed");
    }

    /// A setting changed while a switch is pending: the recovery looks for
    /// the game while the journal is there (closed), and the game starts
    /// once it is put in order. The write looks again, fresh, and writes
    /// nothing: no answer of the recovery's look is reused for it.
    #[test]
    fn a_game_started_after_the_recovery_gets_no_setting_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = interrupted_switch(&dir);
        let ini = game_dir(&root).join("System").join("UnrealTournament.ini");
        fs::write(&ini, GAME_INI).unwrap();
        let journal = journal_path(&root);
        let running = |_: &Path| !journal.exists();
        let err = write_installed(&state_file, &[tune::hrtf_edit(false)], running).unwrap_err();
        assert_eq!(err, GAME_RUNNING_CHANGE);
        assert!(!journal.exists(), "the switch was put in order");
        assert_eq!(fs::read_to_string(&ini).unwrap(), GAME_INI);
    }

    /// Play's one boundary entry: the game is closed when Play looks first
    /// and when the entry is entered, and starts after the required
    /// settings are read. The look again right before the write sees it: no
    /// settings file changes, and the last look before the start refuses a
    /// second game.
    #[test]
    fn a_game_started_inside_plays_entry_gets_nothing_written() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let broken = format!("{GAME_INI}\r\n[D3D11Drv.D3D11RenderDevice]\r\nLODBias=2\r\n");
        let (_dir, state_file, ini) = installed_with(&broken);
        let system = ini.parent().unwrap().to_path_buf();
        fs::write(system.join("UnrealTournament.exe"), b"MZ").unwrap();
        let looks = std::cell::Cell::new(0);
        // Play's first look and the entry's see it closed; every later one
        // sees the game.
        let probe = |_: &Path| {
            looks.set(looks.get() + 1);
            looks.get() > 2
        };
        let guarded = std::cell::Cell::new(None);
        let started = std::cell::Cell::new(false);
        let played = start_from_with(
            &state_file,
            &[],
            None,
            &probe,
            |_, inside| {
                guarded.set(Some(inside.is_some()));
                Ok(())
            },
            |_, _, _, _| {
                started.set(true);
                Ok(())
            },
        );
        assert_eq!(played, Err(PLAY_WHILE_RUNNING.to_string()));
        assert!(!started.get());
        assert_eq!(guarded.get(), Some(true), "ready ran inside the entry");
        assert_eq!(fs::read_to_string(&ini).unwrap(), broken);
        assert!(game_dir(
            state::read(&state_file)
                .unwrap()
                .install_path
                .as_ref()
                .unwrap()
        )
        .join("Demos")
        .is_dir());

        // Closed throughout: the required setting is written in the same
        // entry, before the start.
        let closed = |_: &Path| false;
        start_from_with(
            &state_file,
            &[],
            None,
            &closed,
            |_, _| Ok(()),
            |_, _, _, _| Ok(()),
        )
        .unwrap();
        assert!(!fs::read_to_string(&ini).unwrap().contains("LODBias=2\r\n"));
    }

    /// This install's game was started outside the launcher: Play and the
    /// aim trainer's start refuse a second one, write nothing and run no
    /// check. A game running from another folder does not stop them.
    #[test]
    fn play_and_the_trainer_refuse_while_this_install_s_game_runs() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let broken = format!("{GAME_INI}\r\n[D3D11Drv.D3D11RenderDevice]\r\nLODBias=2\r\n");
        let (_dir, state_file, ini) = installed_with(&broken);
        fs::write(ini.with_file_name("UnrealTournament.exe"), b"MZ").unwrap();
        let root = state::read(&state_file).unwrap().install_path.unwrap();
        let start = |probe: &dyn GameProbe, args: &[&str]| {
            let started = std::cell::Cell::new(false);
            let readied = std::cell::Cell::new(false);
            let done = start_from_with(
                &state_file,
                args,
                None,
                probe,
                |_, _| {
                    readied.set(true);
                    Ok(())
                },
                |_, _, _, _| {
                    started.set(true);
                    Ok(())
                },
            );
            (done, readied.get(), started.get())
        };
        let here = |p: &Path| p == root.as_path();
        for args in [&[][..], &["DM-AimRange?game=AimTrainer.ATGame"][..]] {
            assert_eq!(
                start(&here, args),
                (Err(PLAY_WHILE_RUNNING.to_string()), false, false),
                "{args:?}"
            );
            assert_eq!(fs::read_to_string(&ini).unwrap(), broken);
            assert!(!game_dir(&root).join("Demos").exists());
        }
        let elsewhere = |p: &Path| p != root.as_path();
        assert_eq!(start(&elsewhere, &[]), (Ok(()), true, true));
    }

    /// The game program is gone from the game in use: Play points to Verify
    /// & Repair, which makes the same build again, not to an Update of the
    /// build already current.
    #[test]
    fn a_missing_game_program_points_to_verify_and_repair() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let (_dir, state_file, _) = installed_with(GAME_INI);
        let closed = |_: &Path| false;
        let done = start_from_with(
            &state_file,
            &[],
            None,
            &closed,
            |_, _| Ok(()),
            |_, _, _, _| panic!("started without its program"),
        );
        assert_eq!(done, Err(EXE_MISSING.to_string()));
    }

    /// [`start_placing`] for a test, the game closed throughout, in the
    /// caller's turn at the install slot: says whether waiting PG content
    /// was placed, `ready` ran and the game program was started.
    #[cfg(unix)]
    fn start_watched(state_file: &Path) -> (Result<(), String>, bool, bool, bool) {
        let closed = |_: &Path| false;
        let (placed, readied, started) = (
            std::cell::Cell::new(false),
            std::cell::Cell::new(false),
            std::cell::Cell::new(false),
        );
        let done = start_placing(
            state_file,
            &[],
            None,
            &closed,
            |_, _, _| placed.set(true),
            |_, _| {
                readied.set(true);
                Ok(())
            },
            |_, _, _, _| {
                started.set(true);
                Ok(())
            },
        );
        (done, placed.get(), readied.get(), started.get())
    }

    /// The game program, or the `System` folder it is in, is a link to
    /// somewhere else: Play refuses before anything changes. No waiting PG
    /// content is placed, no `Demos` folder made, no settings file written,
    /// and nothing is started.
    #[cfg(unix)]
    #[test]
    fn play_refuses_a_linked_game_program_or_system_folder_before_anything_changes() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let outside = tempfile::tempdir().unwrap();
        let broken = format!("{GAME_INI}\r\n[D3D11Drv.D3D11RenderDevice]\r\nLODBias=2\r\n");
        let elsewhere = outside.path().join("UnrealTournament.exe");
        fs::write(&elsewhere, b"MZ somewhere else").unwrap();
        let link_program = |system: &Path| {
            std::os::unix::fs::symlink(&elsewhere, system.join("UnrealTournament.exe")).unwrap();
        };
        let link_system = |system: &Path| {
            fs::write(system.join("UnrealTournament.exe"), b"MZ").unwrap();
            let moved = outside.path().join("System");
            fs::rename(system, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, system).unwrap();
        };
        type Link<'a> = &'a dyn Fn(&Path);
        let cases: [(Link<'_>, &str); 2] =
            [(&link_program, EXE_LINKED), (&link_system, SYSTEM_LINKED)];
        for (link, refusal) in cases {
            let (_dir, state_file, ini) = installed_with(&broken);
            link(ini.parent().unwrap());
            let root = state::read(&state_file).unwrap().install_path.unwrap();
            let before = snapshot(&root);
            let (done, placed, readied, started) = start_watched(&state_file);
            assert_eq!(done, Err(refusal.to_string()));
            assert!(!placed && !readied && !started, "{refusal}");
            assert_eq!(snapshot(&root), before, "{refusal}");
            assert_eq!(fs::read_to_string(&ini).unwrap(), broken);
            assert!(!game_dir(&root).join("Demos").exists());
        }
    }

    /// One of the settings files the required settings are checked in is a
    /// link to a file somewhere else: Play and the aim trainer's start stop
    /// as for a damaged one, before anything is placed or written, and
    /// nothing is started; the file the link points to keeps its bytes. The
    /// status says why the renderer and frame limit controls are missing
    /// when it is `UnrealTournament.ini`. A missing settings file stops
    /// nothing.
    #[cfg(unix)]
    #[test]
    fn play_refuses_a_linked_settings_file_before_anything_changes() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = slot_turn();
        let broken = format!("{GAME_INI}\r\n[D3D11Drv.D3D11RenderDevice]\r\nLODBias=2\r\n");
        for file in SettingsFile::ALL {
            let outside = tempfile::tempdir().unwrap();
            let (_dir, state_file, ini) = installed_with(&broken);
            let system = ini.parent().unwrap().to_path_buf();
            fs::write(system.join("UnrealTournament.exe"), b"MZ").unwrap();
            fs::write(system.join("User.ini"), "[Engine.PlayerPawn]\r\nBob=0\r\n").unwrap();
            let target = outside.path().join(file.name());
            let at = system.join(file.name());
            if at.exists() {
                fs::rename(&at, &target).unwrap();
            } else {
                fs::write(&target, "[Client]\r\n").unwrap();
            }
            std::os::unix::fs::symlink(&target, &at).unwrap();
            let target_bytes = fs::read(&target).unwrap();
            let root = state::read(&state_file).unwrap().install_path.unwrap();
            let before = snapshot(&root);
            let why = format!(
                "{} in the game's System folder is a link to a file somewhere else. Put the file itself there in place of the link.",
                file.name()
            );
            let (done, placed, readied, started) = start_watched(&state_file);
            assert_eq!(done, Err(why.clone()), "{}", file.name());
            assert!(!placed && !readied && !started, "{}", file.name());
            assert_eq!(snapshot(&root), before, "{}", file.name());
            assert_eq!(fs::read(&target).unwrap(), target_bytes);
            assert!(!game_dir(&root).join("Demos").exists());

            let status = current_status_with(&state_file, None, None, |_| false).unwrap();
            if file == SettingsFile::UnrealTournament {
                assert_eq!(status.settings, None);
                assert_eq!(status.settings_note, Some(why));
            } else {
                assert!(status.settings.is_some());
                assert_eq!(status.settings_note, None);
            }
        }

        // InstaGibPlus.ini missing: the start goes on.
        let (_dir, state_file, ini) = installed_with(GAME_INI);
        fs::write(ini.with_file_name("UnrealTournament.exe"), b"MZ").unwrap();
        let (done, _, _, started) = start_watched(&state_file);
        assert_eq!(done, Ok(()));
        assert!(started);
    }

    /// A Visual C++ runtime file next to the game is a link to a file
    /// somewhere else, one that can't even be read: Play refuses with the
    /// sentence naming it, before anything is placed, written or started,
    /// and the runtime check does not read through it.
    #[cfg(unix)]
    #[test]
    fn play_refuses_a_linked_runtime_file_without_reading_it() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use std::os::unix::fs::PermissionsExt;
        let _turn = slot_turn();
        let outside = tempfile::tempdir().unwrap();
        let (_dir, state_file, ini) = installed_with(GAME_INI);
        let system = ini.parent().unwrap().to_path_buf();
        fs::write(system.join("UnrealTournament.exe"), b"MZ").unwrap();
        for dll in vcruntime::DLLS {
            fs::write(system.join(dll), good_dll()).unwrap();
        }
        let target = outside.path().join("vcruntime140.dll");
        fs::write(&target, good_dll()).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o000)).unwrap();
        fs::remove_file(system.join("vcruntime140.dll")).unwrap();
        std::os::unix::fs::symlink(&target, system.join("vcruntime140.dll")).unwrap();
        let root = state::read(&state_file).unwrap().install_path.unwrap();
        let (done, placed, readied, started) = start_watched(&state_file);
        assert_eq!(
            done,
            Err("vcruntime140.dll in the game's System folder is a link to a file somewhere else. Put the file itself there in place of the link, or delete the link and then open Advanced options and click Verify, then Repair.".to_string())
        );
        assert!(!placed && !readied && !started);
        assert_eq!(fs::read_to_string(&ini).unwrap(), GAME_INI);
        assert!(!game_dir(&root).join("Demos").exists());
    }

    /// The runtime installer's name in the downloads folder is a link to a
    /// file with exactly the signed bytes somewhere else: it is refused
    /// before anything is read or run. The file itself runs.
    #[cfg(unix)]
    #[test]
    fn a_linked_runtime_installer_is_neither_read_nor_run() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let bytes = b"the signed installer";
        let sha256 = hash_of(outside.path(), bytes).sha256;
        let target = outside.path().join("VC_redist.x64.exe");
        fs::write(&target, bytes).unwrap();
        let exe = dir.path().join(vc_redist_file_name(&sha256));
        std::os::unix::fs::symlink(&target, &exe).unwrap();
        let ran = std::cell::Cell::new(false);
        assert_eq!(
            installer_not_linked(&exe),
            Err(INSTALLER_LINKED.to_string())
        );
        let done = run_checked_installer(&exe, &sha256, |_| {
            ran.set(true);
            Ok(Some(0))
        });
        assert_eq!(done, Err(INSTALLER_LINKED.to_string()));
        assert!(!ran.get());
        assert_eq!(fs::read(&target).unwrap(), bytes);

        fs::remove_file(&exe).unwrap();
        fs::write(&exe, bytes).unwrap();
        assert_eq!(installer_not_linked(&exe), Ok(()));
        let done = run_checked_installer(&exe, &sha256, |_| {
            ran.set(true);
            Ok(Some(0))
        });
        assert_eq!(done, Ok(Some(0)));
        assert!(ran.get());
    }

    /// The launcher's `downloads` folder is a link to a folder elsewhere:
    /// it is not made or used, and nothing behind it is written or deleted,
    /// not even an old patch archive a prune would delete in the real one.
    #[cfg(unix)]
    #[test]
    fn a_linked_downloads_folder_is_refused_and_nothing_behind_it_changes() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = abs(&dir, "UnrealTournament99");
        fs::create_dir_all(&root).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let downloads = root.join(DOWNLOADS);
        std::os::unix::fs::symlink(outside.path(), &downloads).unwrap();
        let old = patch_file_name("v469e", Arch::WindowsAmd64, &digest(7));
        fs::write(outside.path().join(&old), b"old patch").unwrap();
        let current = patch_file_name("v469f-rc7", Arch::WindowsAmd64, &digest(1));
        let before = snapshot(outside.path());

        assert!(make_downloads(&downloads).is_err());
        prune_downloads(&root, &downloads, current.clone());
        remove_download(&downloads.join(&old));
        let download = Download {
            sha256: digest(1),
            size: 9,
            path: downloads.join(&current),
            download_phase: "download_patch",
            verify_phase: "verify_patch",
        };
        assert!(download.plain().is_err());
        assert_eq!(snapshot(outside.path()), before);

        // A plain folder is made and used.
        fs::remove_file(&downloads).unwrap();
        make_downloads(&downloads).unwrap();
        fs::write(downloads.join(&old), b"old patch").unwrap();
        prune_downloads(&root, &downloads, current);
        assert!(!downloads.join(&old).exists());
        assert!(download.plain().is_ok());
    }
}

#[cfg(test)]
mod switch_backup_tests {
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};

    use ncp_host::ut99::backup::{self, Reason};
    use ncp_host::ut99::switch::game_dir;

    use super::*;
    use crate::ut99::boundary_tests::installed;

    fn room(_: &Path) -> Option<u64> {
        None
    }

    fn tight(_: &Path) -> Option<u64> {
        Some(512 * 1024)
    }

    fn closed(_: &Path) -> bool {
        false
    }

    fn step(state_file: &Path, root: &Path) -> Option<String> {
        state::read(state_file)
            .unwrap()
            .settings_step(root)
            .map(str::to_string)
    }

    fn user_ini(root: &Path) -> Vec<u8> {
        fs::read(game_dir(root).join("System/User.ini")).unwrap()
    }

    #[test]
    fn the_backup_is_complete_before_the_first_download() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = installed(dir.path());
        let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        fs::remove_file(game_dir(&root).join("System/InstaGibPlus.ini")).unwrap();
        let before = user_ini(&root);
        let (taken, seen) = tauri::async_runtime::block_on(backed_up_then(
            &state_file,
            &root,
            Some(Reason::CleanReinstall),
            room,
            closed,
            || async {
                // The download: the backup is already listed, complete.
                let listed = backup::list(&root).unwrap();
                Ok::<_, String>(listed.len())
            },
        ))
        .unwrap();
        assert_eq!(seen, 1);
        let taken = taken.expect("a backup");
        let listed = backup::list(&root).unwrap();
        assert_eq!(listed[0].id, taken.id);
        assert_eq!(listed[0].meta.reason, Reason::CleanReinstall);
        assert_eq!(listed[0].files(), ["UnrealTournament.ini", "User.ini"]);
        assert!(!listed[0].meta.files[2].present, "InstaGibPlus.ini absent");
        assert_eq!(
            fs::read(
                backup::backups_dir(&root)
                    .join(&taken.id)
                    .join("System/User.ini")
            )
            .unwrap(),
            before
        );
    }

    #[test]
    fn a_backup_that_fails_refuses_before_any_download() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = installed(dir.path());
        let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        let downloaded = AtomicBool::new(false);
        let err = tauri::async_runtime::block_on(backed_up_then(
            &state_file,
            &root,
            Some(Reason::CleanReinstall),
            tight,
            closed,
            || async {
                downloaded.store(true, Ordering::Relaxed);
                Ok::<_, String>(())
            },
        ))
        .unwrap_err();
        assert!(
            err.starts_with("There isn't enough free disk space"),
            "{err}"
        );
        assert!(!downloaded.load(Ordering::Relaxed));
        assert!(backup::list(&root).unwrap().is_empty());
    }

    #[test]
    fn without_a_backup_or_any_settings_file_the_step_runs_with_none() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = installed(dir.path());
        let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        let run = |reason: Option<Reason>| {
            tauri::async_runtime::block_on(backed_up_then(
                &state_file,
                &root,
                reason,
                room,
                closed,
                || async { Ok::<_, String>(()) },
            ))
            .unwrap()
            .0
        };
        assert!(run(None).is_none());
        for name in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
            fs::remove_file(game_dir(&root).join("System").join(name)).unwrap();
        }
        assert!(run(Some(Reason::CleanReinstall)).is_none());
        assert!(backup::list(&root).unwrap().is_empty());
    }

    #[test]
    fn a_settings_command_during_a_reinstall_is_refused_as_busy() {
        let _turn = slot_turn();
        let held = InstallSlot::claim().unwrap();
        assert_eq!(InstallSlot::claim().err().as_deref(), Some(SLOT_TAKEN));
        assert_eq!(claim_for_reset(|| false).err().as_deref(), Some(SLOT_TAKEN));
        drop(held);
    }

    /// An install at `root` the state file names, three backups made
    /// already and three kept: the list is at its limit.
    fn at_the_limit(dir: &Path) -> (PathBuf, PathBuf) {
        let root = installed(dir);
        let state_file = dir.join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(ncp_host::InstalledBuild {
                tag: "v469f-rc7".into(),
                arch: Arch::WindowsAmd64,
                sha256: Sha256Digest::from_bytes([1; 32]),
            });
            s.backups_kept = 3;
            s.set_settings_step(&root, Some("20261219-100000".into()));
        })
        .unwrap();
        for minute in 0..3 {
            let stamp = format!("20261219-0900{minute:02}");
            let three = || 3;
            let plan = backup::Plan {
                now: chrono::Utc::now(),
                stamp: &stamp,
                limit: &three,
                free: &room,
                keys: None,
            };
            boundary::with_closed_owned_game(
                &root,
                &crate::ut99::boundary_tests::Slot,
                &closed,
                Ownership::Installed,
                |inside| backup::capture(inside, Reason::Manual, &plan, &[]),
            )
            .unwrap()
            .unwrap();
        }
        (root, state_file)
    }

    /// A previous build of the launcher's at `game.old`.
    fn previous_build(root: &Path) -> PreviousBuild {
        let old = old_dir(root);
        fs::create_dir_all(old.join("System")).unwrap();
        fs::write(old.join("System/User.ini"), b"[Old]\r\n").unwrap();
        crate::ut99::boundary_tests::record().save(&old).unwrap();
        previous_build_now(root).unwrap().expect("a previous build")
    }

    #[test]
    fn a_repair_that_asks_takes_and_prunes_no_backup() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        let current = previous_build(&root);
        let mut other = current.clone();
        other.set_aside_at = Some(1);
        let before = crate::ut99::boundary_tests::snapshot(&backup::backups_dir(&root));
        // The first call, nothing agreed; a previous build that changed since
        // it was agreed to; and a runtime Windows lacks, not agreed to.
        for (agreed, runtime_agreed, system) in [
            (None, true, None),
            (Some(&other), true, None),
            (
                Some(&current),
                false,
                Some(vcruntime::RuntimeState::Missing),
            ),
        ] {
            let begun = repair_begin(
                &state_file,
                agreed,
                runtime_agreed,
                system,
                true,
                None,
                room,
                closed,
            )
            .unwrap();
            assert!(matches!(begun, RepairBegun::Ask(_)));
            assert_eq!(
                crate::ut99::boundary_tests::snapshot(&backup::backups_dir(&root)),
                before
            );
        }
        assert_eq!(step(&state_file, &root).as_deref(), Some("20261219-100000"));
    }

    #[test]
    fn a_repair_with_every_answer_backs_up_once_then_prunes() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        let current = previous_build(&root);
        let oldest = backup::list(&root).unwrap().last().unwrap().id.clone();
        let before = user_ini(&root);
        let begun = repair_begin(
            &state_file,
            Some(&current),
            true,
            None,
            true,
            None,
            room,
            closed,
        )
        .unwrap();
        assert!(matches!(begun, RepairBegun::Go { .. }));
        let listed = backup::list(&root).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].meta.reason, Reason::RepairGame);
        assert!(listed.iter().all(|b| b.id != oldest), "the oldest went");
        assert_eq!(
            fs::read(
                backup::backups_dir(&root)
                    .join(&listed[0].id)
                    .join("System/User.ini")
            )
            .unwrap(),
            before
        );
        assert_eq!(step(&state_file, &root).as_deref(), Some("20261219-100000"));
        // Without a backup: none.
        repair_begin(
            &state_file,
            Some(&current),
            true,
            None,
            false,
            None,
            room,
            closed,
        )
        .unwrap();
        assert_eq!(backup::list(&root).unwrap()[0].id, listed[0].id);
    }

    fn ids(root: &Path) -> Vec<String> {
        backup::list(root)
            .unwrap()
            .into_iter()
            .map(|b| b.id)
            .collect()
    }

    /// A Repair that stopped to ask again (the previous build changed during
    /// its download) keeps the backup it took: the answer can say so, and
    /// the renewed Repair uses it instead of taking another, so it deletes
    /// no second old backup. Once the settings files changed, it takes a new
    /// one.
    #[test]
    fn a_renewed_repair_uses_the_backup_it_took_while_the_settings_match() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        let current = previous_build(&root);
        let originals = ids(&root);
        let RepairBegun::Go { taken, .. } = repair_begin(
            &state_file,
            Some(&current),
            true,
            None,
            true,
            None,
            room,
            closed,
        )
        .unwrap() else {
            panic!("every answer is in");
        };
        let taken = taken.expect("a backup");
        assert_eq!(taken.pruned.len(), 1);
        let after_first = ids(&root);
        assert_eq!(after_first.len(), 3);
        // It stops to ask again: what it took is kept and can be told.
        note_repair_taken(Some(taken.clone()));
        assert_eq!(repair_taken(&root), Some(taken.clone()));
        assert_eq!(repair_taken(Path::new("/elsewhere")), None);

        let RepairBegun::Go { taken: again, .. } = repair_begin(
            &state_file,
            Some(&current),
            true,
            None,
            true,
            Some(&taken.backup),
            room,
            closed,
        )
        .unwrap() else {
            panic!("every answer is in");
        };
        assert_eq!(again.as_ref(), Some(&taken), "the same backup");
        assert_eq!(ids(&root), after_first, "nothing taken or deleted");
        assert_eq!(
            originals
                .iter()
                .filter(|id| after_first.contains(id))
                .count(),
            2,
            "two originals left"
        );

        // The settings changed meanwhile: a new backup.
        note_repair_taken(again);
        fs::write(game_dir(&root).join("System/User.ini"), b"[Edited]\r\n").unwrap();
        let RepairBegun::Go { taken: third, .. } = repair_begin(
            &state_file,
            Some(&current),
            true,
            None,
            true,
            Some(&taken.backup),
            room,
            closed,
        )
        .unwrap() else {
            panic!("every answer is in");
        };
        let third = third.expect("a backup");
        assert_ne!(third.backup, taken.backup);
        assert_eq!(ids(&root)[0], third.backup);
        assert_eq!(repair_taken(&root), None, "used up");
    }

    /// The backup a Repair took before it asked again belongs to that
    /// question: a Repair that doesn't continue it (the question was
    /// cancelled, a fresh Verify and Repair followed) neither tells nor uses
    /// it, whether or not the backup is still there.
    #[test]
    fn a_fresh_repair_after_a_cancelled_question_has_nothing_of_the_earlier_one() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        let current = previous_build(&root);
        let begin = |agreed: Option<&PreviousBuild>, shown: Option<&str>| {
            repair_begin(&state_file, agreed, true, None, true, shown, room, closed).unwrap()
        };
        let RepairBegun::Go {
            taken: Some(earlier),
            ..
        } = begin(Some(&current), None)
        else {
            panic!("a backup");
        };
        // It stopped to ask again; the player cancelled that question.
        note_repair_taken(Some(earlier.clone()));
        // A fresh Repair that asks first: nothing of the earlier one.
        assert!(matches!(begin(None, None), RepairBegun::Ask(_)));
        assert_eq!(repair_taken(&root), None);
        // Nor once it goes: it takes its own backup.
        note_repair_taken(Some(earlier.clone()));
        let RepairBegun::Go {
            taken: Some(fresh), ..
        } = begin(Some(&current), None)
        else {
            panic!("a backup");
        };
        assert_ne!(fresh.backup, earlier.backup, "not the earlier backup");
        assert_eq!(repair_taken(&root), None);

        // Cancelled again, then Keep 1 and Back up now delete that backup.
        note_repair_taken(Some(fresh.clone()));
        state::update(&state_file, |s| s.backups_kept = 1).unwrap();
        switch_backup(&state_file, &root, Reason::RepairGame, room, closed)
            .unwrap()
            .expect("a backup");
        assert!(!ids(&root).contains(&fresh.backup), "deleted");
        assert!(matches!(begin(None, None), RepairBegun::Ask(_)));
        assert_eq!(repair_taken(&root), None, "not told");
        // Even the question's own continuation can't tell a backup that is
        // gone.
        note_repair_taken(Some(fresh.clone()));
        assert!(matches!(
            begin(None, Some(&fresh.backup)),
            RepairBegun::Ask(_)
        ));
        assert_eq!(repair_taken(&root), None, "gone, not told");
        note_repair_taken(Some(fresh.clone()));
        let RepairBegun::Go {
            taken: Some(last), ..
        } = begin(Some(&current), None)
        else {
            panic!("a backup");
        };
        // A backup of its own, on disk. Its id can equal the deleted one's: ids
        // are to the second, and a deleted backup's id is free again.
        assert!(ids(&root).contains(&last.backup), "not used");
    }

    /// PG's list changed before the switch: the build wasn't switched, and
    /// the backup taken, the old backups deleted and the previous build's
    /// demos moved into the game are still told.
    #[test]
    fn a_list_change_during_repair_tells_what_came_before() {
        let taken = RepairTaken {
            root: PathBuf::from("/r"),
            backup: "20261221-100000".into(),
            pruned: vec!["a".into(), "b".into()],
        };
        let Ut99InstallError::Told(f) =
            repair_stopped(PG_CHANGED_SINCE_VERIFY.into(), Some(&taken), false)
        else {
            panic!("told");
        };
        assert_eq!(f.message, PG_CHANGED_BUILD_NOT_SWITCHED);
        assert!(!f.message.contains("Nothing was changed"));
        assert!(!f.switched && !f.cancelled);
        assert_eq!(
            f.notes,
            [
                REPAIR_BACKUP_MADE,
                "To keep the number of backups you chose, the launcher deleted 2 old backups."
            ]
        );
        let Ut99InstallError::Told(f) = repair_stopped(PG_CHANGED_SINCE_VERIFY.into(), None, true)
        else {
            panic!("told");
        };
        assert_eq!(f.notes, [RECORDINGS_MOVED]);
        // Any other stop is left as it is.
        assert_eq!(
            repair_stopped("cancelled".into(), Some(&taken), true),
            "cancelled"
        );

        // A demo from the previous build that arrives in the game counts.
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game");
        fs::create_dir_all(game.join("demos/Cup")).unwrap();
        fs::create_dir_all(game.join("System/Screenshots")).unwrap();
        fs::write(game.join("demos/Cup/final.dem"), b"d").unwrap();
        fs::write(game.join("System/Screenshots/a.bmp"), b"s").unwrap();
        fs::write(game.join("System/User.ini"), b"u").unwrap();
        let before = recordings_in(&game);
        assert_eq!(before, 2);
        fs::write(game.join("demos/kept-back.dem"), b"d").unwrap();
        assert!(recordings_in(&game) > before);
    }

    #[test]
    fn restore_previous_build_backs_up_the_game_it_leaves() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        previous_build(&root);
        let before = user_ini(&root);
        revert_held(
            &state_file,
            &crate::ut99::boundary_tests::Slot,
            true,
            room,
            closed,
        )
        .unwrap();
        let listed = backup::list(&root).unwrap();
        assert_eq!(listed[0].meta.reason, Reason::RestorePrevious);
        assert_eq!(
            fs::read(
                backup::backups_dir(&root)
                    .join(&listed[0].id)
                    .join("System/User.ini")
            )
            .unwrap(),
            before
        );
        // The game went back; the step is as it was.
        assert_eq!(user_ini(&root), b"[Old]\r\n");
        assert_eq!(step(&state_file, &root).as_deref(), Some("20261219-100000"));
    }

    #[test]
    fn restore_previous_build_refused_for_space_or_without_a_backup_changes_nothing_else() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        previous_build(&root);
        let trees = crate::ut99::boundary_tests::snapshot(&root);
        let err = revert_held(
            &state_file,
            &crate::ut99::boundary_tests::Slot,
            true,
            tight,
            closed,
        )
        .unwrap_err();
        assert!(
            err.starts_with("There isn't enough free disk space"),
            "{err}"
        );
        assert_eq!(crate::ut99::boundary_tests::snapshot(&root), trees);
        let listed = backup::list(&root).unwrap();
        revert_held(
            &state_file,
            &crate::ut99::boundary_tests::Slot,
            false,
            room,
            closed,
        )
        .unwrap();
        assert_eq!(backup::list(&root).unwrap(), listed, "no backup");
        assert_eq!(user_ini(&root), b"[Old]\r\n");
    }

    /// The previous build is looked at once: a look that fails (a file held
    /// for a moment) stops Restore previous build with neither tree moved
    /// and no backup, even when a second look would have found it; one that
    /// finds none says so.
    #[test]
    fn restore_previous_build_whose_one_look_fails_moves_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        previous_build(&root);
        fs::write(game_dir(&root).join("System/User.ini"), b"[Edited]\r\n").unwrap();
        let trees = crate::ut99::boundary_tests::snapshot(&root);
        let listed = backup::list(&root).unwrap();
        let looks = std::cell::Cell::new(0);
        let first_fails = |root: &Path| {
            looks.set(looks.get() + 1);
            if looks.get() == 1 {
                return Err(SwitchError::NotStarted(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "held by another program",
                )));
            }
            previous_build_now(root)
        };
        let err = revert_listing(
            &state_file,
            &crate::ut99::boundary_tests::Slot,
            true,
            room,
            closed,
            &super::super::fill::session_list,
            &first_fails,
        )
        .unwrap_err();
        assert!(err.contains("held by another program"), "{err}");
        assert_eq!(crate::ut99::boundary_tests::snapshot(&root), trees);
        assert_eq!(backup::list(&root).unwrap(), listed, "no backup");

        let none = |_: &Path| -> Result<Option<PreviousBuild>, SwitchError> { Ok(None) };
        let err = revert_listing(
            &state_file,
            &crate::ut99::boundary_tests::Slot,
            true,
            room,
            closed,
            &super::super::fill::session_list,
            &none,
        )
        .unwrap_err();
        assert_eq!(err, NO_PREVIOUS);
        assert_eq!(crate::ut99::boundary_tests::snapshot(&root), trees);
        assert_eq!(backup::list(&root).unwrap(), listed, "no backup");
    }

    #[test]
    fn an_update_that_fails_after_its_backup_keeps_it_and_the_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = at_the_limit(dir.path());
        let game = crate::ut99::boundary_tests::snapshot(&game_dir(&root));
        let err = tauri::async_runtime::block_on(backed_up_then(
            &state_file,
            &root,
            switch_reason(true, false, "v469f-rc8", Arch::WindowsAmd64),
            room,
            closed,
            || async { Err::<(), _>("Couldn't get PG's file list of the game".to_string()) },
        ))
        .unwrap_err();
        assert!(err.starts_with("Couldn't get"));
        let listed = backup::list(&root).unwrap();
        assert_eq!(
            listed[0].meta.reason,
            Reason::Update {
                tag: "v469f-rc8".into(),
                arch: Arch::WindowsAmd64
            }
        );
        assert_eq!(
            crate::ut99::boundary_tests::snapshot(&game_dir(&root)),
            game
        );
        assert_eq!(step(&state_file, &root).as_deref(), Some("20261219-100000"));
    }

    /// Restore PG settings of `User.ini` at `root` as the command does, with
    /// a backup when `backed`, the step noted in `state_file`.
    fn reset_user(
        dir: &Path,
        root: &Path,
        state_file: &Path,
        backed: bool,
    ) -> Result<(Reset, Option<String>), String> {
        let (zip, sha) = crate::ut99::boundary_tests::preset_zip(dir);
        let plan = backup::Plan::new(chrono::Utc::now(), "20261220-120000", &|| 20, None);
        reset_as_step(
            state_file,
            (root, &crate::ut99::boundary_tests::Slot, &|_: &Path| false),
            (&zip, &sha),
            SettingsFile::User,
            &PcSettings::default(),
            backed.then_some(&plan),
        )
    }

    const EARLIER: &str = "20261219-100000";

    /// Restore PG settings is a settings step: with a backup Undo offers it,
    /// without one the step is cleared.
    #[test]
    fn restore_pg_settings_is_the_step_with_or_without_a_backup() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for backed in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = installed(dir.path());
            let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
            state::update(&state_file, |s| {
                s.set_settings_step(&root, Some(EARLIER.into()))
            })
            .unwrap();
            let (reset, note) = reset_user(dir.path(), &root, &state_file, backed).unwrap();
            assert_eq!(note, None);
            assert_eq!(user_ini(&root), b"[Engine.Input]\r\nW=MoveForward\r\n");
            assert_eq!(reset.backup.is_some(), backed);
            assert_eq!(step(&state_file, &root), reset.backup, "{backed}");
        }
    }

    /// Its step can't be recorded before the file is replaced: nothing is
    /// changed and the earlier step stays.
    #[test]
    fn restore_pg_settings_whose_step_cant_be_recorded_changes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = installed(dir.path());
        let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| {
            s.set_settings_step(&root, Some(EARLIER.into()))
        })
        .unwrap();
        let before = user_ini(&root);
        state::refuse_writes(
            &state_file,
            Some(|before, after| before.pending_step.is_none() && after.pending_step.is_some()),
        );
        let err = reset_user(dir.path(), &root, &state_file, true).unwrap_err();
        state::refuse_writes(&state_file, None);
        assert!(err.ends_with("so nothing was changed."), "{err}");
        assert_eq!(user_ini(&root), before);
        assert_eq!(step(&state_file, &root).as_deref(), Some(EARLIER));
    }

    /// The file is replaced but the step can't be settled: the answer keeps
    /// the backup and adds a note; Undo offers this backup, also after the
    /// next start, never the earlier step.
    #[test]
    fn restore_pg_settings_whose_step_cant_be_settled_offers_its_own_backup() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let root = installed(dir.path());
        let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| {
            s.set_settings_step(&root, Some(EARLIER.into()))
        })
        .unwrap();
        state::refuse_writes(
            &state_file,
            Some(|before, after| before.pending_step.is_some() && after.pending_step.is_none()),
        );
        let (reset, note) = reset_user(dir.path(), &root, &state_file, true).unwrap();
        state::refuse_writes(&state_file, None);
        let id = reset.backup.expect("a backup");
        assert!(
            note.as_deref()
                .is_some_and(|n| n.starts_with("The launcher couldn't note this change")),
            "{note:?}"
        );
        assert_eq!(step(&state_file, &root).as_deref(), Some(id.as_str()));
        super::super::backup::settle_left_step(
            &state_file,
            &root,
            ncp_host::ut99::switch::Recovery::Nothing,
        );
        assert!(state::read(&state_file).unwrap().pending_step.is_none());
        assert_eq!(step(&state_file, &root).as_deref(), Some(id.as_str()));
    }
}

/// The settings owed after a switch, through the functions the Update and
/// Restore previous build commands run: noted, switched, settled.
#[cfg(test)]
mod fill_switch_tests {
    use std::cell::Cell;
    use std::fs;
    use std::sync::Arc;

    use ncp_host::ut99::backup::Build;
    use ncp_host::ut99::check::{Index, Known};
    use ncp_host::ut99::switch::{game_dir, old_dir};

    use super::super::fill::{self, List};
    use super::*;

    /// PG's list for a build: settings of `User.ini`, section `Mine`.
    fn list(settings: &[(&str, &str)]) -> Index {
        Index {
            known: settings
                .iter()
                .map(|(key, value)| Known {
                    file: SettingsFile::User,
                    section: "Mine".into(),
                    key: (*key).into(),
                    value: (*value).into(),
                })
                .collect(),
            ..Index::default()
        }
    }

    /// Build A's list: `OldGone`, which the player's file deliberately
    /// lacks, and `Present`, which it has with another value than PG's.
    fn list_a() -> Index {
        list(&[("OldGone", "1"), ("Present", "9")])
    }

    /// Build B's list: A's and `NewKey`, new in B.
    fn list_b() -> Index {
        list(&[("OldGone", "1"), ("Present", "9"), ("NewKey", "7")])
    }

    const PLAYER: &[u8] = b"[Mine]\r\nPresent=1\r\n";
    const FILLED: &[u8] = b"[Mine]\r\nPresent=1\r\nNewKey=7\r\n";

    fn record_of(tag: &str, sha: u8) -> BuildRecord {
        BuildRecord {
            tag: tag.into(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([sha; 32]),
            files: ["System/UnrealTournament.exe".to_string()].into(),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
    }

    fn tree(at: &Path, record: &BuildRecord) {
        fs::create_dir_all(at.join("System")).unwrap();
        fs::write(at.join("System/UnrealTournament.exe"), b"MZ").unwrap();
        record.save(at).unwrap();
    }

    /// An install on build A (`v469f-rc7`) with the player's `User.ini`,
    /// A's list verified (its names recorded as a verification records
    /// them), and automatic backups off.
    fn on_a(dir: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let root = dir.path().join("UnrealTournament99");
        let a = record_of("v469f-rc7", 1);
        tree(&game_dir(&root), &a);
        fs::write(game_dir(&root).join("System/User.ini"), PLAYER).unwrap();
        let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(installed_from(&a));
            s.backups_kept = 0;
        })
        .unwrap();
        state::remember_keys(&state_file, "v469f-rc7", &list_a());
        (root, state_file)
    }

    fn to_b() -> Build {
        Build {
            tag: "v469f-rc8".into(),
            arch: Arch::WindowsAmd64,
        }
    }

    fn build_b(staging: &Path) -> Result<BuildRecord, String> {
        let b = record_of("v469f-rc8", 2);
        tree(staging, &b);
        Ok(b)
    }

    /// B's list once the session holds it; none before.
    fn holds_b(tag: &str) -> List {
        if tag == "v469f-rc8" {
            List::Held(Arc::new(list_b()))
        } else {
            List::Unknown
        }
    }

    fn user(root: &Path) -> Vec<u8> {
        fs::read(game_dir(root).join("System/User.ini")).unwrap()
    }

    fn owed(state_file: &Path) -> bool {
        state::read(state_file).unwrap().owed_fill.is_some()
    }

    /// Switch to B as the Update command does, `running` asked for the game.
    fn update(
        root: &Path,
        state_file: &Path,
        running: impl Fn() -> bool,
        switching: impl Fn(u64),
    ) -> Result<BuildRecord, Ut99InstallError> {
        let carry = Carry {
            state_file,
            fresh: false,
            to: to_b(),
            list_for: &holds_b,
            settings_step: None,
        };
        switch_and_settle(
            &carry,
            root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            running,
            build_b,
            switching,
        )
    }

    #[test]
    fn an_update_adds_pg_s_value_for_the_settings_new_in_the_build_it_switches_to() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        update(&root, &state_file, || false, |_| {}).unwrap();
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc8");
        assert_eq!(
            state::read(&state_file)
                .unwrap()
                .installed_build
                .unwrap()
                .tag,
            "v469f-rc8"
        );
        // `NewKey` got PG's value; `OldGone` is still absent; `Present`
        // keeps the player's value.
        assert_eq!(user(&root), FILLED);
        let notice = fill::take_notice(Some(&game_dir(&root))).unwrap();
        assert_eq!(notice.added, ["NewKey"]);
        assert_eq!(notice.not_added, None);
        assert!(!owed(&state_file));
        // No backup was needed for it.
        assert!(!ncp_host::ut99::backup::backups_dir(&root).exists());
    }

    #[test]
    fn a_fill_stopped_after_the_switch_is_owed_and_the_next_keep_pass_adds_it_once() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        // The game starts right after the switch: the fill can't run then.
        let started = Cell::new(false);
        update(
            &root,
            &state_file,
            || started.get(),
            |done| started.set(done == 1),
        )
        .unwrap();
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc8");
        assert_eq!(user(&root), PLAYER);
        assert!(owed(&state_file));
        // The next pass with the game closed adds it, once.
        fill::settle_held(&state_file, holds_b, |_| false);
        assert_eq!(user(&root), FILLED);
        assert!(!owed(&state_file));
        assert!(fill::take_notice(Some(&game_dir(&root))).is_some());
        fill::settle_held(&state_file, holds_b, |_| false);
        assert_eq!(user(&root), FILLED);
        assert_eq!(fill::take_notice(Some(&game_dir(&root))), None);
    }

    #[test]
    fn a_switch_that_did_not_happen_leaves_the_install_on_a_and_owes_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        // The game starts once the fill is noted: the switch is refused.
        let err = update(&root, &state_file, || owed(&state_file), |_| {}).unwrap_err();
        assert_eq!(err, STARTED_DURING_INSTALL);
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc7");
        // The next pass drops what was noted.
        fill::settle_held(&state_file, holds_b, |_| false);
        assert!(!owed(&state_file));
        assert_eq!(user(&root), PLAYER);
        assert_eq!(fill::take_notice(Some(&game_dir(&root))), None);
    }

    const EARLIER: &str = "20261219-100000";

    fn step_now(state_file: &Path, root: &Path) -> Option<String> {
        state::read(state_file)
            .unwrap()
            .settings_step(root)
            .map(str::to_string)
    }

    /// A clean reinstall to B over an install whose latest step is
    /// [`EARLIER`], as the Reinstall command does: `backup` the one it took
    /// (`None`: none), `running` asked for the game, `build` the build.
    fn reinstall_b(
        backup: Option<&str>,
        running: impl Fn(&Path) -> bool,
        build: impl FnOnce(&Path) -> Result<BuildRecord, String>,
    ) -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        Result<BuildRecord, Ut99InstallError>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        state::update(&state_file, |s| {
            s.set_settings_step(&root, Some(EARLIER.into()));
        })
        .unwrap();
        let carry = Carry {
            state_file: &state_file,
            fresh: true,
            to: to_b(),
            list_for: &holds_b,
            settings_step: Some(backup.map(str::to_string)),
        };
        let done = switch_and_settle(
            &carry,
            &root,
            true,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || running(&state_file),
            build,
            |_| {},
        );
        (dir, root, state_file, done)
    }

    /// A clean reinstall that switched is the latest step: with its backup
    /// Undo offers it; without one nothing is offered, never the step
    /// before it.
    #[test]
    fn a_clean_reinstall_that_switched_is_the_latest_step_with_or_without_a_backup() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_dir, root, state_file, done) =
            reinstall_b(Some("20261220-120000"), |_| false, build_b);
        done.unwrap();
        assert_eq!(
            step_now(&state_file, &root).as_deref(),
            Some("20261220-120000")
        );
        let (_dir, root, state_file, done) = reinstall_b(None, |_| false, build_b);
        done.unwrap();
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc8");
        assert_eq!(step_now(&state_file, &root), None);
        assert!(state::read(&state_file).unwrap().pending_step.is_none());
    }

    /// A clean reinstall that never switched (the build failed, it was
    /// cancelled, or the game started once its step was recorded) leaves
    /// the earlier step as it was; so does an update, which carries the
    /// settings over.
    #[test]
    fn a_clean_reinstall_that_did_not_switch_and_an_update_keep_the_earlier_step() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for backup in [Some("20261220-120000"), None] {
            let (_dir, root, state_file, done) =
                reinstall_b(backup, |_| false, |_| Err("the download failed".into()));
            assert_eq!(done.unwrap_err(), "the download failed");
            assert_eq!(step_now(&state_file, &root).as_deref(), Some(EARLIER));

            let (_dir, root, state_file, done) = reinstall_b(
                backup,
                |_| false,
                |staging| {
                    let built = build_b(staging);
                    CANCEL.store(true, Ordering::Relaxed);
                    built
                },
            );
            CANCEL.store(false, Ordering::Relaxed);
            assert_eq!(done.unwrap_err(), "cancelled");
            assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc7");
            assert_eq!(step_now(&state_file, &root).as_deref(), Some(EARLIER));

            // The game starts once the step is recorded: nothing switches.
            let started =
                |state_file: &Path| state::read(state_file).unwrap().pending_step.is_some();
            let (_dir, root, state_file, done) = reinstall_b(backup, started, build_b);
            assert_eq!(done.unwrap_err(), STARTED_DURING_INSTALL);
            assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc7");
            assert_eq!(step_now(&state_file, &root).as_deref(), Some(EARLIER));
            assert!(state::read(&state_file).unwrap().pending_step.is_none());
        }
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        state::update(&state_file, |s| {
            s.set_settings_step(&root, Some(EARLIER.into()));
        })
        .unwrap();
        update(&root, &state_file, || false, |_| {}).unwrap();
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc8");
        assert_eq!(step_now(&state_file, &root).as_deref(), Some(EARLIER));
    }

    /// A clean reinstall whose step can't be recorded switches nothing.
    #[test]
    fn a_clean_reinstall_whose_step_cant_be_recorded_switches_nothing() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        state::refuse_writes(
            &state_file,
            Some(|before, after| before.pending_step.is_none() && after.pending_step.is_some()),
        );
        let carry = Carry {
            state_file: &state_file,
            fresh: true,
            to: to_b(),
            list_for: &holds_b,
            settings_step: Some(None),
        };
        let done = switch_and_settle(
            &carry,
            &root,
            true,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            build_b,
            |_| {},
        );
        state::refuse_writes(&state_file, None);
        let err = done.unwrap_err();
        assert!(err.message().ends_with("so nothing was changed."), "{err}");
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc7");
    }

    /// The switch is made, then the launcher can't record the build: the
    /// stop says the game was switched, also once the runtime installer ran
    /// first (no journal is left, as after any switch made).
    #[test]
    fn a_state_write_that_fails_after_the_switch_says_the_game_changed() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        state::refuse_writes(
            &state_file,
            Some(|before, after| before.installed_build != after.installed_build),
        );
        let carry = Carry {
            state_file: &state_file,
            fresh: false,
            to: to_b(),
            list_for: &holds_b,
            settings_step: None,
        };
        let done = switch_and_settle(
            &carry,
            &root,
            false,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || false,
            build_b,
            |_| {},
        );
        state::refuse_writes(&state_file, None);
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc8");
        assert!(!journal_path(&root).exists());
        let err = done.unwrap_err();
        let Ut99InstallError::Told(told) = &err else {
            panic!("not told as switched: {err:?}");
        };
        assert!(
            told.switched && !told.cancelled && told.notes.is_empty(),
            "{told:?}"
        );
        let after = after_runtime_stop(err.clone(), &root);
        let Ut99InstallError::Told(after) = after else {
            panic!("not told as switched: {after:?}");
        };
        assert!(after.switched, "{after:?}");
        assert_eq!(after.message, told.message);
        assert_eq!(after.notes, [RUNTIME_INSTALLED_TOO]);
        let json = serde_json::to_value(Ut99InstallError::Told(after)).unwrap();
        assert_eq!(json["switched"], true);
        // A stop before the switch is still the plain sentence.
        assert_eq!(
            serde_json::to_value(Ut99InstallError::from("cancelled")).unwrap(),
            serde_json::json!("cancelled")
        );
    }

    /// An Update that only repairs, whose runtime part left a file or put
    /// the original somewhere else, then is cancelled while PG's files go
    /// in: the cancel still says where that runtime file is.
    #[test]
    fn a_cancelled_files_only_update_keeps_its_runtime_note() {
        let note = "vcruntime140.dll stayed in System64.".to_string();
        let err = with_runtime_note(Some(note.clone()), Err("cancelled".into())).unwrap_err();
        assert_eq!(
            err,
            Ut99InstallError::Told(InstallFailure {
                message: "cancelled".into(),
                cancelled: true,
                switched: false,
                notes: vec![note.clone()],
            })
        );
        // Nothing left by the runtime part: the bare cancel.
        assert_eq!(
            with_runtime_note(None, Err("cancelled".into())).unwrap_err(),
            "cancelled"
        );
        assert_eq!(
            with_runtime_note(Some(note.clone()), Ok(None)).unwrap(),
            (Some(note), None)
        );
    }

    /// Build A made again: a same-build reinstall, whose tag and
    /// architecture are those of the tree in use.
    fn build_a_again(staging: &Path) -> Result<BuildRecord, String> {
        let a = record_of("v469f-rc7", 1);
        tree(staging, &a);
        Ok(a)
    }

    /// A clean reinstall over A, whose own tree carries the mark the
    /// launcher gave it when it built it, with [`EARLIER`] the latest step;
    /// the launcher stops right before the step is settled (the state write
    /// that settles it fails, as a kill there would leave it). With
    /// `started`, the game starts once the step is recorded, so the switch
    /// never begins and no journal is ever written; otherwise the switch is
    /// made and its journal removed. Then the next start puts the install
    /// in order. Returns the step offered right then.
    fn reinstall_stopped_before_settling(
        backup: Option<&str>,
        build: fn(&Path) -> Result<BuildRecord, String>,
        to: Build,
        started: bool,
    ) -> (Option<String>, String) {
        let dir = tempfile::tempdir().unwrap();
        let (root, state_file) = on_a(&dir);
        fs::write(
            ncp_host::ut99::switch::sentinel(&game_dir(&root)),
            "the mark of A's own build",
        )
        .unwrap();
        state::update(&state_file, |s| {
            s.set_settings_step(&root, Some(EARLIER.into()));
        })
        .unwrap();
        state::refuse_writes(
            &state_file,
            Some(|before, after| before.pending_step.is_some() && after.pending_step.is_none()),
        );
        let carry = Carry {
            state_file: &state_file,
            fresh: true,
            to,
            list_for: &holds_b,
            settings_step: Some(backup.map(str::to_string)),
        };
        let recorded = || state::read(&state_file).unwrap().pending_step.is_some();
        let done = switch_and_settle(
            &carry,
            &root,
            true,
            MayReplace::Any,
            None,
            &crate::ut99::boundary_tests::Slot,
            || started && recorded(),
            build,
            |_| {},
        );
        state::refuse_writes(&state_file, None);
        assert_eq!(done.is_ok(), !started);
        assert!(!journal_path(&root).exists());
        assert!(recorded(), "left under way");
        installed_root(&state_file).unwrap();
        assert!(!recorded(), "settled by the next start");
        let tag = owner::installed(&root).unwrap().tag;
        (step_now(&state_file, &root), tag)
    }

    /// Stopped before the switch began: the reinstall never happened, so
    /// after the next start the earlier step is offered again, for a
    /// same-build and for another build's reinstall, with or without a
    /// backup.
    #[test]
    fn a_clean_reinstall_stopped_before_its_switch_offers_the_earlier_step_again() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let same = Build {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
        };
        for backup in [Some("20261220-120000"), None] {
            for (build, to) in [
                (build_a_again as fn(&Path) -> _, same.clone()),
                (build_b, to_b()),
            ] {
                let (step, tag) = reinstall_stopped_before_settling(backup, build, to, true);
                assert_eq!(tag, "v469f-rc7", "A is still in use");
                assert_eq!(step.as_deref(), Some(EARLIER), "{backup:?}");
            }
        }
    }

    /// Stopped after the switch was made: Undo offers the reinstall's
    /// backup (or nothing without one), never the earlier step, then and
    /// after the next start, for a same-build and another build's
    /// reinstall.
    #[test]
    fn a_clean_reinstall_stopped_after_the_switch_offers_its_own_backup() {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let same = Build {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
        };
        for backup in [Some("20261220-120000"), None] {
            for (build, to, tag) in [
                (build_a_again as fn(&Path) -> _, same.clone(), "v469f-rc7"),
                (build_b, to_b(), "v469f-rc8"),
            ] {
                let (step, now) = reinstall_stopped_before_settling(backup, build, to, false);
                assert_eq!(now, tag);
                assert_eq!(step.as_deref(), backup, "{backup:?} {tag}");
            }
        }
    }

    #[test]
    fn restore_previous_build_adds_pg_s_value_for_the_settings_only_the_build_it_goes_back_to_has()
    {
        let _serial = crate::ut99::content::tests::GLOBALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        // On B, A kept as the previous build with the player's files of then.
        let root = dir.path().join("UnrealTournament99");
        let b = record_of("v469f-rc8", 2);
        tree(&game_dir(&root), &b);
        fs::write(game_dir(&root).join("System/User.ini"), PLAYER).unwrap();
        tree(&old_dir(&root), &record_of("v469f-rc7", 1));
        fs::write(old_dir(&root).join("System/User.ini"), PLAYER).unwrap();
        let state_file = dir.path().join(ncp_host::ut99::state::STATE_FILE);
        state::update(&state_file, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(installed_from(&b));
            s.backups_kept = 0;
        })
        .unwrap();
        // B's list has no `OnlyA`; A's has it.
        state::remember_keys(&state_file, "v469f-rc8", &list(&[("Present", "9")]));
        let holds_a = |tag: &str| {
            if tag == "v469f-rc7" {
                List::Held(Arc::new(list(&[("Present", "9"), ("OnlyA", "3")])))
            } else {
                List::Unknown
            }
        };
        revert_listing(
            &state_file,
            &crate::ut99::boundary_tests::Slot,
            false,
            |_| None,
            |_| false,
            &holds_a,
            &previous_build_now,
        )
        .unwrap();
        assert_eq!(owner::installed(&root).unwrap().tag, "v469f-rc7");
        assert_eq!(user(&root), b"[Mine]\r\nPresent=1\r\nOnlyA=3\r\n");
        let notice = fill::take_notice(Some(&game_dir(&root))).unwrap();
        assert_eq!(
            notice.step,
            ncp_host::ut99::state::FillStep::RestorePrevious
        );
        assert_eq!(notice.added, ["OnlyA"]);
        assert!(!owed(&state_file));
    }
}
