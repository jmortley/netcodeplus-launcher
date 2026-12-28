// ---- UT99 tab (installs, updates and launches Unreal Tournament 1999) -------
//
// Only shown when the launcher was built with the `ut99` feature
// (`ut99_enabled`). The backend does every file operation; this file only
// renders its state. The base game image comes from OldUnreal's servers or
// archive.org, the OldUnreal patch from OldUnreal's servers or GitHub; the
// image is checked against a built-in digest, the patch against PG's signed
// UT99 manifest.

import { initUt99Log, invoke, logHtml } from "./ut99-log";
import { listen } from "@tauri-apps/api/event";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { initUt99Help } from "./ut99-help";
import { aimTrainerHtml, initUt99AimTrainer, refreshUt99AimTrainer, resetUt99AimTrainer } from "./ut99-aimtrainer";
import {
  initUt99SettingsCheck,
  refreshUt99SettingsCheckLocal,
  resetUt99SettingsCheck,
  setUt99SettingsCheckLocked,
  settingsCheckHtml,
  showUt99SettingsCheck,
  type Ut99SettingsCheck,
} from "./ut99-check";
import { escape, size } from "./ut99-format";
import { askStep } from "./ut99-ask";
import {
  backupDate,
  backupsHtml,
  initUt99Backups,
  newestUt99Backup,
  notesHtml as backupNotesHtml,
  readUt99Backups,
  resetUt99Backups,
  stepDismissHtml,
  stepMayChange,
  stepUt99Backup,
} from "./ut99-backups";
import { importHtml, initUt99Import, resetUt99Import } from "./ut99-import";
import { initUt99Mouse, mouseHtml, refreshUt99Mouse, resetUt99Mouse } from "./ut99-sens";
import { initUt99Scale } from "./ut99-scale";
import { canPlay, ut99HomeCard, type Ut99HomeCard, type Ut99HomeFacts } from "./ut99-home";
import { ut99Attention } from "./home-games";
import { initUt99Verify, resetUt99Verify, verifyHtml } from "./ut99-verify";
import { progressHtml, resetProgress, updateProgress, type Ut99Progress } from "./ut99-progress";
import {
  clearResult,
  flashResult,
  initUt99Results,
  repairRequest,
  resultHtml,
  showResult,
  startUt99Action,
  type Ut99ResultPlace,
} from "./ut99-result";
import {
  RENDERER_GUIDE,
  archLabel,
  borderlessBox,
  firstRepair,
  revertCall,
  GAME_KNOWN,
  gameHeading,
  gameLine,
  installFailure,
  installFailureLines,
  installRequest,
  installedText,
  lookFailed,
  launchWaitOver,
  noteLines,
  NO_BACKUP,
  resetSettingsCall,
  backsUpAutomatically,
  type Ut99ResetBackup,
  stepLine,
  offerOf,
  REINSTALL_OFFER_CHANGED,
  reinstallAfterQuestion,
  reinstallOffer,
  reinstallQuestion,
  reinstallBackedUpQuestion,
  setBorderlessCall,
  repairAgain,
  repairBackupOf,
  repairStoppedLines,
  NO_REPAIR_BACKUP,
  type RepairBackup,
  type GameLook,
  type RepairArgs,
  type RepairAsk,
  type Ut99Arch,
  type Ut99Offer,
  type Ut99PreviousBuild,
  type Ut99Settings,
} from "./ut99-wire";
import "./ut99.css";

// Mirrors the `ut99_status` command's Ut99Status.
interface Ut99Status {
  install_path: string | null;
  default_install_path: string;
  // weak_frame_limiter: the build is older than 469f RC8, whose own frame
  // rate limiter is not recommended (decided by the backend from the tag).
  installed: { tag: string; arch: Ut99Arch; weak_frame_limiter: boolean } | null;
  testing_channel: boolean;
  prefer_32bit: boolean;
  high_priority: boolean;
  busy: boolean;
  can_revert: boolean;
  // How many of the player's files this answer's operation moved into the
  // kept folder; 0 on every other answer.
  kept_moved: number;
  // Going back from a clean reinstall: where the player's files from it
  // went, relative to the install folder; null otherwise.
  set_aside: string | null;
  vc_runtime_missing: boolean;
  // The Visual C++ runtime files next to the game (Wine) are not all there:
  // Play refuses until Update puts them there. Read fresh.
  runtime_files_missing: boolean;
  runtime_note: string | null;
  // Set only by the Install or Update that could not bring all of PG's files.
  files_note: string | null;
  // Set only by the install or Repair that built a tree without PG's file
  // list to check it against (an operator's reference build).
  build_note: string | null;
  // Set only by the status call that finished or undid an interrupted
  // switch.
  recovered: string | null;
  settings: Ut99Settings | null;
  // The frame rate note at the top for the installed game: cap it in the
  // graphics driver, or set the game's own limit here; null for none.
  frame_cap_note: "driver" | "set_here" | null;
  display: Ut99Display | null;
  // Why the recorded install folder is not used (not made by the launcher,
  // or its game is gone); the setup view then offers another folder.
  refused: string | null;
  // The install call took over a folder an earlier install made.
  adopted: boolean;
  // Lines of the note at the top dismissed for this install.
  dismissed: string[];
  // How many settings backups are kept; 0: none without asking.
  backups_kept: number;
  // Our copy of the game runs now (from this install folder); looked for on
  // every status, no network.
  game_running: boolean;
  // Nothing was done: the Repair would replace this previous build, which
  // the player has not agreed to replace. Sent back with the next Repair.
  confirm_previous: Ut99PreviousBuild | null;
  // Nothing was done: what Install, Update or Clean reinstall would do now
  // differs from what was offered. The check's answer for now.
  offer_changed: Ut99ManifestStatus | null;
  // The Update only put files back; the build was already current.
  files_only: boolean;
  // Why `settings` is null with a build installed: UnrealTournament.ini is
  // a link, which the launcher does not read through.
  settings_note: string | null;
}

// Mirrors ncp_host::ut99::pc::Display. Rates are 0 when Windows doesn't say.
interface Ut99Display {
  width: number;
  height: number;
  current_hz: number;
  max_hz: number;
}

// Mirrors the `ut99_reset_settings` command's Ut99Reset.
interface Ut99Reset extends Ut99ResetBackup {
  status: Ut99Status;
}

// The settings files "Restore PG's settings" offers, one action each. There
// is deliberately no "all of them": Reinstall is the clean start instead.
const SETTINGS_FILES = new Map([
  ["UnrealTournament.ini", "Game, video &amp; audio"],
  ["User.ini", "Controls &amp; player settings"],
  ["InstaGibPlus.ini", "InstaGibPlus settings"],
]);

// Mirrors src-tauri ut99::Ut99ManifestStatus.
interface Ut99ManifestStatus {
  sequence: number;
  expires_at: string;
  stable_tag: string;
  testing_tag: string | null;
  selected: {
    tag: string;
    arch: Ut99Arch;
    // The patch archive's digest, sent back with Install or Update.
    sha256: string;
    size_bytes: number;
    // Older than 469f RC8 (decided by the backend from the tag).
    weak_frame_limiter: boolean;
    downloads: { base: number; preset: number; runtime: number; content: number | null };
  } | null;
  up_to_date: boolean;
  newer: boolean;
  // What Update brings of PG's files for the installed game; null with none
  // installed or when they could not be checked (files_error). `differ`:
  // files under a PG name with other bytes, left as they are, as the game
  // folder spells them (at most 20; `differ_more` counts the rest).
  files: { files: number; bytes: number; differ: string[]; differ_more: number } | null;
  files_error: string | null;
  // The settings check of the installed game, made against this same
  // manifest; null with none installed or when it failed (settings_error).
  settings_check: Ut99SettingsCheck | null;
  settings_error: string | null;
}

// OldUnreal's own installers show this notice and this link before they
// download the game (FullGameInstallers: Windows/NOTICE.txt and
// Linux/src/steps/eula.sh). We download from the same hosts, so we show the
// same notice.
const EPIC_TOS_URL = "https://legal.epicgames.com/en-US/epicgames/tos";

const ut99 = {
  status: null as Ut99Status | null,
  manifest: null as Ut99ManifestStatus | null,
  manifestError: null as string | null,
  manifestLoading: false,
  // The folder picked for a fresh install; null = the default.
  pickedPath: null as string | null,
  // An install/update started from this window is running.
  installing: false,
  // That install is a Reinstall.
  reinstalling: false,
  // That install is an Update whose build is current: it only puts back
  // what is missing (PG's files, the runtime files), with no steps to show.
  repairing: false,
  // A Repair started from this window is running.
  fixing: false,
  // A settings reset started from this window is running.
  resetting: false,
  // The Visual C++ runtime install started from this window is running.
  installingRuntime: false,
  // A renderer or 3D headphone audio change from this window is running.
  changingSetting: false,
  // The frame rate limit editor is open (null: closed) and what its box
  // holds. Until the player types in it (`fpsTyped`), the box shows the
  // ini's value as read now, and Apply sends nothing.
  fpsLimitText: null as string | null,
  fpsTyped: false,
  cancelRequested: false,
  progress: null as Ut99Progress | null,
  // The rarely needed choices (testing, 32-bit, previous build) are shown.
  advancedOpen: false,
  expanded: new Set<string>(),
  // Why the tab's status couldn't be read; null when the last read worked.
  statusError: null as string | null,
  // Play or Aim trainer was clicked and the game has not appeared yet.
  launching: false,
  // What the tab knows from its looks at the game; while it can't tell,
  // the game counts as running until a look succeeds.
  look: GAME_KNOWN as GameLook,
  // A Dismiss in the note at the top is being saved.
  dismissing: false,
  // The list of files that differ from PG's is shown.
  differOpen: false,
};

