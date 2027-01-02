// ---- Private access: the game's files ---------------------------------------
//
// Only in builds made with `npm run build:season`. The backend
// (`src-tauri/src/season/download`) does the work and holds the state; this
// file draws its answers and passes clicks on. A click carries the name of the
// button, a renderer out of two, or categories out of five; the backend knows
// no other ones. An answer has no address or digest in it, and folders only to
// be read: picking one is a window of the system's own.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { seasonBridge } from "./season-bridge";
import {
  asksForImport,
  downloadHtml,
  liveParts,
  runsOn,
  type DownloadAction,
  type DownloadView,
} from "./season-download-view";
import { CATEGORIES, type Category, type ImportAction, type Renderer } from "./season-settings-view";

type Ask = DownloadAction | ImportAction | Renderer;

const box = document.createElement("div");
let shown: DownloadView | null = null;
let signedIn = false; // as far as the sign-in's box knows
let html = "";
let timer = 0;
// What is ticked for an import, and what it was ticked for.
const picked = new Set<Category>();
let pickedFor = "";

function fill(view: DownloadView): void {
  const { bar, ...texts } = liveParts(view);
  for (const [part, text] of Object.entries(texts)) {
    const place = box.querySelector(`[data-live="${part}"]`);
    // Setting the same text again would be said again.
    if (place && place.textContent !== text) place.textContent = text;
  }
  const progress = box.querySelector<HTMLProgressElement>('progress[data-live="bar"]');
  if (bar === null) progress?.removeAttribute("value");
  else if (progress) progress.value = bar;
}

// Ticks belong to what was on the page when they were made.
function keepPicks(view: DownloadView): void {
  const now = JSON.stringify([view.import, view.notice === "import_changed" && view.revision]);
  if (now !== pickedFor) picked.clear();
  pickedFor = now;
}

// `again`: also when nothing changed, which gives a clicked button back.
function draw(view: DownloadView, again: boolean): void {
  // An answer that was overtaken by a newer one, or by a sign-out.
  if (shown && view.revision < shown.revision) return;
  if (!signedIn && view.phase !== "locked") return;
  shown = view;
  window.clearTimeout(timer);
  if (runsOn(view)) timer = window.setTimeout(() => void bridge.ask("status"), 1000);
  // Even a paused or verified release can expire before the session ends.
  // This reads local state only, without contacting the service.
  else if (view.build) timer = window.setTimeout(() => void bridge.ask("status"), 30_000);
  if (asksForImport(view) || !view.import) keepPicks(view);
  const next = downloadHtml(view, picked);
  if (next !== html || again) {
    const focused = box.contains(document.activeElement) ? document.activeElement?.id : "";
    html = next;
    box.innerHTML = next;
    if (focused) {
      const same = document.getElementById(focused) as HTMLButtonElement | null;
      const other = box.querySelector<HTMLElement>("button:not(:disabled), input:not(:disabled)");
      (same && !same.disabled ? same : other)?.focus();
    }
  }
  fill(view);
}

function request(command: Ask | "restore" | "status"): Promise<DownloadView> {
  switch (command) {
    case "restore":
      return invoke("season_download_status");
    case "dx11":
    case "dx12":
      return invoke("season_download_renderer", { renderer: command });
    case "apply":
      return invoke("season_import_apply", { categories: [...picked] });
    case "preview":
    case "close":
      return invoke(`season_import_${command}`);
    default:
      return invoke(`season_download_${command}`);
  }
}

const bridge = seasonBridge<DownloadView, Ask>(
  request,
  (changed) => listen("season-download-changed", changed),
  draw,
  () => {
    window.clearTimeout(timer);
    html = "";
    if (!signedIn) return box.replaceChildren();
    box.innerHTML = `<h2>Game files</h2>
      <p class="warn">Couldn't confirm the download's status. Check again before retrying your last action.</p>
      <button type="button" data-season-download="reconnect">Check status</button>`;
  },
);

// The sign-in changed, or ran out. Without one the box goes at once; what the
// backend says then only confirms it.
export function refreshDownloads(now: boolean): void {
  signedIn = now;
  if (signedIn) return void bridge.connect();
  window.clearTimeout(timer);
  html = "";
  box.replaceChildren();
  void bridge.ask("status");
}

export function initDownloads(after: Element): void {
  box.id = "season-download";
  box.className = "season-access";
  after.after(box);
  box.addEventListener("click", (event) => {
    const button = (event.target as Element).closest<HTMLButtonElement>(
      "[data-season-download], [data-season-import]",
    );
    if (!button) return;
    button.disabled = true;
    const { seasonDownload, seasonImport } = button.dataset;
    if (seasonDownload === "reconnect") void bridge.connect();
    else void bridge.ask((seasonDownload ?? seasonImport) as Ask, true);
  });
  box.addEventListener("change", (event) => {
    const changed = event.target as HTMLInputElement | HTMLSelectElement;
    if ("seasonRenderer" in changed.dataset) {
      // What is saved is drawn again, also when it is the one before.
      changed.disabled = true;
      return void bridge.ask(changed.value as Renderer, true);
    }
    const category = CATEGORIES.find((one) => one === changed.dataset.seasonPick);
    if (!category || !shown) return;
    if ((changed as HTMLInputElement).checked) picked.add(category);
    else picked.delete(category);
    draw(shown, false);
  });
}
