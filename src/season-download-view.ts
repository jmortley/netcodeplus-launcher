// ---- Private access: the game's files, and what is said about them ----------
//
// Text and HTML only, from the backend's view; `season-download.ts` does the
// rest. The names of a build come from its signed list, folders and files from
// the player's PC, and all of them are escaped.
//
// A build either is a game for this PC, which can be installed and played, or
// an older kind that is only downloaded (`installable` says which).
//
// While a download runs its numbers change several times a second. Those are
// the live parts: `downloadHtml` leaves places for them, `liveParts` says what
// goes in, and the HTML stays the same. So a button is never swapped away
// under the pointer, and a screen reader hears of a new step, not of a number.

import {
  importButton,
  importHtml,
  rendererHtml,
  type Category,
  type ImportView,
  type Renderer,
} from "./season-settings-view.js";
import { clock } from "./season-view.js";
import { escape, size } from "./ut99-format.js";

export type DownloadPhase =
  | "locked"
  | "idle"
  | "checking"
  | "ready"
  | "starting"
  | "scanning"
  | "downloading"
  | "verifying"
  | "finishing"
  | "paused"
  | "clearing"
  | "verified"
  | "unavailable"
  | "choosing"
  | "unpacking"
  | "proving"
  | "activating"
  | "installed"
  | "asking"
  | "examining"
  | "launching"
  | "comparing"
  | "importing";

export type DownloadNotice =
  | "no_keys"
  | "unpublished"
  | "incomplete"
  | "unverified"
  | "launcher_too_old"
  | "expired"
  | "rolled_back"
  | "changed"
  | "rate_limited"
  | "unavailable"
  | "bad_reply"
  | "refused"
  | "missing"
  | "corrupt"
  | "no_space"
  | "disk"
  | "in_use"
  | "record"
  | "linked"
  | "cancelled"
  | "unsupported"
  | "no_target"
  | "bad_package"
  | "folder_taken"
  | "folder_unsuitable"
  | "folder_too_long"
  | "folder_missing"
  | "folder_no_access"
  | "folder_disk"
  | "folder_in_use"
  | "folder_linked"
  | "folder_no_programs"
  | "intact"
  | "leftover"
  | "gone"
  | "outdated"
  | "unproven"
  | "damaged"
  | "extra_paks"
  | "base_damaged"
  | "archive_lost"
  | "in_the_way"
  | "close_to_update"
  | "set_aside"
  | "roster"
  | "roster_later"
  | "profile"
  | "running"
  | "no_vulkan"
  | "libraries"
  | "game_forbidden"
  | "game_ended"
  | "game_failed"
  | "renderer_unsaved"
  | "games_running"
  | "import_changed";

export type Platform = "windows-x86_64" | "linux-x86_64";

export interface InstalledView {
  build: string;
  current: boolean | null;
  proven: boolean;
  // Its own files are damaged: only the whole download repairs it.
  damaged: boolean;
}

// Mirrors the `season_download_*` commands' DownloadView.
export interface DownloadView {
  revision: number;
  phase: DownloadPhase;
  build: string | null;
  maps: string | null;
  total_bytes: number;
  reused_bytes: number;
  need_bytes: number;
  have_bytes: number;
  checked_bytes: number;
  check_bytes: number;
  speed: number | null;
  notice: DownloadNotice | null;
  details: string[];
  // What else there is to say, each with its names.
  more: [DownloadNotice, string[]][];
  platform: Platform | null;
  installable: boolean;
  unpacked_bytes: number;
  folder: string | null;
  folder_notice: DownloadNotice | null;
  room_bytes: number;
  free_bytes: number | null;
  elsewhere_bytes: number;
  // Only a few small files are added to the installed game.
  patch: boolean;
  // A damaged game isn't downloaded again without another click.
  asks: boolean;
  installed: InstalledView | null;
  trouble: boolean;
  wait_seconds: number | null;
  short_bytes: number;
  hold_seconds: number | null;
  can_check: boolean;
  can_start: boolean;
  can_pause: boolean;
  can_cancel: boolean;
  can_choose: boolean;
  can_repair: boolean;
  can_play: boolean;
  renderer: Renderer | null;
  can_set_renderer: boolean;
  import: ImportView | null;
}