let ut99Wired = false;

interface Ut99Hooks {
  openTab: () => void;
  installedChanged: () => void;
  // The Home card was drawn again: what Home's own lists say of UT99 may have changed.
  homeChanged?: () => void;
}

let ut99Hooks: Ut99Hooks | null = null;

// What `installedChanged` was last told.
let toldInstalled = false;

// How often the tab looks whether the game runs, only while it is launching
// or running: a process lookup, no network.
const GAME_POLL_MS = 3000;

// The next look at the game, while one is due.
let gamePoll: number | null = null;

// When the launch command of the last Launching answered that the game was
// started; null while it still runs.
let launchedAt: number | null = null;

// Cancel is offered only for an install started from this window, and only
// until its point of no return.
function cancelHtml(): string {
  if (!ut99.installing || ut99.progress?.cancellable === false) return "";
  return `<button type="button" class="link-btn" data-ut99="cancel"${ut99.cancelRequested ? " disabled" : ""}>${
    ut99.cancelRequested ? "Cancelling…" : "Cancel"
  }</button>`;
}

// Reveal the nav tab when this build has UT99, and listen for install
// progress. `openTab` shows the UT99 tab; `installedChanged` is called when
// UT99 was installed or is gone. Safe to call more than once.
export async function initUt99(hooks: Ut99Hooks): Promise<void> {
  const enabled = await invoke<boolean>("ut99_enabled").catch(() => false);
  if (!enabled || ut99Wired) return;
  ut99Wired = true;
  ut99Hooks = hooks;
  initUt99Scale();
  initUt99Mouse();
  const view = document.getElementById("view-ut99");
  if (view) initUt99Results(view);
  // A refused start re-reads the local status: a game started outside the
  // launcher then shows as Playing.
  initUt99AimTrainer({
    starting: startLaunching,
    started: launchStarted,
    failed: () => {
      stopLaunching();
      void refreshAfterGame();
    },
  });
  // A step that may have moved the step backup ended: the note's Undo goes
  // before the tab is drawn again, until the list is read again.
  const readAfterStep = (): Promise<string | null | undefined> => {
    stepMayChange();
    drawUt99();
    return readUt99Backups();
  };
  initUt99SettingsCheck({ backupsKept: () => ut99.status?.backups_kept, readBackups: readAfterStep });
  // After an Import: the tab's status, then the settings check and the
  // mouse card read the files again, without the network.
  initUt99Import({
    changed: (status) => {
      stepMayChange();
      keepRecovered(status as Ut99Status);
      resetUt99SettingsCheck();
      void refreshUt99SettingsCheckLocal();
      void refreshUt99Mouse();
      drawUt99();
    },
    newestBackup: newestUt99Backup,
    backupsKept: () => ut99.status?.backups_kept,
    readBackups: readAfterStep,
  });
  // After a restore the settings files are others: read as after the game.
  initUt99Backups({
    redraw: drawUt99,
    filesChanged: () => void refreshAfterGame(),
    backupsKept: () => ut99.status?.backups_kept,
    statusChanged: (status) => keepRecovered(status as Ut99Status),
  });
  initUt99Verify({ redraw: drawUt99, repair: repairUt99 });
  initUt99Log();
  const nav = document.getElementById("nav-ut99");
  if (nav) nav.style.display = "";
  // What About says of UT99.
  for (const el of document.querySelectorAll<HTMLElement>(".ut99-only")) el.hidden = false;
  initUt99Help();
  document.getElementById("dash-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-home]");
    if (!btn || btn.disabled) return;
    if (btn.dataset.ut99Home === "play") void playUt99();
    else hooks.openTab();
  });
  void readForHome();
  // The bar and label are re-created on every render, so the listener stays
  // attached and only touches them when they exist.
  await listen<Ut99Progress>("ut99-progress", (e) => {
    ut99.progress = e.payload;
    updateProgress(e.payload);
    const cancel = document.getElementById("ut99-cancel");
    const html = cancelHtml();
    if (cancel && cancel.dataset.html !== html) {
      cancel.dataset.html = html;
      cancel.innerHTML = html;
    }
  });
  document.getElementById("view-ut99")?.addEventListener("toggle", (ev) => {
    const group = ev.target;
    if (!(group instanceof HTMLDetailsElement) || !group.dataset.option || !group.isConnected) return;
    if (group.open) ut99.expanded.add(group.dataset.option);
    else ut99.expanded.delete(group.dataset.option);
  }, true);
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-dismiss]");
    if (btn && !btn.disabled) void dismissUt99Line(btn.dataset.ut99Dismiss ?? "");
  });
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99]");
    if (!btn || btn.disabled) return;
    const action = btn.dataset.ut99;
    if (action === "install") return void installUt99(false);
    if (action === "update") return void installUt99(true);
    if (action === "check") return void refreshUt99();
    if (action === "differ") {
      ut99.differOpen = !ut99.differOpen;
      return drawUt99();
    }
    if (action === "cancel") return void cancelUt99();
    if (action === "pick") return void pickUt99Folder();
    if (action === "play") return void launchUt99();
    if (action === "folder") return void openUt99Folder();
    if (action === "revert") return void revertUt99();
    if (action === "discard") return void discardUt99Previous();
    if (action === "vcruntime") return void installUt99Runtime();
    if (action === "reset") return void resetUt99Settings(btn.dataset.file ?? "");
    if (action === "reinstall") return void reinstallUt99();
    if (action === "fps-limit") return void setUt99FrameRateLimit();
    if (action === "fps-cancel") {
      ut99.fpsLimitText = null;
      clearResult("video");
      drawUt99();
      document.querySelector<HTMLButtonElement>(".ut99-fps-open")?.focus();
      return;
    }
    if (action === "fps-focus") {
      if (ut99.fpsLimitText === null) {
        ut99.fpsLimitText = "";
        ut99.fpsTyped = false;
        clearResult("video");
        drawUt99();
      }
      const box = document.getElementById("ut99-fps-limit");
      box?.scrollIntoView({ block: "center", behavior: "smooth" });
      box?.focus({ preventScroll: true });
      return;
    }
    if (action === "advanced") {
      const body = document.getElementById("ut99-options");
      if (!body) return;
      ut99.advancedOpen = !ut99.advancedOpen;
      body.hidden = !ut99.advancedOpen;
      btn.setAttribute("aria-expanded", String(ut99.advancedOpen));
    }
  });
  document.getElementById("view-ut99")?.addEventListener("change", (ev) => {
    const t = ev.target as HTMLElement | null;
    if (t?.id === "ut99-testing" || t?.id === "ut99-32bit") void setUt99Options();
    if (t?.id === "ut99-priority") void setUt99Priority((t as HTMLInputElement).checked);
    if (t?.id === "ut99-renderer") void setUt99Renderer((t as HTMLSelectElement).value);
    if (t?.id === "ut99-hrtf") void setUt99Hrtf((t as HTMLInputElement).checked);
    if (t?.id === "ut99-borderless") void setUt99Borderless((t as HTMLInputElement).checked);
  });
  document.getElementById("view-ut99")?.addEventListener("input", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-fps-limit") {
      ut99.fpsLimitText = t.value;
      ut99.fpsTyped = true;
      const apply = document.querySelector<HTMLButtonElement>('[data-ut99="fps-limit"]');
      if (apply) apply.textContent = fpsAction(apply.dataset.weak === "true", t.value);
      clearResult("video");
    }
  });
  document.getElementById("view-ut99")?.addEventListener("keydown", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (ev.key === "Escape" && ut99.advancedOpen && t?.closest(".ut99-advanced")) {
      const group = t.closest("details");
      if (group?.open) {
        group.open = false;
        group.querySelector("summary")?.focus();
      } else {
        const toggle = document.querySelector<HTMLButtonElement>('[data-ut99="advanced"]');
        toggle?.click();
        toggle?.focus();
      }
      return;
    }
    if (ev.key === "Escape" && t?.closest(".ut99-fps-edit")) {
      document.querySelector<HTMLButtonElement>('[data-ut99="fps-cancel"]')?.click();
    }
    if (t?.id === "ut99-fps-limit" && ev.key === "Enter" && !t.disabled) {
      ev.preventDefault();
      void setUt99FrameRateLimit();
    }
  });
}

// The install status for the Home card, once at the start. Local only: PG is
// not contacted until the tab is opened. An answer the tab got first stays.
async function readForHome(): Promise<void> {
  try {
    const reading = readStatus();
    statusRead = reading;
    const s = await reading;
    if (!s) return;
    keepRecovered(s);
    if (s.game_running) followGame();
  } catch (err) {
    ut99.statusError = String(err);
  }
  drawUt99();
}

