// ---- UT99 tab: Verify & Repair -----------------------------------------------
//
// Under Advanced options: Verify reads every file of the install and says,
// per class (the game's files, PG's maps and files, the Visual C++ runtime
// files), what is missing or different, with a Show toggle for the paths.
// When something can be repaired, one sentence says what Repair will do and
// a Repair button follows. Both need the game closed. The backend
// (src-tauri ut99::verify) does every file operation; Repair itself runs as
// an install does (ut99.ts), with its progress card and Cancel.

import { listen } from "@tauri-apps/api/event";

import { invoke } from "./ut99-log";
import { resultHtml, showResult, startUt99Action } from "./ut99-result";

// Mirrors src-tauri ut99::verify::Ut99Verify.
interface Ut99Verify {
  game: { checked: number; against_list: boolean; missing: string[]; changed: string[]; note: string | null };
  pg: { missing: string[]; differ: string[]; linked: string[]; note: string | null };
  runtime: { missing: string[]; installer_needed: boolean };
  repair: string | null;
}

interface Progress {
  phase: string;
  done: number;
  total: number;
}

const state = {
  running: false,
  progress: null as Progress | null,
  result: null as Ut99Verify | null,
  // Which class's paths are shown.
  open: { game: false, pg: false, runtime: false } as Record<"game" | "pg" | "runtime", boolean>,
};

let hooks: { redraw: () => void; repair: (rebuild: boolean) => Promise<void> } | null = null;

function escape(value: string): string {
  return value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

function size(bytes: number): string {
  if (bytes < 1e6) return bytes < 1000 ? `${bytes} B` : `${(bytes / 1000).toFixed(1)} KB`;
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(2)} GB` : `${(bytes / 1e6).toFixed(1)} MB`;
}

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

function progressText(p: Progress | null): string {
  if (!p || p.phase === "verify_game") {
    if (!p || p.total <= 0) return "Checking the game's files…";
    return `Checking the game's files ${Math.floor((p.done / p.total) * 100)}% — ${size(p.done)} / ${size(p.total)}`;
  }
  return "Checking PG's maps and files…";
}

function progressPct(p: Progress | null): number {
  if (!p) return 0;
  if (p.phase !== "verify_game") return 100;
  return p.total > 0 ? Math.floor((p.done / p.total) * 100) : 0;
}

// Wire the Verify and Repair buttons and the progress of a Verify. `redraw`
// draws the tab again; `repair` runs Repair as ut99.ts runs an install.
export function initUt99Verify(h: { redraw: () => void; repair: (rebuild: boolean) => Promise<void> }): void {
  hooks = h;
  void listen<Progress>("ut99-progress", (e) => {
    if (!state.running || !e.payload.phase.startsWith("verify_")) return;
    state.progress = e.payload;
    const bar = document.getElementById("ut99-verify-bar");
    if (bar) bar.style.width = `${progressPct(e.payload)}%`;
    const label = document.getElementById("ut99-verify-label");
    if (label) label.textContent = progressText(e.payload);
  });
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-verify]");
    if (!btn || btn.disabled) return;
    const action = btn.dataset.ut99Verify;
    if (action === "run") return void runVerify();
    if (action === "repair") return void hooks?.repair(!!state.result && (state.result.game.missing.length > 0 || state.result.game.changed.length > 0));
    if (action === "game" || action === "pg" || action === "runtime") {
      state.open[action] = !state.open[action];
      hooks?.redraw();
    }
  });
}

// The install changed (an update, a switch, going back, a Repair): what
// Verify said was about the old one.
export function resetUt99Verify(): void {
  if (state.running) return;
  state.result = null;
  state.open = { game: false, pg: false, runtime: false };
}

async function runVerify(): Promise<void> {
  if (state.running) return;
  state.running = true;
  state.progress = null;
  state.result = null;
  startUt99Action();
  hooks?.redraw();
  try {
    state.result = await invoke<Ut99Verify>("ut99_verify");
  } catch (err) {
    showResult("verify", `<div class="warn">${escape(String(err))}</div>`);
  } finally {
    state.running = false;
    state.progress = null;
  }
  hooks?.redraw();
}

function listHtml(key: "game" | "pg" | "runtime", groups: [string, string[]][]): string {
  const n = groups.reduce((sum, [, paths]) => sum + paths.length, 0);
  if (n === 0) return "";
  const toggle = `<button type="button" class="link-btn" data-ut99-verify="${key}" aria-expanded="${state.open[key]}">${
    state.open[key] ? "Hide" : "Show"
  }</button>`;
  if (!state.open[key]) return ` ${toggle}`;
  const items = groups
    .flatMap(([what, paths]) => paths.map((p) => `<li><code>${escape(p)}</code> ${what}</li>`))
    .join("");
  return ` ${toggle}<ul class="ut99-differ">${items}</ul>`;
}