// The `season_download_*` commands a button can ask for.
export type DownloadAction = "check" | "start" | "pause" | "cancel" | "choose" | "repair" | "play";

const PLATFORMS: Record<Platform, string> = {
  "windows-x86_64": "Windows 64-bit",
  "linux-x86_64": "Linux 64-bit · Native",
};

const NOTICES: Record<Exclude<DownloadNotice, "no_space">, string> = {
  no_keys: "This launcher can't check a build's signatures yet, so downloads are off.",
  unpublished: "No build is published right now. Check again later.",
  incomplete:
    "The published build is missing a signature, so it can't be downloaded. Check again later.",
  unverified:
    "The published build didn't pass its signature check, so nothing was downloaded from it. Check again later.",
  launcher_too_old: "This build needs a newer launcher. Update the launcher, then check again.",
  expired:
    "The published build is past its end date. Check that your PC's date and time are right, or check again later.",
  rolled_back:
    "The server offered an older build than one this launcher has already accepted, so it was refused. Check again later.",
  changed: "A different build was published meanwhile. Have a look, then go on with it.",
  rate_limited: "Too many requests from your connection.",
  unavailable:
    "The download service can't be reached right now. Check your internet connection, or try again later.",
  bad_reply: "The download service sent an answer the launcher can't accept.",
  refused: "The download storage didn't accept the launcher's links. Try again in a few minutes.",
  missing: "A file of this build isn't on the server. Check for updates, or try again later.",
  corrupt: "A file arrived damaged twice and wasn't kept.",
  disk: "The launcher couldn't read or write its download folder. Check the drive, then try again.",
  in_use: "Another program, maybe a second launcher, is using the download folder.",
  record:
    "The launcher couldn't read or write its note of the newest build it has accepted, so it can't tell whether this one is current.",
  linked:
    "The download folder leads somewhere else, through a link or another file with its name. The launcher doesn't write there.",
  cancelled: "Cancelled. Unfinished files were removed, complete downloads were kept.",
  unsupported:
    "There is no game for this kind of PC. It runs on 64-bit Windows and, natively, on 64-bit Linux. A Windows launcher that runs on Linux can't install it: use the Linux launcher.",
  no_target: "This build has no game for your system. Check again later.",
  bad_package:
    "The downloaded game isn't put together as its signed list says, so it wasn't installed. Check for updates, or tell an admin.",
  folder_taken:
    "There is already a folder with the name the launcher uses, and the launcher didn't make it. It stays as it is. Choose another folder.",
  folder_unsuitable:
    "The game can't be installed in this folder. Choose one on a drive of this PC that doesn't belong to another game or to the launcher.",
  folder_too_long: "This folder's path is too long for the game's files. Choose a shorter one.",
  folder_missing: "The chosen folder isn't there. Connect its drive, or choose another folder.",
  folder_no_access: "The launcher isn't allowed to write to this folder. Choose another one.",
  folder_disk:
    "The launcher couldn't read or write the game's folder. Check the drive, then try again.",
  folder_in_use:
    "Another program, maybe a second launcher or the game itself, is using the game's folder. Close it, then try again.",
  folder_linked:
    "The way to the game's folder now leads through a link to somewhere else. The launcher doesn't write there.",
  folder_no_programs:
    "Programs can't run from this drive. On Linux, a drive that is mounted with “noexec” or without Linux permissions does that. Choose another folder.",
  intact: "Every installed file is there and matches the signed list.",
  leftover:
    "The new build is installed. The one before had files that aren't the launcher's, so those were left here:",
  gone: "The installation isn't there any more. Install the game again.",
  outdated: "A newer build is published. Install the update to play.",
  unproven: "This launcher hasn't checked the installation yet. Verify it before you play.",
  damaged: "Files of the game are missing or were changed. Repair it, then play.",
  extra_paks:
    "There are game PAKs here that don't belong to this build, and the game would load them. Move them somewhere else, then play:",
  base_damaged:
    "Files of the installed game are missing or damaged, and the download they came from isn't on this PC any more. So a repair needs the whole game. Nothing was downloaded yet.",
  archive_lost:
    "What was already downloaded of the game is missing or damaged, or can't be continued. So more has to be downloaded than the launcher said before. This is how much it is now:",
  in_the_way:
    "There are files with the names of this update's files, and the launcher didn't put them there. They stay as they are. Move them somewhere else, then update:",
  close_to_update: "The game is running. Close it, then update.",
  set_aside:
    "The game is ready. Files of an update had been changed since it was installed, so the launcher moved them here:",
  roster:
    "The game is ready, but the launcher couldn't add this build's extra characters to the Force Models list in this file. Nothing in it was changed. The launcher tries again every time you press Play:",
  roster_later:
    "The game is ready. It first takes over your old team skins, in your next match or when you open its Force Models menu (F5). When you press Play after that, the launcher adds this build's extra characters to the Force Models list.",
  profile:
    "The launcher couldn't prepare the game's own settings folder. Check that your drive isn't full or read-only.",
  running: "The game is already running.",
  no_vulkan:
    "The game started, but the launcher couldn’t find the Vulkan loader in the usual locations. If no window opens, install Vulkan support for your graphics card.",
  libraries: "The game couldn't start because this system lacks libraries it needs:",
  game_forbidden:
    "The system doesn't let the game's program run. A security program, or a drive that programs can't run from, may be the reason.",
  game_ended:
    "The game ended right after it was started. Update your graphics driver, or verify the installed files, then try again.",
  game_failed: "The system couldn't start the game. Verify the installed files, then try again.",
  renderer_unsaved:
    "The launcher couldn't save this choice, so the renderer is still the one before. Check your drive, then try again.",
  games_running:
    "Close this game and UT4 4.15 first. They save their settings when they close, so an import has to wait until then.",
  import_changed:
    "Some of these settings changed since they were shown, so nothing was imported. This is how they are now: have another look, then import them.",
};