// Whether the launcher has UT99 installed, as far as it knows now.
export function ut99Installed(): boolean {
  return !!ut99.status?.installed;
}

// Play from outside the tab: shows the tab, where a failed start is
// explained, and starts the game if it can start now.
export async function playUt99(): Promise<void> {
  const play = canPlay(homeCard());
  // Opening the tab reads PG's manifest: not again when it is already open.
  if (!document.getElementById("view-ut99")?.classList.contains("active")) ut99Hooks?.openTab();
  if (!play) return;
  // The backend does one thing at a time: a start during the status read
  // that opening the tab began would be refused as busy. What that read
  // found decides; a failed one is told in the tab.
  await statusRead.catch(() => {});
  if (canPlay(homeCard())) void launchUt99();
}

function homeFacts(): Ut99HomeFacts {
  const s = ut99.status;
  return {
    known: !!s,
    failed: ut99.statusError !== null,
    refused: !!s?.refused,
    tag: s?.installed?.tag ?? null,
    working: ut99.installing || ut99.installingRuntime || !!s?.busy,
    launching: ut99.launching,
    running: !!s?.game_running && !ut99.look.unknown,
    unsure: ut99.look.unknown,
    blocked: !!s && (s.vc_runtime_missing || s.runtime_files_missing),
    update: !!s?.installed && updateHtml(s).available,
  };
}

function homeCard(): Ut99HomeCard | null {
  return ut99HomeCard(homeFacts());
}

// What UT99 needs from the player, for Home's "Needs attention"; null for nothing.
export function ut99NeedsNow(): string | null {
  return ut99Attention(homeFacts());
}

// The Home card, drawn with the tab from the same state.
function drawUt99Home(): void {
  if (ut99Installed() !== toldInstalled) {
    toldInstalled = ut99Installed();
    ut99Hooks?.installedChanged();
  }
  const el = document.getElementById("dash-ut99");
  if (!el) return;
  const card = homeCard();
  el.hidden = card === null;
  ut99Hooks?.homeChanged?.();
  if (!card) return;
  const buttons = card.buttons.map((b) =>
    `<button type="button" class="btn${b.primary ? "" : " ut99-secondary"}" data-ut99-home="${b.action}"${
      b.disabled ? " disabled" : ""}>${escape(b.label)}</button>`).join("");
  el.innerHTML = `
    <h3><span class="grow">Unreal Tournament <span>1999</span></span><button class="card-link" data-nav-to="ut99" type="button">Open →</button></h3>
    <div class="dash-ut99-row">
      <div class="dash-ut99-text"><strong>${escape(card.title)}</strong><span>${escape(card.line)}</span></div>
      ${buttons}
    </div>`;
}

// Called whenever the UT99 tab is opened: re-read the install state (no
// network), then the manifest. Results stay until the next action.
export async function renderUt99(): Promise<void> {
  await refreshUt99();
}

// Counts the statuses kept and the status reads asked for. A read runs on a
// thread of its own, so reads asked one after another can answer in another
// order: an answer older than the newest read or the status kept since is
// dropped (readStatus).
let statusSeq = 0;

// The tab's or Home's last status read, answered or not (playUt99).
let statusRead: Promise<unknown> = Promise.resolve();

// Keep a status; a recovery it reports is a result of its own.
function keepRecovered(s: Ut99Status): void {
  statusSeq++;
  ut99.status = s;
  // A status that was read says whether the game runs.
  ut99.look = GAME_KNOWN;
  sayRecovered(s);
}

function sayRecovered(s: Ut99Status): void {
  if (s.recovered) {
    showResult("recovered", escape(s.recovered));
    treeChanged();
  }
}

// Reads the install status; null when a newer read was asked or a newer
// status kept meanwhile. A recovery the dropped answer reports is still
// said: only that read did it.
async function readStatus(): Promise<Ut99Status | null> {
  const mine = ++statusSeq;
  try {
    const s = await invoke<Ut99Status>("ut99_status");
    if (mine === statusSeq) return s;
    sayRecovered(s);
    return null;
  } catch (err) {
    if (mine === statusSeq) throw err;
    return null;
  }
}

// The installed tree is another one now: what the aim trainer, the settings
// check and the mouse row said was about the old one.
function treeChanged(): void {
  resetUt99AimTrainer();
  resetUt99SettingsCheck();
  resetUt99Import();
  resetUt99Backups();
  resetUt99Mouse();
  ut99.fpsLimitText = null;
  resetUt99Verify();
}

function noticesHtml(s: Ut99Status, locked: boolean): string {
  const cap = s.installed ? s.frame_cap_note : ut99.manifest?.selected?.weak_frame_limiter ? "driver" : null;
  const step = s.installed ? stepUt99Backup() : null;
  const lines = noteLines({
    launcherLimit: cap === "driver" ? false : cap === "set_here" ? true : null,
    limitSet: s.settings?.frame_rate_limit != null,
    step: step?.id ?? null,
    dismissed: s.dismissed,
  });
  if (lines.length === 0) return "";
  const off = locked ? " disabled" : "";
  const row = (text: string, buttons: string, dismiss: string | null, tone = "attention") =>
    `<div class="ut99-note-${tone}"><span>${text}</span><span class="ut99-note-btns">${buttons}${
      dismiss
        ? `<button type="button" class="link-btn" data-ut99-dismiss="${escape(dismiss)}"${ut99.dismissing ? " disabled" : ""}>Dismiss</button>`
        : ""
    }</span></div>`;
  const html = lines.map((l) => {
    switch (l.kind) {
      case "frame-here":
        return row("Turn off your graphics driver's cap and set a frame rate limit here.",
          `<button type="button" class="link-btn" data-ut99="fps-focus"${off}>Set the limit</button>`, l.dismiss);
      case "frame-driver":
        return row("Cap your frame rate in your graphics driver on this build.",
          `<button type="button" class="link-btn" data-ut99-open-help="cap-your-frame-rate">How to set it</button>`, l.dismiss);
      case "old-ini":
        return row(`Don't copy old INI files. <button type="button" class="link-btn" data-ut99-open-help>Read why</button>`,
          s.installed
            ? `<button type="button" class="link-btn" data-ut99-import="pick"${off}>Import settings</button>`
            : "You can import your settings after installation.",
          l.dismiss, "info");
      case "step": {
        // The backend's step goes away through its own dismiss.
        const said = step ? stepLine(step, backupDate()) : null;
        return step && said
          ? row(escape(said.text),
              `<button type="button" class="link-btn" data-ut99-backup="restore" data-id="${escape(step.id)}"${off}>${said.button}</button>${stepDismissHtml(step.id)}`,
              null, "history")
          : "";
      }
    }
  });
  return `<aside class="ut99-notes" role="note">
    ${s.installed ? "" : "<strong>Before you play</strong>"}
    ${html.join("")}
  </aside>`;
}

// Hides a line of the note for this install. Writes only the launcher's
// state, so it is taken while the game runs.
async function dismissUt99Line(line: string): Promise<void> {
  ut99.dismissing = true;
  startUt99Action();
  drawUt99();
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_dismiss", { line }));
  } catch (err) {
    showResult("tab", `<span class="warn">${escape(String(err))}</span>`);
  }
  ut99.dismissing = false;
  drawUt99();
}

// Counts refreshes, so one that was overtaken by a newer one drops its
// answers instead of drawing them over the newer ones.
let ut99Refresh = 0;

async function refreshUt99(): Promise<void> {
  const mine = ++ut99Refresh;
  // The last manifest answer was worked out against the install as it was
  // then. After an install, a go-back or an option change it is wrong
  // ("Update available" for the build just installed), so it is never shown
  // while a new one loads.
  ut99.manifest = null;
  ut99.manifestError = null;
  ut99.manifestLoading = true;
  // Drawn before the first wait: reading the install state can itself take a
  // while (it finishes an interrupted switch).
  drawUt99();
  try {
    const reading = readStatus();
    statusRead = reading;
    const s = await reading;
    if (mine !== ut99Refresh) return;
    if (s) {
      keepRecovered(s);
      if (s.game_running) followGame();
    }
    void refreshUt99Mouse();
    void readUt99Backups();
    void refreshUt99AimTrainer();
    ut99.statusError = null;
  } catch (err) {
    if (mine !== ut99Refresh) return;
    ut99.statusError = String(err);
  }
  drawUt99();
  let manifest: Ut99ManifestStatus | null = null;
  let error: string | null = null;
  try {
    manifest = await invoke<Ut99ManifestStatus>("ut99_manifest_status");
  } catch (err) {
    error = String(err);
  }
  if (mine !== ut99Refresh) return;
  ut99.manifest = manifest;
  ut99.manifestError = error;
  ut99.manifestLoading = false;
  // The trainer's files are named by PG's index, and what a restore of a
  // backup of another build does depends on PG's settings list: this request
  // may have just loaded either, and the answers asked above may predate it.
  // Both are asked again from disk, after a failed request too.
  void refreshUt99AimTrainer();
  void readUt99Backups();
  // The settings were checked against this same manifest; when that could
  // not be done, from the list this session holds.
  if (ut99.status?.installed)
    void showUt99SettingsCheck(manifest?.settings_check ?? null, manifest?.settings_error ?? error);
  drawUt99();
}

