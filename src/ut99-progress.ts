// ---- UT99 tab: install progress ----------------------------------------------
//
// The progress inside the install card (ut99.ts owns the card, its title,
// Cancel and the message): a four-stage tracker (Download, Prepare game,
// Install game, Community content), the running operation with its own unit
// (bytes, maps, or none), and for downloads the measured speed and the time
// left, shown only once they can be trusted.
//
// What the backend sends (src-tauri ut99::install::emit, `ut99-progress`):
// - download_image / download_patch / download_preset: bytes from the
//   network. The first report is the resume point of a partial download; a
//   mirror that ignores the resume starts again at 0.
// - verify_*: bytes hashed from disk, before a download (a kept file) and
//   after it.
// - copy_image, unpack_patch, hash_files: bytes; decompress_maps: maps.
// - preset (0/0) and switch (0/1, then 1/1 once in place): no measure.
// - runtime: the Visual C++ runtime download (bytes, and its hash under the
//   same name), then 0/0 while its installer runs. Before the point of no
//   return (cancellable) it prepares this PC for building the game, after it
//   it is part of installing.
// - runtime_files: the runtime's files for the game, after the switch.
// - content: PG's maps and files, last; 0/0 first, then bytes of the whole
//   index. Files already here count at once (a jump, not network).

import { escape, size } from "./ut99-format";
import "./ut99-progress.css";

// Mirrors src-tauri ut99::install::Progress.
export interface Ut99Progress {
  phase: string;
  done: number;
  total: number;
  // A cancel can still stop the install: it is before its point of no
  // return (the switch).
  cancellable: boolean;
}

const STAGES = ["Download", "Prepare game", "Install game", "Community content"] as const;

type Unit = "bytes" | "maps" | "none";

interface Operation {
  label: string;
  unit: Unit;
  // Its bytes come from the network: speed and time left may be shown.
  network: boolean;
  // Its place in STAGES; -1 for a phase this file does not know.
  stage: number;
}

// The measure of one download, for its speed and time left.
interface Meter {
  phase: string;
  total: number;
  // The last report.
  done: number;
  at: number;
  // Bytes counted as network traffic since the meter started (jumps and the
  // resume point are not).
  counted: number;
  // (time, counted) within the window.
  samples: { t: number; c: number }[];
  // Start of the current steady measurement: the first report, or the
  // first one after a stall.
  since: number;
  // Last report that brought bytes.
  movedAt: number;
  // What is on screen, refreshed at most once a second.
  shownAt: number;
  shownSpeed: number | null;
}

// The speed is the bytes of the last WINDOW_MS.
const WINDOW_MS = 8000;
// Speed only after this much steady data, time left after ETA_MS.
const WARMUP_MS = 3000;
const ETA_MS = 5000;
// No bytes for this long: no speed, no time left, and the measure starts
// again when bytes come back.
const STALL_MS = 5000;
// How often the speed and time left on screen change.
const REFRESH_MS = 1000;
// Reports come every 200 ms while bytes flow; a gap longer than this counts
// as a pause in the speed.
const PAUSE_MS = 1000;
// More than this per second, or 20 times the measured speed, at once is not
// network (files already here, a file counted whole).
const JUMP_BPS = 1.5e9;
const JUMP_FACTOR = 20;
const JUMP_MIN_BYTES = 1e6;
// Slower than this, no time left (it would say days).
const MIN_ETA_BPS = 1000;
const MAX_ETA_S = 24 * 3600;

const ROOT_ID = "ut99-prog";

let meter: Meter | null = null;
// The furthest stage of this run: the tracker never goes back.
let reached = 0;
let timer: number | null = null;

function speedText(bps: number): string {
  if (bps >= 1e9) return `${(bps / 1e9).toFixed(2)} GB/s`;
  if (bps >= 1e6) return `${(bps / 1e6).toFixed(bps >= 1e8 ? 0 : 1)} MB/s`;
  return `${Math.max(1, Math.round(bps / 1000))} KB/s`;
}