// These say how things are, not that something went wrong.
const CALM: DownloadNotice[] = [
  "unpublished",
  "changed",
  "cancelled",
  "intact",
  "leftover",
  "outdated",
  "close_to_update",
  "set_aside",
  "roster_later",
  "running",
  "games_running",
  "import_changed",
];

function sentence(notice: DownloadNotice, view: DownloadView): string {
  if (notice !== "no_space") return NOTICES[notice];
  return view.short_bytes > 0
    ? `There isn't enough room on the drive. Free up about ${size(view.short_bytes)} more, then try again.`
    : "The drive is full. Free up some room, then try again.";
}

const said = (notice: DownloadNotice, text: string) =>
  `<p${CALM.includes(notice) ? "" : ' class="warn"'}>${text}</p>`;

function noticeHtml(notice: DownloadNotice, details: string[], view: DownloadView): string {
  // Without a name there is only the loader itself: another kind of Linux.
  if (notice === "libraries" && details.length === 0) {
    return said(
      notice,
      "The game couldn't start because this system lacks the standard C library (glibc) it is made for.",
    );
  }
  const names = details.map((name) => `<li>${escape(name)}</li>`).join("");
  return `${said(notice, sentence(notice, view))}${names && `<ul class="season-place">${names}</ul>`}`;
}

const noticesHtml = (view: DownloadView) =>
  (view.notice ? [noticeHtml(view.notice, view.details, view)] : [])
    .concat(view.more.map(([notice, details]) => noticeHtml(notice, details, view)))
    .join("");

const LIVE = ["status", "trouble", "detail", "hold"] as const;

// What goes into the places `downloadHtml` leaves. `bar`: 0 to 1, or null for
// "can't say yet".
export type LiveParts = Record<(typeof LIVE)[number], string> & { bar: number | null };

const share = (part: number, whole: number) => (whole > 0 ? Math.min(1, part / whole) : 1);

// "about 4 min left"
function timeLeft(seconds: number): string {
  if (seconds < 60) return "less than a minute left";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `about ${minutes} min left`;
  return `about ${Math.floor(minutes / 60)} h ${minutes % 60} min left`;
}