// Build and architecture are separate from the download estimate.
function selectedLine(): string {
  if (ut99.manifestLoading && !ut99.manifest) return `<span class="ut99-checking">Checking for the latest build…</span>`;
  if (ut99.manifestError !== null)
    return `<span class="warn">Couldn't check for builds: ${escape(ut99.manifestError)}</span>`;
  const sel = ut99.manifest?.selected;
  if (!sel)
    return `<span class="warn">No build fits this computer right now. Try the other options below.</span>`;
  return `${escape(sel.tag)} · ${archLabel(sel.arch)}`;
}

function downloadHtml(): string {
  const sel = ut99.manifest?.selected;
  if (!sel) return "";
  const { base, preset, runtime, content } = sel.downloads;
  const row = (label: string, bytes: number | null) => bytes === 0 ? "" :
    `<div><dt>${label}</dt><dd>${bytes === null ? "Size unavailable" : size(bytes)}</dd></div>`;
  const total = base + sel.size_bytes + preset + runtime + (content ?? 0);
  return `<section class="ut99-sizes">
    <h3>Estimated download</h3>
    <dl>
      ${row("Base game", base)}
      ${row("OldUnreal patch", sel.size_bytes)}
      ${row("PG settings", preset)}
      ${row("Visual C++ files", runtime)}
      ${row("Community content", content)}
      ${row(content === null ? "Before community content" : "Total", total)}
    </dl>
    <div class="src">Cached files reduce the download. PG maps and add-ons install last.</div>
  </section>`;
}

// Whether moving to the selected build is said as a switch and not as an
// update. Only a later OldUnreal release is an update; an older release, the
// other architecture or a re-issued file is a switch. The tab does not guess
// whether the player's boxes or a change on our side caused it.
function isSwitch(): boolean {
  return !ut99.manifest?.newer;
}

// Update moves the installed game to the 32-bit build, which needs no
// Visual C++ runtime: neither the system's nor files next to the game.
function to32bit(): boolean {
  const m = ut99.manifest;
  return !!m?.selected && !m.up_to_date && m.selected.arch === "windows-x86";
}

// The one answer of the check: the game build, PG's files and the runtime
// files. "Up to date" only when all three are; otherwise what Update brings,
// in plain words, with the Update button. Files that differ from PG's are
// never hidden behind a plain "Up to date". Check for updates asks again.
function updateHtml(s: Ut99Status): { available: boolean; html: string } {
  const m = ut99.manifest;
  const check = `<button type="button" class="link-btn" data-ut99="check">Check for updates</button>`;
  if (ut99.manifestLoading && !m)
    return { available: false, html: `<div class="ut99-checking">Checking for updates…</div>` };
  const parts: string[] = [];
  const problems: string[] = [];
  if (ut99.manifestError !== null) {
    problems.push(`Couldn't check for updates: ${ut99.manifestError}`);
  } else if (m && !m.selected) {
    problems.push("No build fits this computer right now. Try the other options below.");
  } else if (m?.selected && !m.up_to_date) {
    const build = `OldUnreal ${m.selected.tag} (${size(m.selected.size_bytes)})`;
    parts.push(isSwitch() ? `a switch to ${build}, ${archLabel(m.selected.arch)}` : build);
  }
  if (m?.files && m.files.files > 0) {
    const files = `${m.files.files} PG file${m.files.files === 1 ? "" : "s"}`;
    parts.push(m.files.bytes > 0 ? `${files}, ${size(m.files.bytes)}` : files);
  }
  if (m?.files_error) problems.push(m.files_error);
  // A switch to the 32-bit build needs no Visual C++ files: Update doesn't
  // bring them then.
  if (s.runtime_files_missing && !to32bit()) parts.push("the Visual C++ runtime files");
  const differ = m?.files?.differ ?? [];
  const more = m?.files?.differ_more ?? 0;
  const n = differ.length + more;
  const one = n === 1;
  const files = `${n} file${one ? "" : "s"}`;
  const leaves = `The launcher leaves ${one ? "it as it is" : "them as they are"}.`;
  const toggle = `<button type="button" class="link-btn" data-ut99="differ" aria-expanded="${ut99.differOpen}">${
    ut99.differOpen ? "Hide" : "Show"
  }</button>`;
  const clean = parts.length === 0 && problems.length === 0 && !!m?.up_to_date;
  // Update is offered only when the click can say what it does.
  const offer = offerOf(m, ut99.manifestError, !!m?.up_to_date);
  const answer =
    parts.length > 0 && offer
      ? `<div class="warn">Update available: ${escape(parts.join("; "))}.</div>`
      : parts.length > 0
      ? `<div class="warn">The launcher can't tell what Update would install right now. Click Check for updates.</div>`
      : !clean
      ? ""
      : n > 0
      ? `<div class="warn">${files} in your game folder ${one ? "differs" : "differ"} from PG's. ${leaves} ${toggle}</div>`
      : `<div class="ok">✓ Up to date</div>`;
  const lines = problems.map((p) => `<div class="warn">${escape(p)}</div>`).join("");
  // After an update line or a problem, the files that differ follow as a
  // sentence of their own.
  const differLine =
    n > 0 && !clean
      ? `<div class="src">${files} in your game folder ${one ? "differs" : "differ"} from PG's. ${leaves} ${toggle}</div>`
      : "";
  const list =
    n > 0 && ut99.differOpen
      ? `<ul class="ut99-differ">${differ.map((p) => `<li><code>${escape(p)}</code></li>`).join("")}${
          more > 0 ? `<li>and ${more} more</li>` : ""
        }</ul>
      <div class="src">To get PG's copy of one, move or delete that file while the game is closed, then click Check for updates.</div>`
      : "";
  return {
    available: parts.length > 0 && !!offer,
    html: `<div class="ut99-update">${answer}${lines}${differLine}${list}</div>${check}`,
  };
}

function optionsHtml(s: Ut99Status, busy: boolean): string {
  const locked = busy || gameOpen();
  const off = locked ? " disabled" : "";
  const group = (key: string, title: string, summary: string, body: string, result?: Ut99ResultPlace) =>
    `<details data-option="${key}"${ut99.expanded.has(key) ? " open" : ""}>
      <summary>${title}<span class="src">${summary}</span></summary>${body}
      ${result ? resultHtml(result) : ""}</details>`;
  const build = ut99.manifest?.selected ?? s.installed;
  const choices = `<label class="ut99-advanced-row"><input id="ut99-testing" type="checkbox"${s.testing_channel ? " checked" : ""}${off} />
      Try testing builds${ut99.manifest && !ut99.manifest.testing_tag ? " (none available)" : ""}</label>
    <label class="ut99-advanced-row"><input id="ut99-32bit" type="checkbox"${s.prefer_32bit ? " checked" : ""}${off} /> Use the 32-bit build</label>
    ${s.can_revert ? `<div class="ut99-advanced-row">
      <button type="button" class="link-btn" data-ut99="revert"${off}>Restore previous build</button>
      <button type="button" class="link-btn ut99-danger" data-ut99="discard"${off}>Delete previous build</button></div>` : ""}`;
  const restore = s.installed ? `<div class="ut99-advanced-row">${Array.from(SETTINGS_FILES, ([file, name]) =>
    `<button type="button" class="ut99-secondary" data-ut99="reset" data-file="${file}"${off}>
       ${name}<span class="src">${file}</span></button>`).join("")}</div>` : "";
  const path = escape(s.install_path ?? s.default_install_path);
  const installation = s.installed ? `<div class="ut99-advanced-row"><code title="${path}">${path}</code>
    <button type="button" class="ut99-secondary ut99-danger" data-ut99="reinstall"${
      locked || !reinstallOffer(ut99.manifest, ut99.manifestError) ? " disabled" : ""
    }>Clean reinstall</button></div>` : "";
  return `<div class="ut99-advanced">
    <button type="button" data-ut99="advanced" aria-controls="ut99-options" aria-expanded="${ut99.advancedOpen}">Advanced options</button>
    <div id="ut99-options"${ut99.advancedOpen ? "" : " hidden"}>
      ${s.installed ? group("performance", "Performance", s.high_priority ? "High priority" : "Normal priority", priorityHtml(s, locked), "performance") : ""}
      ${group("build", "Game build", build ? `Selected: ${escape(build.tag)} · ${archLabel(build.arch)}` : "Testing and compatibility", choices, "build")}
      ${s.installed ? group("verify", "Verify &amp; Repair", "Check for missing or damaged files", verifyHtml(!locked)) : ""}
      ${s.installed ? group("restore", "Restore PG settings", "Reset a file to PG's defaults", restore, "restore") : ""}
      ${group("support", "Troubleshooting", s.installed ? "Folder, log and clean reinstall" : "Launcher log", installation + logHtml())}
    </div></div>`;
}