function etaText(seconds: number): string {
  if (seconds < 10) return "a few seconds left";
  if (seconds < 50) return `about ${Math.round(seconds / 10) * 10} seconds left`;
  const minutes = Math.max(1, Math.round(seconds / 60));
  if (minutes < 60) return `about ${minutes} min left`;
  const h = Math.floor(minutes / 60);
  const m = Math.round((minutes % 60) / 5) * 5;
  return m === 0 || m === 60 ? `about ${m === 60 ? h + 1 : h} h left` : `about ${h} h ${m} min left`;
}

// What the phase is: its label, its measure and its stage.
function operation(p: Ut99Progress | null): Operation {
  const bytes = (stage: number, label: string, network = false): Operation => ({ label, unit: "bytes", network, stage });
  const none = (stage: number, label: string): Operation => ({ label, unit: "none", network: false, stage });
  if (!p) return none(0, "Starting");
  switch (p.phase) {
    case "download_image":
      return bytes(0, "Downloading the game", true);
    case "verify_image":
      return bytes(0, "Checking the game download");
    case "download_patch":
      return bytes(0, "Downloading the patch", true);
    case "verify_patch":
      return bytes(0, "Checking the patch");
    case "download_preset":
      return bytes(0, "Downloading settings", true);
    case "verify_preset":
      return bytes(0, "Checking settings");
    case "copy_image":
      return bytes(1, "Copying the game files");
    case "unpack_patch":
      return bytes(1, "Unpacking the patch");
    case "decompress_maps":
      return { label: "Unpacking the maps", unit: "maps", network: false, stage: 1 };
    case "hash_files":
      return bytes(1, "Checking the new game files");
    case "preset":
      return none(1, "Writing settings");
    case "switch":
      return none(2, "Putting the game in place");
    case "runtime": {
      // Before the point of no return it prepares this PC for building the
      // game; after it, it is part of installing.
      const stage = p.cancellable ? 1 : 2;
      // Sent with no total once the download is done and the installer runs.
      return p.total > 0
        ? bytes(stage, "Downloading the Visual C++ runtime", true)
        : none(stage, "Installing the Visual C++ runtime… Windows will ask for permission once.");
    }
    case "runtime_files":
      return bytes(2, "Downloading the Visual C++ runtime files", true);
    case "content":
      return bytes(3, "Downloading PG maps and add-ons", true);
    default:
      return none(-1, "Working");
  }
}

function indeterminate(p: Ut99Progress | null, op: Operation): boolean {
  return !p || op.unit === "none" || p.total <= 0;
}

function percent(p: Ut99Progress): number {
  return Math.min(100, Math.max(0, Math.floor((p.done / p.total) * 100)));
}

function labelText(p: Ut99Progress | null, op: Operation): string {
  return indeterminate(p, op) && !/[….]$/.test(op.label) ? `${op.label}…` : op.label;
}

function amountText(p: Ut99Progress | null, op: Operation): string {
  if (!p || indeterminate(p, op)) return "";
  const done = Math.min(p.done, p.total);
  return op.unit === "maps" ? `${done} of ${p.total} maps` : `${size(done)} of ${size(p.total)}`;
}

function stepText(stage: number): string {
  return `Step ${stage + 1} of ${STAGES.length} · ${STAGES[stage]}`;
}

// ---- speed and time left ------------------------------------------------------

function newMeter(p: Ut99Progress, now: number): Meter {
  return {
    phase: p.phase,
    total: p.total,
    done: p.done,
    at: now,
    counted: 0,
    samples: [{ t: now, c: 0 }],
    since: now,
    movedAt: now,
    shownAt: 0,
    shownSpeed: null,
  };
}

// Bytes per second over the window, or null while it can't be trusted.
function measuredSpeed(m: Meter, now: number): number | null {
  if (now - m.movedAt > STALL_MS || now - m.since < WARMUP_MS || m.samples.length < 4) return null;
  const first = m.samples[0];
  const last = m.samples[m.samples.length - 1];
  // A pause shorter than a stall still slows the speed down.
  const end = now - last.t > PAUSE_MS ? now : last.t;
  const span = end - first.t;
  if (span < WARMUP_MS * 0.8) return null;
  const speed = ((last.c - first.c) * 1000) / span;
  return speed > 0 ? speed : null;
}