export function liveParts(view: DownloadView): LiveParts {
  const parts: LiveParts = { status: "", trouble: "", detail: "", hold: "", bar: null };
  const arrived = `${size(view.have_bytes)} of ${size(view.need_bytes)}`;
  const checked = `${size(view.checked_bytes)} of ${size(view.check_bytes)}`;
  switch (view.phase) {
    case "starting":
      parts.status = "Checking your access and the published build…";
      break;
    case "scanning":
      parts.status = "Checking the files that are already here…";
      if (!view.check_bytes) break;
      parts.detail = checked;
      parts.bar = share(view.checked_bytes, view.check_bytes);
      break;
    // One step for the ear: small files switch between the two all the time.
    case "downloading":
    case "verifying": {
      parts.status = "Downloading, and checking each file…";
      parts.bar = share(view.have_bytes, view.need_bytes);
      parts.detail = arrived;
      if (view.phase === "verifying") parts.detail += ` · checking a file: ${checked}`;
      else if (view.speed) {
        const left = (view.need_bytes - view.have_bytes) / view.speed;
        parts.detail += ` · ${size(view.speed)}/s · ${timeLeft(left)}`;
      }
      break;
    }
    case "finishing":
      parts.status = "All files are here. Checking once more that this build is current…";
      break;
    case "paused":
      parts.bar = share(view.have_bytes, view.need_bytes);
      parts.detail = `${arrived} downloaded`;
      break;
    case "asking":
      parts.status = "Checking your access and the published build…";
      break;
    case "unpacking":
    case "proving":
    case "examining":
      parts.status = {
        unpacking: "Download verified. Unpacking the game…",
        proving: "Unpacked. Checking every installed file…",
        examining: "Checking the installed files…",
      }[view.phase];
      parts.detail = checked;
      parts.bar = share(view.checked_bytes, view.check_bytes);
      break;
    case "activating":
      parts.status = view.can_cancel
        ? "All files are right. Checking once more that this build is current…"
        : "Finishing installation and checking old files before cleanup…";
      break;
    case "launching":
      parts.status = "Starting the game…";
      break;
    case "comparing":
      parts.status = "Comparing the settings of both games…";
      break;
    case "importing":
      parts.status = "Backing up and importing your settings…";
      break;
  }
  if (view.trouble) parts.trouble = "The server isn't answering as it should. Trying again…";
  if (view.wait_seconds) {
    parts.trouble += `${parts.trouble && " "}Going on in ${clock(view.wait_seconds)}.`;
  }
  if (view.hold_seconds) parts.hold = `You can try again in ${clock(view.hold_seconds)}.`;
  return parts;
}

const place = (part: (typeof LIVE)[number], kind = "") =>
  `<p${kind && ` class="${kind}"`} data-live="${part}"></p>`;

const bar = (what: string) =>
  `<progress max="1" data-live="bar" aria-label="${what} progress"></progress>`;
const BAR = bar("Download");

function button(action: DownloadAction, label: string, kind: "" | "link-btn" = "", on = true) {
  return `<button id="season-download-${action}" type="button"${kind && ` class="${kind}"`} data-season-download="${action}"${on ? "" : " disabled"}>${label}</button>`;
}

const actions = (...buttons: string[]) =>
  `<div class="season-actions">${buttons.filter(Boolean).join("")}</div>`;

function releaseHtml(view: DownloadView): string {
  if (view.build === null) return "";
  return `<p>Build <strong>${escape(view.build)}</strong>, maps <strong>${escape(view.maps ?? "")}</strong></p>`;
}

// Where the game goes and what it needs there, before it is installed.
function placeHtml(view: DownloadView): string {
  if (!view.installable) return "";
  const lines = [];
  if (view.platform) lines.push(`<p>For <strong>${PLATFORMS[view.platform]}</strong></p>`);
  if (view.folder) {
    lines.push(`<p>Goes to <span class="season-place">${escape(view.folder)}</span></p>`);
  }
  if (view.folder_notice) {
    lines.push(said(view.folder_notice, sentence(view.folder_notice, view)));
  } else if (view.room_bytes > 0) {
    const free = view.free_bytes === null ? "" : `, ${size(view.free_bytes)} is free`;
    const kept =
      view.installed && !view.patch ? " The installed build stays until the new one is ready." : "";
    const low = view.free_bytes !== null && view.free_bytes < view.room_bytes;
    lines.push(
      `<p class="${low ? "warn" : "src"}">Needs ${size(view.room_bytes)} on that drive${free}.${kept}</p>`,
    );
    if (view.elsewhere_bytes > 0) {
      lines.push(
        `<p class="src">The download needs another ${size(view.elsewhere_bytes)} on the drive with the launcher's own files.</p>`,
      );
    }
  }
  return lines.join("");
}