function gameLine(r: Ut99Verify): string {
  const { missing, changed, checked, note } = r.game;
  const notes = note ? `<div class="warn">${escape(note)}</div>` : "";
  if (checked === 0) return `<div><b>The game's files</b>: not checked.</div>${notes}`;
  if (missing.length + changed.length === 0)
    return `<div class="ok">✓ <b>The game's files</b>: all ${checked} are as they were built.</div>${notes}`;
  const parts = [
    missing.length ? `${plural(missing.length, "file is", "files are")} missing` : "",
    changed.length ? `${plural(changed.length, "file differs", "files differ")}` : "",
  ].filter(Boolean);
  return `<div class="warn"><b>The game's files</b>: ${parts.join(", ")}.${listHtml("game", [
    ["missing", missing],
    ["differs", changed],
  ])}</div>${notes}`;
}

function pgLine(r: Ut99Verify): string {
  const { missing, differ, linked, note } = r.pg;
  if (note) return `<div class="warn"><b>PG's maps and files</b>: ${escape(note)}</div>`;
  if (missing.length + differ.length + linked.length === 0)
    return `<div class="ok">✓ <b>PG's maps and files</b>: all in place.</div>`;
  const parts = [
    missing.length ? `${plural(missing.length, "file is", "files are")} missing` : "",
    differ.length ? `${plural(differ.length, "file has", "files have")} PG's name but other content` : "",
    linked.length
      ? `${plural(linked.length, "file wasn't checked because it is a link", "files weren't checked because they are links")} to a file somewhere else (Repair leaves ${linked.length === 1 ? "it" : "them"} as ${linked.length === 1 ? "it is" : "they are"})`
      : "",
  ].filter(Boolean);
  return `<div class="warn"><b>PG's maps and files</b>: ${parts.join(", ")}.${listHtml("pg", [
    ["missing", missing],
    ["differs from PG's", differ],
    ["is a link, not checked", linked],
  ])}</div>`;
}

function runtimeLine(r: Ut99Verify): string {
  const { missing, installer_needed } = r.runtime;
  // Windows' own runtime is a separate finding. Repair installs it only
  // when it makes the game's files again, and asks first.
  const rebuild = r.game.missing.length > 0 || r.game.changed.length > 0;
  const system = installer_needed
    ? `<div class="warn"><b>Visual C++ runtime</b>: the 64-bit game needs Microsoft's Visual C++ runtime installed in Windows. Click Install runtime; Windows asks for permission.${
        rebuild ? " Repair needs it too, to make the game's files again: it asks you before it installs it." : ""
      }</div>`
    : "";
  if (missing.length === 0)
    return installer_needed ? system : `<div class="ok">✓ <b>Visual C++ runtime files</b>: nothing missing.</div>`;
  return `<div class="warn"><b>Visual C++ runtime files</b>: ${plural(missing.length, "file is", "files are")} missing or can't be used.${listHtml(
    "runtime",
    [["", missing]],
  )}</div>${system}`;
}

// The Verify & Repair part of Advanced options. `closed` is false while the
// game runs or something else holds the install.
export function verifyHtml(closed: boolean): string {
  const off = !closed || state.running ? " disabled" : "";
  const run = `<button type="button" class="ut99-secondary" data-ut99-verify="run"${off}>${
    state.running ? "Verifying…" : "Verify"
  }</button>`;
  const progress = state.running
    ? `<div class="game-progress"><div id="ut99-verify-bar" class="game-progress-bar" style="width:${progressPct(
        state.progress,
      )}%"></div></div>
      <div class="src" id="ut99-verify-label">${escape(progressText(state.progress))}</div>`
    : "";
  const error = resultHtml("verify");
  const r = state.result;
  const result = r
    ? `${gameLine(r)}${pgLine(r)}${runtimeLine(r)}${
        r.repair
          ? `<div class="ut99-advanced-row">${escape(r.repair)}
              <button type="button" class="ut99-secondary" data-ut99-verify="repair"${closed ? "" : " disabled"}>Repair</button></div>`
          : ""
      }`
    : "";
  return `<div class="src">Check every file of this install.</div>
    <div class="ut99-advanced-row">${run}</div>
    ${progress}${error}${result}`;
}