function feed(m: Meter, done: number, now: number): void {
  const delta = done - m.done;
  const dt = now - m.at;
  if (delta > 0) {
    if (now - m.movedAt > STALL_MS) {
      // Back after a stall: measure afresh from here.
      m.samples = [{ t: now, c: m.counted }];
      m.since = now;
      m.shownSpeed = null;
      m.shownAt = 0;
    } else {
      const known = measuredSpeed(m, now);
      const jump =
        delta >= JUMP_MIN_BYTES &&
        ((delta * 1000) / Math.max(dt, 1) > JUMP_BPS ||
          (known !== null && delta > (known * Math.max(dt, 200) * JUMP_FACTOR) / 1000));
      if (!jump) {
        m.counted += delta;
        m.samples.push({ t: now, c: m.counted });
      }
    }
    m.movedAt = now;
  }
  m.done = done;
  m.at = now;
  while (m.samples.length > 2 && m.samples[1].t <= now - WINDOW_MS) m.samples.shift();
}

// Keeps the meter in step with `p`: a new one for another download, another
// total or fewer bytes than before; none outside downloads.
function track(p: Ut99Progress, now: number): void {
  const op = operation(p);
  if (op.stage > reached) reached = op.stage;
  if (!op.network || p.total <= 0 || p.done >= p.total) {
    meter = null;
    return;
  }
  if (!meter || meter.phase !== p.phase || meter.total !== p.total || p.done < meter.done) {
    meter = newMeter(p, now);
    return;
  }
  feed(meter, p.done, now);
}

function rateText(now: number): string {
  const m = meter;
  if (!m || m.done >= m.total) return "";
  if (now - m.movedAt > STALL_MS) {
    // Between PG's files the next one is being put in place, not waited for.
    return m.phase === "content" ? "" : "Waiting for the server…";
  }
  if (now - m.shownAt >= REFRESH_MS) {
    const speed = measuredSpeed(m, now);
    m.shownSpeed = speed === null ? null : m.shownSpeed === null ? speed : m.shownSpeed * 0.5 + speed * 0.5;
    m.shownAt = now;
  }
  const speed = m.shownSpeed;
  if (speed === null) return "";
  const parts = [speedText(speed)];
  if (now - m.since >= ETA_MS && speed >= MIN_ETA_BPS) {
    const eta = (m.total - m.done) / speed;
    if (eta > 0 && eta <= MAX_ETA_S) parts.push(etaText(eta));
  }
  return parts.join(" · ");
}

// ---- markup ---------------------------------------------------------------

function stagesHtml(active: number): string {
  return STAGES.map((name, i) => {
    const state = i < active ? "done" : i === active ? "active" : "next";
    const sr = i < active ? "done" : i === active ? "in progress" : "to do";
    return `<li class="is-${state}"${i === active ? ' aria-current="step"' : ""}><span class="ut99-prog-dot" aria-hidden="true">${
      i + 1
    }</span><span class="ut99-prog-name">${escape(name)}</span><span class="ut99-prog-sr"> (${sr})</span></li>`;
  }).join("");
}

function currentStage(p: Ut99Progress | null): number {
  return Math.max(reached, operation(p).stage, 0);
}

function barAttrs(p: Ut99Progress | null, op: Operation, label: string): string {
  if (!p || indeterminate(p, op)) return `aria-label="${escape(label)}" aria-busy="true"`;
  const pct = percent(p);
  return `aria-label="${escape(op.label)}" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${pct}"`;
}

/** The progress markup for the install card; `compact` leaves out the
 * stages (an Update that only puts back files, a Repair). */