// The installation there is, unless it is what the whole box is about.
function installedHtml(view: DownloadView): string {
  if (!view.installed || view.phase === "installed") return "";
  const damaged =
    view.installed.damaged && view.notice !== "base_damaged"
      ? '<p class="warn">Some of its files are missing or damaged.</p>'
      : "";
  return `<p>Installed: build <strong>${escape(view.installed.build)}</strong></p>${damaged}`;
}

// What the button that begins says for a game this PC can have.
const installLabel = (view: DownloadView) =>
  view.installed ? (view.installed.damaged ? "Repair" : "Update") : "Install";

const chooseButton = (view: DownloadView) =>
  view.can_choose ? button("choose", "Choose another folder…", "link-btn") : "";

// Play, with what it is going to draw with.
const playButtons = (view: DownloadView) => [
  button("play", "Play", "", view.can_play),
  rendererHtml(view.renderer, view.can_set_renderer),
];

// Playing and checking what is installed, as far as it can be done now.
// A build that was replaced can only be updated.
const installedButtons = (view: DownloadView) =>
  view.installed && view.installed.current !== false
    ? [
        ...(view.can_play ? playButtons(view) : []),
        button("repair", "Verify / Repair", "link-btn", view.can_repair),
        view.can_play ? importButton(true) : "",
      ]
    : [];

const INSTALLED = '<p class="ok">Installed</p>';

function installedBodyHtml(view: DownloadView): string {
  const fine = view.installed?.proven ?? false;
  const text = fine
    ? INSTALLED
    : view.notice === "unproven" || view.notice === "damaged"
      ? ""
      : `<p class="warn">${NOTICES.unproven}</p>`;
  const where = view.folder
    ? `<p class="src">In <span class="season-place">${escape(view.folder)}</span></p>`
    : "";
  return `${text}${where}${place("hold", "src")}${actions(
    ...(fine ? playButtons(view) : []),
    button("repair", "Verify / Repair", fine ? "link-btn" : "", view.can_repair),
    fine ? importButton(view.can_play) : "",
    button("check", "Check for updates", "link-btn", view.can_check),
  )}`;
}

function readyHtml(view: DownloadView): string {
  const here = view.reused_bytes > 0 ? ` ${size(view.reused_bytes)} is already on this PC.` : "";
  const text = view.patch
    ? `${view.need_bytes > 0 ? `${size(view.need_bytes)} to download` : "Nothing to download"}. The installed files are checked first, and the game itself isn't downloaded again.`
    : view.need_bytes === 0
      ? `All ${size(view.total_bytes)} of it seem to be on this PC. The files still have to be checked.`
      : view.have_bytes > 0
        ? `${size(view.need_bytes - view.have_bytes)} left to download.${here}`
        : `${size(view.need_bytes)} to download.${here}`;
  const start = view.installable
    ? installLabel(view)
    : view.need_bytes === 0
      ? "Check the files"
      : view.have_bytes > 0
        ? "Resume download"
        : "Download";
  return `<p>${text}</p>${placeHtml(view)}${place("hold", "src")}${actions(
    button("start", start, "", view.can_start),
    chooseButton(view),
    ...installedButtons(view),
    button("check", "Check for updates", "link-btn", view.can_check),
    view.can_cancel ? button("cancel", "Remove unfinished files", "link-btn") : "",
  )}`;
}

