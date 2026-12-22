// ---- UT99 tab: aim trainer button ---------------------------------------------
//
// "Aim trainer" under Play, shown only when the backend (src-tauri
// ut99::aimtrainer) says every file of RT's aim trainer is in the game with
// PG's bytes; the tab never guesses from the maps list. The trainer comes
// with PG's maps, so the status is asked again on every refresh of the tab
// (after an Install or Update, too).

import { invoke } from "./ut99-log";
import { resultHtml, showResult } from "./ut99-result";

// Mirrors src-tauri ut99::aimtrainer::Ut99AimTrainer.
interface Ut99AimTrainer {
  ready: boolean;
  version: string | null;
  line: string;
  problem: boolean;
}

const trainer = {
  status: { ready: false, version: null, line: "", problem: false } as Ut99AimTrainer,
  // Play is off (e.g. the Visual C++ runtime is missing).
  disabled: false,
  // A start from this button is running.
  starting: false,
};
let wired = false;
let asked = 0;
// The tab's Launching state: begun on a click, its wait for the game begun
// once the start command answered, ended when the start fails.
let launch = { starting: () => {}, started: () => {}, failed: () => {} };

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function inner(): string {
  const s = trainer.status;
  const button = s.ready
    ? `<button type="button" class="ut99-secondary" data-ut99-aim="play"${
        trainer.disabled || trainer.starting ? " disabled" : ""
      }>Aim trainer</button>
      <div class="src">Offline · RT${s.version ? ` · ${escape(s.version)}` : ""} · MIT</div>`
    : "";
  const line = s.line ? `<div class="${s.problem ? "warn" : "src"}">${escape(s.line)}</div>` : "";
  return button + line + resultHtml("trainer");
}

// The button, inside a holder that is refreshed in place.
export function aimTrainerHtml(disabled: boolean): string {
  trainer.disabled = disabled;
  return `<div id="ut99-aimtrainer">${inner()}</div>`;
}

function redraw(): void {
  const el = document.getElementById("ut99-aimtrainer");
  if (el) el.innerHTML = inner();
}

// Ask whether the button shows. Only the latest answer is drawn.
export async function refreshUt99AimTrainer(): Promise<void> {
  const mine = ++asked;
  try {
    const s = await invoke<Ut99AimTrainer>("ut99_aimtrainer_status");
    if (mine !== asked) return;
    trainer.status = s;
  } catch {
    if (mine !== asked) return;
    trainer.status = { ready: false, version: null, line: "", problem: false };
  }
  redraw();
}

// The installed tree changed: drop the old tree's answer at once (and any
// still on its way). It is asked again by the next refresh of the tab.
export function resetUt99AimTrainer(): void {
  asked++;
  trainer.status = { ready: false, version: null, line: "", problem: false };
  redraw();
}

async function startTrainer(): Promise<void> {
  if (trainer.starting) return;
  trainer.starting = true;
  launch.starting();
  try {
    await invoke("ut99_aimtrainer_launch");
    launch.started();
  } catch (err) {
    showResult("trainer", `<div class="warn">${escape(String(err))}</div>`);
    launch.failed();
  } finally {
    trainer.starting = false;
  }
  await refreshUt99AimTrainer();
}

// Wires the button; `hooks` begin the tab's Launching state, begin its wait
// for the game and end it. Called once at launcher start.
export function initUt99AimTrainer(hooks: { starting: () => void; started: () => void; failed: () => void }): void {
  if (wired) return;
  wired = true;
  launch = hooks;
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-aim]");
    if (!btn || btn.disabled) return;
    void startTrainer();
  });
}