async function discardUt99Previous(): Promise<void> {
  const ok = await confirm("Delete the build you had before the last change? You can't go back to it afterwards.", {
    title: "Delete the previous build",
    kind: "warning",
    okLabel: "Delete",
    cancelLabel: "Cancel",
  });
  if (!ok) return;
  startUt99Action();
  try {
    const s = await invoke<Ut99Status>("ut99_discard_previous");
    keepRecovered(s);
    showResult("build", `<span class="ok">✓ Previous build deleted.</span>${keptHtml(s.kept_moved, "Deleting the previous build")}`);
  } catch (err) {
    showResult("build", `<span class="warn">${escape(String(err))}</span>`);
  }
  drawUt99();
}

function drawUt99(): void {
  drawUt99Home();
  const panel = document.getElementById("ut99-panel");
  if (!panel) return;
  const s = ut99.status;
  if (!s) {
    panel.innerHTML = ut99.statusError
      ? `<span class="warn">${escape(ut99.statusError)}</span>`
      : `<span class="ut99-checking">Loading…</span>`;
    return;
  }
  const statusError = ut99.statusError ? `<div class="warn">${escape(ut99.statusError)}</div>` : "";
  const msg = `${statusError}${resultHtml("tab")}`;
  const recovered = resultHtml("recovered", "src");

  if (ut99.installing || s.busy) {
    panel.innerHTML = `
      <div class="ut99-card">
        <h3>${ut99.fixing ? "Repairing UT99" : ut99.reinstalling ? "Reinstalling UT99" : s.installed ? "Updating UT99" : "Installing UT99"}</h3>
        ${progressHtml(ut99.progress, ut99.repairing || ut99.fixing)}
        <div id="ut99-cancel">${cancelHtml()}</div>
      </div>
      ${msg}`;
    return;
  }

  if (!s.installed) {
    // Until a build is installed, the folder can still be changed: a picked
    // folder replaces one recorded by an install that never finished.
    const folder = ut99.pickedPath ?? s.install_path ?? s.default_install_path;
    const change = ` <button type="button" class="link-btn" data-ut99="pick">Change</button>`;
    const canInstall = !!ut99.manifest?.selected && ut99.manifestError === null;
    const refused = s.refused ? `<div class="warn">${escape(s.refused)}</div>` : "";
    panel.innerHTML = `
      ${noticesHtml(s, false)}
      <div class="ut99-card ut99-setup">
        ${refused}
        <div class="ut99-setup-grid">
          <div>
            <h3>Get ready to play</h3>
            <p>Install a fresh copy of UT99 with OldUnreal's patch and PG's competitive settings. Your existing game stays untouched.</p>
            <div class="ut99-row"><span class="src">Game version</span> ${selectedLine()}</div>
            <div class="ut99-row"><span class="src">Install folder</span> <code title="${escape(folder)}">${escape(folder)}</code>${change}</div>
          </div>
          ${downloadHtml()}
        </div>
        <section class="ut99-community">
          <h3>Made by our community</h3>
          <dl>
            <div><dt>Berserker</dt><dd>10 CrossDot crosshairs</dd></div>
            <div><dt>finalz</dt><dd>finalzje hit sounds</dd></div>
            <div><dt>xtreme</dt><dd>Hit sound pack</dd></div>
            <div><dt>RT</dt><dd>Offline aim trainer</dd></div>
          </dl>
        </section>
        <div class="ut99-row ut99-install">
          <div class="src">Epic Games <button type="button" class="link-btn" data-extlink="${EPIC_TOS_URL}">Terms of Service</button> apply to the use and distribution of the game.</div>
          <button type="button" class="ut99-primary" data-ut99="install"${canInstall ? "" : " disabled"}>Install</button>
        </div>
      </div>
      ${msg}
      ${recovered}
      ${optionsHtml(s, false)}`;
    return;
  }

  const update = updateHtml(s);
  // The 64-bit build needs Visual C++; the 32-bit one does not. When Update
  // switches to 32-bit, it is the main action and installing the runtime is
  // offered beside the requirement instead.
  const switch32 = to32bit();
  // Everything that only works with the game closed is shown off meanwhile.
  const busy = s.busy || ut99.installing || ut99.resetting || ut99.installingRuntime || ut99.changingSetting;
  const off = busy || gameOpen() ? " disabled" : "";
  const runtime = s.vc_runtime_missing && switch32
    ? `<div class="ut99-blocker">The 64-bit build needs Microsoft Visual C++ 14.44 or newer. The 32-bit build doesn't: click Update to switch to it.
        <button type="button" class="link-btn" data-ut99="vcruntime"${off}>Install runtime</button></div>`
    : s.vc_runtime_missing
    ? `<div class="ut99-blocker">UT99 needs Microsoft Visual C++ 14.44 or newer.</div>`
    : s.runtime_files_missing && switch32
    ? `<div class="ut99-blocker">The 64-bit build is missing its Visual C++ files. The 32-bit build doesn't need them: click Update to switch to it.</div>`
    : s.runtime_files_missing
    ? `<div class="ut99-blocker">${
        update.available ? "Update to restore the missing Visual C++ files." : "Click Check for updates, then Update to restore the missing Visual C++ files."
      }</div>`
    : "";
  const blocked = s.vc_runtime_missing || s.runtime_files_missing;
  const open = gameOpen();
  const play = ut99.launching ? "Launching…" : s.game_running && !ut99.look.unknown ? "Playing" : "Play";
  setUt99SettingsCheckLocked(open);
  const title = gameHeading(ut99.look, ut99.launching, !!s.game_running)
    ?? (blocked && !switch32 ? "Setup required" : update.available ? "Update available" : "Ready to play");
  const line = gameLine(ut99.look, ut99.launching, !!s.game_running);
  const action = s.vc_runtime_missing && !switch32
    ? `<button type="button" class="ut99-primary" data-ut99="vcruntime"${off}>Install runtime</button>`
    : update.available
    ? `<button type="button" class="ut99-primary" data-ut99="update"${off}>Update</button>` : "";
  panel.innerHTML = `
    ${noticesHtml(s, busy || open)}
    <div class="ut99-card ut99-overview">
      <div class="ut99-row ut99-launch">
        <div>
          <h3>${title}</h3>
          <div class="src">OldUnreal ${escape(s.installed.tag)} · ${archLabel(s.installed.arch)}</div>
        </div>
        ${aimTrainerHtml(blocked || open)}
        <button type="button" class="${action ? "ut99-secondary" : "ut99-primary"}" data-ut99="play"${blocked || open ? " disabled" : ""}>${play}</button>
        ${action}
      </div>
      ${line ? `<div class="${ut99.look.unknown ? "warn" : "src"}">${escape(line)}</div>` : ""}
      ${runtime}
      ${msg}
      <div class="ut99-row ut99-health">
        ${update.html}
        <button type="button" class="link-btn" data-ut99="folder">Open folder</button>
        ${settingsCheckHtml()}
      </div>
      ${recovered}
    </div>
    <h3 class="ut99-section">Game settings</h3>
    <div class="ut99-grid">
      ${settingsHtml(s)}
      ${mouseHtml(busy || open)}
      ${importHtml(busy || open, s.settings?.renderers ?? [])}
      ${backupsHtml(busy || open)}
    </div>
    ${optionsHtml(s, busy)}`;
}

function priorityHtml(s: Ut99Status, locked: boolean): string {
  return `<label class="discord-rpc-toggle ut99-advanced-row"><input id="ut99-priority" type="checkbox"${
    s.high_priority ? " checked" : ""
  }${locked ? " disabled" : ""} /> Run the game at high priority</label>
    <div class="src">Windows gives the game more processor time than other programs. Turn it off if other programs stutter while you play.</div>`;
}