function bodyHtml(view: DownloadView): string {
  switch (view.phase) {
    case "locked":
      return "";
    case "idle":
      return `${view.notice || view.installed ? "" : '<p class="src">See whether a build is ready to download.</p>'}
        ${place("hold", "src")}${actions(
          ...installedButtons(view),
          button("check", "Check for updates", view.installed ? "link-btn" : "", view.can_check),
        )}`;
    case "unavailable":
      return `${place("hold", "src")}${actions(button("check", "Check for updates", "", view.can_check))}`;
    case "choosing":
      return `<p class="src">Choose a folder in the window that opened. The launcher makes a folder of its own in it.</p>${actions(
        button("cancel", "Cancel", "link-btn"),
      )}`;
    case "asking":
      return `${place("trouble", "warn")}${actions(button("cancel", "Cancel", "link-btn"))}`;
    case "launching":
    case "importing":
      return "";
    case "comparing":
      return actions(button("cancel", "Cancel", "link-btn"));
    case "unpacking":
    case "proving":
    case "activating":
      return `${bar("Installation")}${place("detail", "src")}${place("trouble", "warn")}
        <p class="src">${
          view.patch
            ? "Cancelling leaves the installed build as it was."
            : `Cancelling removes what was unpacked. The download${view.installed ? " and the installed build stay" : " stays"}.`
        }</p>
        ${actions(button("cancel", "Cancel installation", "link-btn"))}`;
    case "examining":
      return `${bar("Check")}${place("detail", "src")}${place("trouble", "warn")}
        <p class="src">${
          view.asks
            ? "If files of the game are damaged, you can decide before all of it is downloaded again."
            : "If something is wrong, the game is installed again from the download."
        }</p>
        ${actions(button("cancel", "Cancel", "link-btn"))}`;
    case "installed":
      return installedBodyHtml(view);
    case "checking":
      return `<p class="src">Checking what is published…</p>${place("trouble", "warn")}${actions(
        view.can_cancel ? button("cancel", "Cancel", "link-btn") : "",
      )}`;
    case "ready":
      return readyHtml(view);
    case "starting":
    case "scanning":
    case "downloading":
    case "verifying":
    case "finishing":
      return `${BAR}${place("detail", "src")}${place("trouble", "warn")}
        <p class="src">Pausing keeps what has arrived. Cancelling removes unfinished files.</p>
        ${actions(button("pause", "Pause"), button("cancel", "Cancel download", "link-btn"))}`;
    case "paused":
      return `${view.notice ? "" : "<p>The download is paused.</p>"}${BAR}${place("detail", "src")}${place("hold", "src")}${actions(
        button("start", view.notice ? "Try again" : "Resume download", "", view.can_start),
        view.notice ? chooseButton(view) : "",
        button("cancel", "Cancel download", "link-btn"),
        button("check", "Check for updates", "link-btn", view.can_check),
      )}`;
    case "clearing":
      return '<p class="src">Removing the unfinished files…</p>';
    case "verified":
      if (view.installable) {
        return `<p class="ok">Download verified</p>
          <p>${view.installed ? "The update" : "The game"} isn't installed yet.</p>${placeHtml(view)}
          ${place("hold", "src")}${actions(
            button("start", installLabel(view), "", view.can_start),
            chooseButton(view),
            ...installedButtons(view),
            button("check", "Check for updates", "link-btn", view.can_check),
          )}`;
      }
      return `<p class="ok">Download verified</p>
        <p>All ${size(view.total_bytes)} of this build are on this PC and match its signed list. Nothing is installed, and this launcher can't start the build yet.</p>
        ${place("hold", "src")}${actions(button("check", "Check for updates", "link-btn", view.can_check))}`;
  }
}

// Everything but the live parts. Empty without a session. `picked`: what is
// ticked for an import.
export function downloadHtml(
  view: DownloadView,
  picked: ReadonlySet<Category> = new Set(),
): string {
  if (view.phase === "locked") return "";
  // Said out loud when it changes: the step of a running download, and why one
  // ended.
  const told = `<div aria-live="polite">${place("status")}${noticesHtml(view)}</div>`;
  // It takes the place of the other buttons, which would put it away.
  const body =
    view.import && asksForImport(view)
      ? `${INSTALLED}${place("hold", "src")}${importHtml(view.import, picked, view.can_play)}`
      : bodyHtml(view);
  return `<h2>Game files</h2>${releaseHtml(view)}${installedHtml(view)}${told}${body}`;
}

// Whether the import waits for the player. While it works, the page says so as
// with any other work.
export const asksForImport = (view: DownloadView) =>
  view.import !== null && (view.phase === "installed" || view.phase === "idle");

// The backend tells of its own changes. A time that runs down, and a speed that
// falls to nothing, have to be asked for.
export const runsOn = (view: DownloadView) =>
  Boolean(view.wait_seconds || view.hold_seconds) || view.phase === "downloading";