export function progressHtml(p: Ut99Progress | null, compact: boolean): string {
  const op = operation(p);
  const label = labelText(p, op);
  const busy = indeterminate(p, op);
  const pct = p && !busy ? percent(p) : 0;
  const stage = currentStage(p);
  const stages = compact
    ? ""
    : `<ol id="ut99-prog-stages" class="ut99-prog-stages" data-stage="${stage}" aria-label="Install steps">${stagesHtml(
        stage,
      )}</ol>
      <div id="ut99-prog-step" class="ut99-prog-step" aria-live="polite">${escape(stepText(stage))}</div>`;
  return `<div id="${ROOT_ID}" class="ut99-prog${compact ? " is-compact" : ""}">
      ${stages}
      <div class="ut99-prog-head">
        <span id="ut99-prog-label" class="ut99-prog-label">${escape(label)}</span>
        <span id="ut99-prog-pct" class="ut99-prog-pct">${busy ? "" : `${pct}%`}</span>
      </div>
      <div id="ut99-prog-bar" class="ut99-prog-bar${busy ? " is-indeterminate" : ""}" role="progressbar" ${barAttrs(
        p,
        op,
        label,
      )}><div id="ut99-prog-fill" class="ut99-prog-fill"${busy ? "" : ` style="width:${pct}%"`}></div></div>
      <div class="ut99-prog-meta">
        <span id="ut99-prog-amount">${escape(amountText(p, op))}</span>
        <span id="ut99-prog-rate" class="ut99-prog-rate">${escape(rateText(performance.now()))}</span>
      </div>
    </div>`;
}

function setText(id: string, text: string): void {
  const el = document.getElementById(id);
  if (el && el.textContent !== text) el.textContent = text;
}

function paint(p: Ut99Progress, now: number): void {
  const op = operation(p);
  const label = labelText(p, op);
  const busy = indeterminate(p, op);
  const stages = document.getElementById("ut99-prog-stages");
  if (stages) {
    const stage = currentStage(p);
    if (stages.dataset.stage !== String(stage)) {
      stages.dataset.stage = String(stage);
      stages.innerHTML = stagesHtml(stage);
      setText("ut99-prog-step", stepText(stage));
    }
  }
  setText("ut99-prog-label", label);
  setText("ut99-prog-pct", busy ? "" : `${percent(p)}%`);
  const bar = document.getElementById("ut99-prog-bar");
  const fill = document.getElementById("ut99-prog-fill");
  if (bar && fill) {
    bar.classList.toggle("is-indeterminate", busy);
    if (busy) {
      fill.style.width = "";
      bar.removeAttribute("aria-valuemin");
      bar.removeAttribute("aria-valuemax");
      bar.removeAttribute("aria-valuenow");
      bar.setAttribute("aria-busy", "true");
      bar.setAttribute("aria-label", label);
    } else {
      const pct = percent(p);
      fill.style.width = `${pct}%`;
      bar.removeAttribute("aria-busy");
      bar.setAttribute("aria-label", op.label);
      bar.setAttribute("aria-valuemin", "0");
      bar.setAttribute("aria-valuemax", "100");
      bar.setAttribute("aria-valuenow", String(pct));
    }
  }
  setText("ut99-prog-amount", amountText(p, op));
  setText("ut99-prog-rate", rateText(now));
}

// ---- the once-a-second refresh (stalls, the speed while reports pause) -------

function stopTimer(): void {
  if (timer !== null) {
    window.clearInterval(timer);
    timer = null;
  }
}

function tick(): void {
  if (!meter || !document.getElementById(ROOT_ID)) {
    stopTimer();
    return;
  }
  setText("ut99-prog-rate", rateText(performance.now()));
}

/** Takes one `ut99-progress` report: measures it and updates the progress
 * on screen in place when it is there. */
export function updateProgress(p: Ut99Progress): void {
  const now = performance.now();
  track(p, now);
  if (!document.getElementById(ROOT_ID)) {
    stopTimer();
    return;
  }
  paint(p, now);
  if (meter && timer === null) timer = window.setInterval(tick, REFRESH_MS);
  else if (!meter) stopTimer();
}

/** Forgets the run: call whenever the progress is cleared (an operation
 * starts or ends). */
export function resetProgress(): void {
  stopTimer();
  meter = null;
  reached = 0;
}