// The renderer, Borderless fullscreen, 3D headphone audio and frame rate
// limit, shown with the installed game, plus a notice when the desktop runs
// below what the monitor can do. The controls show what the game's ini
// holds; a renderer of the player's own is shown as "Custom" and left until
// they pick an entry.
function settingsHtml(s: Ut99Status): string {
  const d = s.display;
  const notice =
    d && d.current_hz > 0 && d.current_hz < d.max_hz
      ? `<div class="warn">Your desktop runs at ${d.current_hz} Hz, but your monitor can do ${d.max_hz} Hz at this resolution. Change it in Windows display settings.</div>`
      : "";
  const set = s.settings;
  if (!set) return notice + (s.settings_note ? `<div class="warn">${escape(s.settings_note)}</div>` : "");
  const dis =
    s.busy || ut99.installing || ut99.resetting || ut99.installingRuntime || ut99.changingSetting || gameOpen()
      ? " disabled"
      : "";
  const custom = set.renderer_offered
    ? ""
    : `<option value="" selected disabled>${set.renderer ? `Custom (${escape(set.renderer)})` : "Custom"}</option>`;
  const options = set.renderers
    .map(
      (r) =>
        `<option value="${escape(r.id)}"${set.renderer_offered && r.id === set.renderer ? " selected" : ""}>${escape(
          r.label,
        )}</option>`,
    )
    .join("");
  const weak = s.installed?.weak_frame_limiter ?? true;
  const current = set.frame_rate_limit;
  // An open editor the player has not typed in shows the ini's value now.
  const limit = ut99.fpsLimitText === null ? null : ut99.fpsTyped ? ut99.fpsLimitText : String(current ?? "");
  const advice = weak
    ? "Not recommended on this build. Use your graphics driver instead."
    : "Use the in-game limiter instead of a graphics driver cap.";
  const box = borderlessBox(set.screen_mode);
  const borderless = box
    ? `<label class="ut99-audio">Borderless fullscreen<input id="ut99-borderless" type="checkbox"${box.checked ? " checked" : ""}${
        box.note ? ` aria-describedby="ut99-borderless-note"` : ""
      }${dis} /></label>${box.note ? `<div id="ut99-borderless-note" class="src">${box.note}</div>` : ""}`
    : "";
  return `
    <div class="ut99-card ut99-settings">
      <h3>Video &amp; audio</h3>
      <div class="controls"><label>Renderer<select id="ut99-renderer"${dis}>${custom}${options}</select></label></div>
      <details class="ut99-renderer-guide">
        <summary>Which renderer should I use?</summary>
        ${RENDERER_GUIDE.map((g) => `<div><strong>${g.pc}</strong>${g.order}</div>`).join("")}
      </details>
      ${notice}
      ${borderless}
      <label class="ut99-audio">3D headphone audio<input id="ut99-hrtf" type="checkbox"${set.headphone_audio ? " checked" : ""}${dis} /></label>
      <div class="src">Turn off Windows Sonic and other surround effects.</div>
      <div class="ut99-fps-limit">
        <span>Frame rate limit</span>
        <strong id="ut99-fps-current" data-limit="${current ?? ""}">${current === null ? "Off" : `${current} FPS`}</strong>
      </div>
      <div id="ut99-fps-advice" class="${weak ? "warn" : "src"}">${advice}</div>
      ${limit === null ? `
        <button type="button" class="ut99-secondary ut99-fps-open${weak ? " ut99-caution" : ""}" data-ut99="fps-focus"
          aria-describedby="ut99-fps-advice"${dis}>Set framerate limit</button>` : `
        <div class="ut99-row ut99-fps-edit">
          <input id="ut99-fps-limit" aria-label="Frame rate limit in FPS" aria-describedby="ut99-fps-advice ut99-fps-range"
            type="number" min="30" max="1000" step="1" inputmode="numeric" placeholder="Off" value="${escape(limit)}"${dis} />
          <span id="ut99-fps-range" class="src">30–1000 FPS. Leave blank to disable the limit.</span>
          <button type="button" data-ut99="fps-limit" data-weak="${weak}"${dis}>${fpsAction(weak, limit)}</button>
          <button type="button" class="ut99-secondary" data-ut99="fps-cancel">Cancel</button>
        </div>`}
      ${resultHtml("video")}
    </div>`;
}

// The result line for `n` files of the player's that the operation `op`
// moved into the kept folder; "" for none.
function keptHtml(n: number, op: string): string {
  if (n <= 0) return "";
  const one = n === 1;
  const files = `${n} file${one ? "" : "s"} of yours`;
  const find = `Click Open folder to find ${one ? "it" : "them"}.`;
  return op === "Repair"
    ? `<div class="src">Repair moved ${files} into the <code>kept</code> folder. ${find}</div>`
    : `<div class="src">${op} moved ${files} into the <code>kept</code> folder, because the game now has its own ${
        one ? "file with that name" : "files with those names"
      }. ${find}</div>`;
}

// The notes of an operation, one line each.
function notesHtml(notes: (string | null)[]): string {
  return notes.filter((n): n is string => !!n).map((n) => `<div class="warn">${escape(n)}</div>`).join("");
}

async function pickUt99Folder(): Promise<void> {
  let dir: string | string[] | null;
  try {
    dir = await open({
      directory: true,
      multiple: false,
      defaultPath: ut99.pickedPath ?? ut99.status?.default_install_path,
      title: "Choose a folder for UT99 (empty, or one this launcher installed UT99 in)",
    });
  } catch (err) {
    console.error("ut99 folder dialog failed:", err);
    return;
  }
  if (typeof dir !== "string") return;
  ut99.pickedPath = dir;
  drawUt99();
}

// Fresh install (asks first), update of the recorded install, or a
// Reinstall (asked for by reinstallUt99, with the build `asked` its
// question named, and `backup`, whether to back the settings up first).
async function installUt99(
  isUpdate: boolean,
  reinstall = false,
  asked: Extract<Ut99Offer, { kind: "build" }> | null = null,
  backup = false,
): Promise<void> {
  if (ut99.installing) return;
  if (!isUpdate && !reinstall) {
    const ok = await confirm(
      `The game and OldUnreal's patch are downloaded from OldUnreal's servers, archive.org or GitHub.\n\nThe Epic Games Terms of Service apply to the use and distribution of the game:\n${EPIC_TOS_URL}`,
      { title: "Install UT99", kind: "info", okLabel: "Accept and install", cancelLabel: "Cancel" },
    );
    if (!ok) return;
  }
  // Worked out now: the manifest answer is cleared while the install runs.
  // An Update whose build is current only puts back what is missing.
  const repairing = isUpdate && !reinstall && !!ut99.manifest?.up_to_date;
  // What is offered goes with the click: the backend does nothing when the
  // fresh manifest says otherwise, and sends back what is on offer now. A
  // click the tab can't name an offer for sends nothing. A Clean reinstall
  // sends the build its question named, only while that is still on offer.
  const offer = asked
    ? reinstallAfterQuestion(asked, reinstallOffer(ut99.manifest, ut99.manifestError))
    : offerOf(ut99.manifest, ut99.manifestError, repairing);
  const button = reinstall ? "Clean reinstall" : !isUpdate ? "Install" : "Update";
  if (!offer) {
    showResult("tab", asked
      ? `<span class="warn">${escape(REINSTALL_OFFER_CHANGED)}</span>`
      : `<span class="warn">The launcher can't tell what ${button} would install right now, so nothing was done. Click Check for updates, then click ${button} again.</span>`);
    drawUt99();
    return;
  }
  // An update to another build swaps the game folder: the settings are
  // backed up first, asked when 0 backups are kept.
  let sendBackup = backup;
  if (isUpdate && !reinstall && offer.kind === "build") {
    const answer = await askStep(backsUpAutomatically(ut99.status?.backups_kept), { kind: "update", build: `${offer.tag} (${archLabel(offer.arch)})` }, null);
    if (answer === null) return;
    sendBackup = answer;
  }
  let changed: Ut99ManifestStatus | null = null;
  const done = reinstall ? "Reinstalled" : !isUpdate ? "Installed" : isSwitch() ? "Switched to" : "Updated to";
  const what = reinstall ? "Reinstall" : !isUpdate ? "Install" : isSwitch() ? "Switch" : "Update";
  // Who moved files into the kept folder, for that result line.
  const op = reinstall ? "Clean reinstall" : !isUpdate ? "Install" : isSwitch() ? "The switch" : "Update";
  ut99.installing = true;
  ut99.reinstalling = reinstall;
  ut99.repairing = repairing;
  ut99.cancelRequested = false;
  ut99.progress = null;
  resetProgress();
  startUt99Action();
  drawUt99();
  try {
    const req = installRequest(reinstall, isUpdate ? null : ut99.pickedPath, offer, sendBackup);
    const s = await invoke<Ut99Status>(req.command, req.args);
    keepRecovered(s);
    changed = s.offer_changed;
    if (changed) {
      showResult("tab", `<span class="warn">What's on offer changed since you last checked, so nothing was done. Look at it again, then click ${button} again.</span>`);
    } else {
      // Only files put back: the build is the same, but what Verify found
      // may not be true any more.
      if (s.files_only) resetUt99Verify();
      else treeChanged();
      const notes = notesHtml([s.runtime_note, s.files_note, s.build_note]);
      const head = s.adopted
        ? `<span class="ok">✓ Using UT99 ${escape(s.installed?.tag ?? "")} from that folder.</span>`
        : s.files_only
        ? notes ? "" : `<span class="ok">✓ Updated.</span>`
        : `<span class="ok">${escape(installedText(done, s.installed?.tag ?? "UT99", reinstall, sendBackup))}</span>`;
      showResult("tab", head + notes + keptHtml(s.kept_moved, op));
    }
  } catch (err) {
    // Only the backend's own cancel is a cancel; any other error is shown
    // as it is, also after a Cancel click. A game changed but not recorded
    // is said as such, and notes about runtime files that stayed are kept.
    const f = installFailure(err);
    if (f.switched) treeChanged();
    // A Clean reinstall may have stopped after its backup.
    stepMayChange();
    const [head, ...rest] = installFailureLines(f, repairing
      ? "Update cancelled. What was already downloaded stays in the install folder, so the next Update picks up from there."
      : `${what} cancelled. The game you have wasn't changed. What was already downloaded stays in the install folder, so the next try picks up from there.`);
    showResult("tab", `<span class="warn">${escape(head)}</span>${backupNotesHtml(rest)}`);
  } finally {
    ut99.installing = false;
    ut99.reinstalling = false;
    ut99.repairing = false;
    ut99.cancelRequested = false;
    ut99.progress = null;
    resetProgress();
  }
  if (changed) {
    ut99.manifest = changed;
    ut99.manifestError = null;
    ut99.manifestLoading = false;
    drawUt99();
    return;
  }
  await refreshUt99();
}

