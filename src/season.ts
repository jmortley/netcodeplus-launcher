// ---- Private access (sign in with Discord) ---------------------------------
//
// Only in builds made with `npm run build:season`; a normal build does not
// contain this file. The backend (`src-tauri/src/season`) does all of it and
// decides what may show. This file draws its answers and passes clicks on. It
// never sees the session or the device code.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { seasonBridge } from "./season-bridge";
import { initDownloads, refreshDownloads } from "./season-download";
import { countdown, seasonHtml, type Action, type SeasonView } from "./season-view";
import "./season.css";

const box = document.createElement("div");
let shown: SeasonView | null = null;
let until = 0; // performance.now() when `shown`'s countdown ends
let timer = 0;

// `again`: also when nothing changed, which gives a clicked button back.
function draw(view: SeasonView, again: boolean): void {
  const before = shown;
  // An answer that was overtaken by a newer one.
  if (before && view.revision < before.revision) return;
  const same =
    before?.revision === view.revision && !before.hold_seconds === !view.hold_seconds;
  shown = view;
  const now = countdown(view);
  until = performance.now() + (now?.seconds ?? 0) * 1000;
  window.clearInterval(timer);
  if (now) timer = window.setInterval(tick, 1000);
  if (!same || again) refreshDownloads(view.phase === "signed_in");
  if (same && !again) return;
  const focused = box.contains(document.activeElement) ? document.activeElement?.id : "";
  box.innerHTML = seasonHtml(view);
  if (focused) {
    const next = document.getElementById(focused) ?? box.querySelector<HTMLElement>("[data-season]");
    next?.focus();
  }
}

function tick(): void {
  const now = shown && countdown(shown);
  if (!shown || !now) return;
  let left = (until - performance.now()) / 1000;
  // The timer may not count the time the PC slept; the clock does.
  if (shown.expires_at) left = Math.min(left, (Date.parse(shown.expires_at) - Date.now()) / 1000);
  const span = box.querySelector("[data-season-left]");
  if (span) span.textContent = now.text(left);
  if (left <= 0) {
    window.clearInterval(timer);
    // Gone from the screen first; the backend then says what comes next.
    if (shown.phase === "signed_in") {
      box.replaceChildren();
      refreshDownloads(false);
    }
    void bridge.ask("status", true);
  }
}

const bridge = seasonBridge(
  (command) => invoke<SeasonView>(`season_${command}`),
  (changed) => listen("season-changed", changed),
  draw,
  () => {
    window.clearInterval(timer);
    refreshDownloads(false);
    box.innerHTML = `<h2>Private access</h2>
      <p class="warn">Couldn't confirm the launcher status. Check again before retrying your last action.</p>
      <button type="button" data-season="reconnect">Check status</button>`;
  },
);

export async function initSeason(): Promise<void> {
  box.id = "season-access";
  box.className = "season-access";
  box.setAttribute("aria-live", "polite");
  // Next to the UT4 account, which is redrawn on its own: this box stays.
  document.getElementById("dash-account")?.after(box);
  initDownloads(box);
  box.addEventListener("click", (event) => {
    const button = (event.target as Element).closest<HTMLButtonElement>("[data-season]");
    if (!button) return;
    button.disabled = true;
    if (button.dataset.season === "reconnect") void bridge.connect();
    else void bridge.ask(button.dataset.season as Action, true);
  });
  // The PC may have slept, or the timers been held back, while out of sight.
  window.addEventListener("focus", () => void bridge.ask("status"));
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) void bridge.ask("status");
  });
  await bridge.connect();
}