// A clean install of the selected build with PG's settings; the install in
// use becomes the previous build.
async function reinstallUt99(): Promise<void> {
  // The build is named in the question and taken now: a check that ends
  // while the question is open can't change what this click installs.
  const asked = reinstallOffer(ut99.manifest, ut99.manifestError);
  if (!asked) return;
  const backup = await askStep(backsUpAutomatically(ut99.status?.backups_kept), { kind: "reinstall", question: reinstallQuestion(asked) }, () =>
    confirm(reinstallBackedUpQuestion(asked), {
      title: "Clean reinstall",
      kind: "warning",
      okLabel: "Clean reinstall",
      cancelLabel: "Cancel",
    }),
  );
  if (backup === null) return;
  await installUt99(true, true, asked, backup);
}

// Repairs what the last Verify found: the game's files (the same build made
// again), PG's files and the runtime files. When the game's part needs
// Microsoft's runtime installed in Windows, or would replace the previous
// build, asks first; the answers go with the next request, and whatever
// changed meanwhile is asked about again. Cancel on any question changes
// nothing more; a settings backup made before the question stays.
// `rebuild`: the game's files are made again, which swaps the game folder:
// the settings are backed up first, asked when 0 backups are kept.
async function repairUt99(rebuild: boolean): Promise<void> {
  const backup = rebuild ? await askStep(backsUpAutomatically(ut99.status?.backups_kept), { kind: "repair" }, null) : false;
  if (backup === null) return;
  let args: RepairArgs = firstRepair(backup);
  // A settings backup this Repair already made before it asked again.
  let made: RepairBackup = NO_REPAIR_BACKUP;
  for (;;) {
    const stop = await runRepair(args, made);
    if (!stop) return;
    made = stop.made;
    const said = repairStoppedLines(made);
    // A backup was made: the list has it, and the line says so while the
    // question is open, not that nothing was changed.
    if (made.taken !== null) {
      showResult("tab", `<span class="warn">${escape(said[0])}</span>${backupNotesHtml(said.slice(1))}`);
      void readUt99Backups();
    }
    // Nothing runs while the questions wait, so the tab is drawn again
    // first: behind them, and after Cancel, it shows Verify & Repair.
    drawUt99();
    const ask = stop.ask;
    if ((ask.runtime && !(await installRuntimeFirst())) || (ask.previous && !(await replacePrevious(ask.previous)))) {
      showResult("tab", `<span class="warn">${escape(said[0])}</span>${backupNotesHtml(said.slice(1))}`);
      return;
    }
    args = repairAgain(args, ask);
  }
}

// The question before a Repair installs Microsoft's Visual C++ runtime.
function installRuntimeFirst(): Promise<boolean> {
  return confirm(
    `Repair has to make the game's files again, and that needs Microsoft's Visual C++ runtime, which Windows doesn't have or has in an old version. Repair installs it first, and Windows asks for permission.\n\nTo stop Repair, click Cancel.`,
    { title: "Install the Visual C++ runtime?", kind: "warning", okLabel: "Install and repair", cancelLabel: "Cancel" },
  );
}

// The question before a Repair replaces the previous build `p`.
function replacePrevious(p: Ut99PreviousBuild): Promise<boolean> {
  const when = p.set_aside_at === null ? "" : `, set aside on ${new Date(p.set_aside_at * 1000).toLocaleString()}`;
  return confirm(
    `Repair makes the game's files again, and your current install becomes the previous build. That deletes the previous build you have now: OldUnreal ${p.tag}, ${archLabel(p.arch)}${when}. Its demos and screenshots are kept.\n\nAfter that, Restore previous build can't bring back that build's settings, maps and mods. To keep any of them, click Cancel and copy them out of the game.old folder in your install folder first.`,
    { title: "Replace the previous build?", kind: "warning", okLabel: "Repair", cancelLabel: "Cancel" },
  );
}

// One Repair request with the player's answers (`args`); shown like an
// install, with its progress and Cancel until the new files are put in
// place. Returns the questions when nothing was done, with the settings
// backup this Repair made so far (`made`, before this request).
async function runRepair(args: RepairArgs, made: RepairBackup): Promise<{ ask: RepairAsk; made: RepairBackup } | null> {
  if (ut99.installing) return null;
  ut99.installing = true;
  ut99.fixing = true;
  ut99.cancelRequested = false;
  ut99.progress = null;
  resetProgress();
  startUt99Action();
  drawUt99();
  try {
    // ut99::verify::Ut99Repair: the status, whether everything was
    // repaired, whether the runtime question has to be asked, and a
    // settings backup made before it had to ask (left out unless made).
    const s = await invoke<Ut99Status & { finished: boolean; confirm_runtime: boolean; backup_taken?: string; pruned?: string[] }>(
      "ut99_repair",
      { ...repairRequest(args, made) },
    );
    keepRecovered(s);
    if (s.confirm_previous || s.confirm_runtime) {
      return { ask: { previous: s.confirm_previous, runtime: s.confirm_runtime }, made: repairBackupOf(s, made) };
    }
    treeChanged();
    showResult(
      "tab",
      (s.finished
        ? `<span class="ok">✓ Repaired. Click Verify to check again.</span>`
        : `<span class="warn">Repair didn't finish.</span>`) +
        notesHtml([s.runtime_note, s.files_note, s.build_note]) +
        keptHtml(s.kept_moved, "Repair"),
    );
  } catch (err) {
    // The Verify result was used up: the tab offers Verify again, not a
    // Repair that can only say "Verify first". An error means nothing in
    // the game folder changed, unless it says the game was switched.
    const f = installFailure(err);
    if (f.switched) treeChanged();
    else resetUt99Verify();
    // A backup made before it stopped is in the list.
    if (args.backup) void readUt99Backups();
    const verify = f.switched || f.cancelled || f.message.includes("Verify") ? "" : " Click Verify to check again.";
    const [head, ...rest] = installFailureLines(f, "Repair cancelled. The game you have wasn't changed.");
    showResult("tab", `<span class="warn">${escape(head)}${verify}</span>${backupNotesHtml(rest)}`);
  } finally {
    ut99.installing = false;
    ut99.fixing = false;
    ut99.cancelRequested = false;
    ut99.progress = null;
    resetProgress();
  }
  await refreshUt99();
  return null;
}

// Puts one settings file back to PG's, backing the settings files up first
// as the number of backups kept or the player's answer says.
async function resetUt99Settings(file: string): Promise<void> {
  if (ut99.resetting || !SETTINGS_FILES.has(file)) return;
  const backup = await askStep(backsUpAutomatically(ut99.status?.backups_kept), { kind: "reset", file }, () =>
    confirm(
      `Replace ${file} with PG's settings?\n\nYour settings are saved as a backup first. Your other settings files are not changed.`,
      { title: `Restore PG's ${file}`, kind: "warning", okLabel: "Replace", cancelLabel: "Cancel" },
    ),
  );
  if (backup === null) return;
  ut99.resetting = true;
  startUt99Action();
  showResult("restore", `<span class="ut99-checking">Restoring PG's ${escape(file)}…</span>`);
  drawUt99();
  try {
    const call = resetSettingsCall(file, backup);
    const r = await invoke<Ut99Reset>(call.command, call.args);
    stepMayChange();
    keepRecovered(r.status);
    const kept = r.kept.length
      ? ` Kept your own ${escape(r.kept.join(", "))}; PG's ${r.kept.length === 1 ? "copy was" : "copies were"} not placed.`
      : "";
    showResult(
      "restore",
      `<span class="ok">✓ ${escape(file)} has PG's settings again.${kept}${r.backup === null ? ` ${NO_BACKUP}` : ""}</span>${backupNotesHtml(r.notes)}`,
    );
  } catch (err) {
    // It may have stopped after a backup or a write.
    stepMayChange();
    showResult("restore", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    ut99.resetting = false;
  }
  await refreshUt99();
}

async function cancelUt99(): Promise<void> {
  ut99.cancelRequested = true;
  drawUt99();
  let taken = false;
  try {
    taken = await invoke<boolean>("ut99_cancel");
  } catch (err) {
    showResult("tab", `<span class="warn">${escape(String(err))}</span>`);
  }
  if (!taken) {
    // Past the point of no return (or nothing to cancel): the install
    // finishes.
    ut99.cancelRequested = false;
    if (ut99.installing) showResult("tab", `<span class="warn">Too late to cancel: the new build is being put in place.</span>`);
    drawUt99();
  }
}

async function launchUt99(): Promise<void> {
  startLaunching();
  try {
    await invoke("ut99_launch");
    launchStarted();
    // Play may have set settings the launcher keeps at PG's value: say so, from the
    // settings list this session already holds (no network).
    void refreshUt99SettingsCheckLocal();
  } catch (err) {
    stopLaunching();
    showResult("tab", `<span class="ut99-danger">Launch failed: ${escape(String(err))}</span>`);
    void refreshAfterGame();
  }
}

// Whether our game runs or is launching: Play, Aim trainer and everything
// that only works with the game closed are off meanwhile.
function gameOpen(): boolean {
  return ut99.launching || ut99.look.unknown || !!ut99.status?.game_running;
}

// Play or Aim trainer was clicked: the button reads "Launching…" until the
// game is seen. A start is an action: what the tab said before goes.
function startLaunching(): void {
  ut99.launching = true;
  launchedAt = null;
  startUt99Action();
  drawUt99();
  followGame();
}

// The launch command started the game: the wait for it to appear begins.
function launchStarted(): void {
  launchedAt = Date.now();
}

// The start failed before the game could appear.
function stopLaunching(): void {
  ut99.launching = false;
  drawUt99();
}

// Look whether the game runs again in a few seconds, while it is launching
// or running. A process lookup only: no network.
function followGame(): void {
  if (gamePoll === null) gamePoll = window.setTimeout(() => void lookForGame(), GAME_POLL_MS);
}

async function lookForGame(): Promise<void> {
  gamePoll = null;
  let running: boolean;
  try {
    running = await invoke<boolean>("ut99_game_running");
  } catch {
    // No answer is not "not running": what the tab knew stays, and it looks
    // again. The failure is in the log. After a few failures, or once the
    // wait for a launch is over, the state is unknown: Play and everything
    // that needs the game closed stay off until a look succeeds, and the
    // tab, drawn from that state, says so.
    const waited = ut99.launching && launchWaitOver(launchedAt, Date.now());
    if (waited) ut99.launching = false;
    const wasUnknown = ut99.look.unknown;
    ut99.look = lookFailed(ut99.look, waited);
    if (ut99.look.unknown !== wasUnknown || waited) drawUt99();
    if (gameOpen()) followGame();
    return;
  }
  // A look that worked ends the unknown state; the tab is drawn from it.
  const wasUnknown = ut99.look.unknown;
  ut99.look = GAME_KNOWN;
  const s = ut99.status;
  if (running) {
    if (ut99.launching || wasUnknown || (s && !s.game_running)) {
      ut99.launching = false;
      if (s) ut99.status = { ...s, game_running: true };
      drawUt99();
    }
    followGame();
    return;
  }
  if (ut99.launching) {
    if (!launchWaitOver(launchedAt, Date.now())) return followGame();
    ut99.launching = false;
    showResult("tab", `<span class="ut99-danger">Unreal Tournament didn't start within 30 seconds.</span>`);
    drawUt99();
    return;
  }
  if (s?.game_running || wasUnknown) await refreshAfterGame();
}

// The game closed: the tab reads again what is on disk. No network: the
// settings check uses the list this session already holds.
async function refreshAfterGame(): Promise<void> {
  try {
    const s = await readStatus();
    if (s) keepRecovered(s);
    ut99.statusError = null;
  } catch (err) {
    ut99.statusError = String(err);
  }
  void refreshUt99Mouse();
  void refreshUt99AimTrainer();
  void refreshUt99SettingsCheckLocal();
  drawUt99();
  if (ut99.status?.game_running) followGame();
}

// Installs Microsoft's Visual C++ runtime, which the 64-bit build needs.
async function installUt99Runtime(): Promise<void> {
  if (ut99.installingRuntime) return;
  ut99.installingRuntime = true;
  startUt99Action();
  showResult("tab", `<span class="ut99-checking">Installing the Visual C++ runtime… Windows will ask for permission once.</span>`);
  drawUt99();
  try {
    // ut99::install::ut99_install_vc_runtime: the status, with what the
    // installer did, checked in Windows afterwards, in its runtime note.
    const s = await invoke<Ut99Status>("ut99_install_vc_runtime");
    keepRecovered(s);
    showResult("tab", `<span class="ok">✓ ${escape(s.runtime_note ?? "")}</span>`);
  } catch (err) {
    showResult("tab", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    ut99.installingRuntime = false;
  }
  await refreshUt99();
}

// Opens the install folder. It changes nothing, so it is no action that
// ends a result: the player opens it to look at what a result named.
async function openUt99Folder(): Promise<void> {
  try {
    await invoke("ut99_open_folder");
  } catch (err) {
    showResult("tab", `<span class="warn">${escape(String(err))}</span>`);
  }
}

async function revertUt99(): Promise<void> {
  const backup = await askStep(backsUpAutomatically(ut99.status?.backups_kept), { kind: "revert" }, () =>
    confirm("Go back to the build you had before the last change?\n\nYour settings are saved as a backup first.", {
      title: "Go back to the previous build",
      kind: "warning",
      okLabel: "Go back",
      cancelLabel: "Cancel",
    }),
  );
  if (backup === null) return;
  startUt99Action();
  try {
    const call = revertCall(backup);
    const s = await invoke<Ut99Status>(call.command, call.args);
    keepRecovered(s);
    treeChanged();
    // From a clean reinstall, the player's files from it went into a folder
    // of their own in kept: say where, not that the game had files by those
    // names.
    const kept = s.set_aside
      ? `<div class="src">Your other files from the clean reinstall, such as settings and maps, were moved to <code>${escape(
          s.set_aside,
        )}</code> in your install folder, so the build you went back to keeps its own settings. Click Open folder to find them.</div>`
      : keptHtml(s.kept_moved, "Going back");
    showResult("build", `<span class="ok">✓ Back on ${escape(s.installed?.tag ?? "the previous build")}.</span>${kept}`);
  } catch (err) {
    showResult("build", `<span class="warn">${escape(String(err))}</span>`);
  }
  await refreshUt99();
}

async function setUt99Options(): Promise<void> {
  const testing = (document.getElementById("ut99-testing") as HTMLInputElement | null)?.checked ?? false;
  const bit32 = (document.getElementById("ut99-32bit") as HTMLInputElement | null)?.checked ?? false;
  startUt99Action();
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_set_options", { testingChannel: testing, prefer32bit: bit32 }));
  } catch (err) {
    showResult("build", `<span class="warn">${escape(String(err))}</span>`);
  }
  await refreshUt99();
}

// The answer is the whole status: drawn as it is, nothing is asked again.
async function setUt99Priority(on: boolean): Promise<void> {
  startUt99Action();
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_set_high_priority", { on }));
    flashResult("performance", `<span class="ok">✓ Priority saved for your next launch.</span>`);
  } catch (err) {
    showResult("performance", `<span class="warn">${escape(String(err))}</span>`);
  }
  drawUt99();
}

// Writes one setting into the installed game's UnrealTournament.ini. The
// answer is drawn only when no refresh started meanwhile; when one did, its
// status may have been read before the write, so another refresh follows. A
// refused write (the game is running) redraws the controls from the status,
// which still holds the ini's value.
async function changeUt99Setting(command: string, args: Record<string, unknown>): Promise<boolean> {
  if (ut99.changingSetting) return false;
  ut99.changingSetting = true;
  startUt99Action();
  const mine = ut99Refresh;
  drawUt99();
  let overtaken = false;
  let written = false;
  try {
    const s = await invoke<Ut99Status>(command, args);
    written = true;
    overtaken = mine !== ut99Refresh;
    if (!overtaken) {
      keepRecovered(s);
      flashResult("video", `<span class="ok">✓ Saved</span>`);
    }
  } catch (err) {
    showResult("video", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    ut99.changingSetting = false;
  }
  if (overtaken) await refreshUt99();
  else {
    drawUt99();
    // The renderer picks which renderer's settings are checked; the list
    // this session holds has them all.
    void refreshUt99SettingsCheckLocal();
  }
  return written;
}

async function setUt99Renderer(id: string): Promise<void> {
  await changeUt99Setting("ut99_set_renderer", { id });
}

async function setUt99Hrtf(enabled: boolean): Promise<void> {
  await changeUt99Setting("ut99_set_hrtf", { enabled });
}

// The mouse row works its turn out for the picture the game opens with, so
// it is read again for the new screen mode.
async function setUt99Borderless(enabled: boolean): Promise<void> {
  const call = setBorderlessCall(enabled);
  if (await changeUt99Setting(call.command, call.args)) void refreshUt99Mouse();
}

// Sets the game's own frame rate limit from the box; empty is no limit. The
// backend refuses what is out of range. A limit that went in shows the ini's
// value again. A box the player has not typed in shows the ini's value, so
// Apply has nothing to send and closes the editor.
function fpsAction(weak: boolean, value: string): string {
  return weak && value !== "" ? "Apply anyway" : "Apply";
}

async function setUt99FrameRateLimit(): Promise<void> {
  if (!ut99.fpsTyped) {
    ut99.fpsLimitText = null;
    drawUt99();
    return;
  }
  const box = document.getElementById("ut99-fps-limit") as HTMLInputElement | null;
  const text = (box?.value ?? ut99.fpsLimitText ?? "").trim();
  ut99.fpsLimitText = text;
  // A number box gives "" for text that is no number; that must not read
  // as "no limit".
  if (box && !box.validity.valid) {
    startUt99Action();
    showResult("video", `<span class="warn">Enter a whole number from 30 to 1000, or leave it empty for no limit.</span>`);
    return;
  }
  const limit = text === "" ? null : Number(text);
  if (await changeUt99Setting("ut99_set_frame_rate_limit", { limit })) {
    ut99.fpsLimitText = null;
    drawUt99();
  }
}
