// ---- UT99 tab: settings from another UT99 ---------------------------------
//
// "Transfer settings", a full-width card under "Game settings" in the
// installed view, in two equal columns: Import settings (From UT99 folder…,
// From ZIP file…) and Export settings (Export to ZIP…). The player picks
// their other UT99 folder, or a .zip file made with Export to ZIP (the
// backend checks it and unpacks it into a folder of the launcher's own, then
// reads that folder the same way); the backend (src-tauri ut99::import)
// reads its settings files, which it never changes, and answers with a
// grouped list: this install's value next to the old one, with a box per
// group and per row. While the list is read and shown, the card is the
// tab's only content (ut99-import.css hides the rest while #ut99-import has
// .ut99-import-open): Back to UT99, Cancel and Escape leave it, focus goes
// back to what opened it. Above the list, a search (names and keys), a Show
// filter (All, Selected, Not selected) and Collapse all only change what is
// in view, never what is ticked or counted. Import sends exactly the ticked
// rows as they were shown; the backend refuses when anything changed since,
// and backs the settings files up before it changes the first one (or asks
// first, when the player keeps no backups). Export to ZIP saves this
// install's settings files, without saved passwords, and the crosshair and
// hit sound files they name into one .zip. Also reached from the message
// after a first install and from the old-ini note.

import { open, save } from "@tauri-apps/plugin-dialog";
import { icon } from "./ut99-icons";

import {
  afterValue,
  answer,
  answersFor,
  applyRequest,
  chooseRequest,
  carryChoices,
  filtering,
  groupBox,
  groupView,
  rowEntries,
  setGroup,
  settingsTotal,
  viewOf,
  viewStale,
  type FindGroup,
  type Show,
} from "./ut99-import-pick";
import { askStep } from "./ut99-ask";
import { backupDate, notesHtml, stepUt99Backup } from "./ut99-backups";
import { invoke } from "./ut99-log";
import { backsUpAutomatically, importBackHtml, importDoneHtml, withBackup, type Ut99Pruned } from "./ut99-wire";
import { clearResult, resultHtml, resultOf, showResult, startUt99Action } from "./ut99-result";
import { refreshUt99Mouse } from "./ut99-sens";
import "./ut99-import.css";

// Mirrors ncp_host::ut99::import::plan::Entry.
interface Entry {
  file: string;
  section: string;
  key: string;
  now: string | null;
  // The value in the old folder's file; null when it has none there (a value
  // the import works out, or a picture setting of another renderer).
  old: string | null;
  // What the import writes.
  yours: string;
}

// Mirrors ncp_host::ut99::import::plan::Row.
interface Row {
  id: string;
  group: string;
  label: string;
  unit: boolean;
  entries: Entry[];
  ticked: boolean;
  note: string | null;
  packs: { folder: string; name: string; bytes: number }[];
  // Entries that keep this install's value, each with why.
  left_out: string[];
  // Lines under the row: for the picture rows, each renderer that can't
  // draw it exactly.
  lines: string[];
  // Asked before the row is imported (mirrors plan::Question); Yes writes
  // `entries`, No writes `no`.
  question: { text: string; no_label: string | null; no: Entry[]; no_line: string; key: string } | null;
}

// Mirrors ncp_host::ut99::import::plan::Preview.
interface Preview {
  source: string;
  found: string[];
  unread: string[];
  digest: string;
  groups: { group: string; label: string; rows: Row[]; notes: string[] }[];
  kept: string[];
  demos: boolean;
}

// The part of the tab's status Import returns, handed to the tab whole.
type ImportStatus = unknown;

interface Done<S> extends Ut99Pruned {
  // null: the import is done, but the tab's status couldn't be read after
  // it; `status_warning` says so, and the tab reads it again.
  status: S | null;
  status_warning: string | null;
  // The backup taken first and when it was made; null when none was asked
  // for.
  backup: string | null;
  backup_at: string | null;
  settings: number;
  // What an answer did and what was left out.
  lines: string[];
}

// What the tab gives the card: `changed` gets the tab's status after an
// Import; `newestBackup` is the newest backup's folder name as the tab last
// read it, `readBackups` reads the list again and answers the same
// (undefined when it can't be read).
export interface ImportHooks {
  changed: (status: unknown) => void;
  newestBackup: () => string | null;
  backupsKept: () => number | undefined;
  readBackups: () => Promise<string | null | undefined>;
}

// Mirrors src-tauri ut99::import::Ut99Exported.
interface Exported {
  name: string;
  packs: number;
  // Packs left out because they are larger than the import copies.
  left_out: string[];
  // Key binds left out because they may hold a password.
  binds: number;
}

// Mirrors src-tauri ut99::import::Ut99Unpacked.
interface Unpacked {
  id: number;
  name: string;
}

// Mirrors src-tauri ut99::import::Ut99ImportList: every action on the list
// sends its id back.
interface ImportList {
  id: number;
  preview: Preview;
}

// Mirrors ncp_host::ut99::import::apply::ChoiceView: what the ticked rows
// and the answers write, worked out by the backend with Import's own rule.
interface Choice {
  rows: { id: string; entries: Entry[]; packs: Row["packs"] }[];
  settings: number;
}

// Import's refusal (mirrors src-tauri ut99::import::Ut99ImportRefusal): the
// sentence and what kind of refusal it is. `changed`: the list changed since
// it was shown and is read again.
interface Refusal {
  kind: "changed" | "unanswered" | "other";
  message: string;
  // What Import did before it stopped; null when the failure says nothing
  // about it (not a refusal from Import).
  done: { notes: string[]; written: string[] } | null;
}

// A refusal from Import, or any other failure as one of kind `other`.
function refusal(err: unknown): Refusal {
  if (typeof err === "object" && err !== null && "kind" in err && "message" in err) {
    const r = err as { kind: Refusal["kind"]; message: unknown; notes?: string[]; written?: unknown };
    return {
      kind: r.kind,
      message: String(r.message),
      done: Array.isArray(r.written) ? { notes: r.notes ?? [], written: r.written as string[] } : null,
    };
  }
  return { kind: "other", message: String(err), done: null };
}

// Under the reason when the list was read again and some ticks went back
// to how the list starts them.
const RESET_LINE = "Some items changed, so their ticks were reset. Check the list before you click Import again.";

// When the tab's status couldn't be read again after an import.
const STATUS_UNREAD =
  "The launcher couldn't read your settings files afterwards. To read them again, click UT99 in the launcher's menu.";

const imp = {
  // A list is being read.
  scanning: false,
  // The folder or file being read, as the player picked it.
  reading: "",
  // An Import or Undo from this window is running.
  busy: false,
  // Export settings is running.
  exporting: false,
  // The folder the shown list was read from, as the player picked it, or
  // the folder an export file was unpacked into.
  path: null as string | null,
  // The export file's name when the shown list came from one.
  zip: null as string | null,
  preview: null as Preview | null,
  // The id of the list shown, and of the export file it was read from.
  list: null as number | null,
  unpacked: null as number | null,
  // An export file unpacked whose list is still being read.
  pending: null as number | null,
  // What the ticked rows write now (null until the backend answered).
  choice: null as Choice | null,
  // A tick or answer changed and the backend has not answered for it yet:
  // the counts shown are the earlier ones, so Import waits.
  choosing: false,
  // Ids of the ticked rows.
  ticked: new Set<string>(),
  // The answers to the rows' questions, by row id: true for Yes.
  answers: new Map<string, boolean>(),
  // Groups whose rows are shown.
  open: new Set<string>(),
  // The search, the Show filter, and the ids of the rows they left in view
  // when last applied (null: every row is shown). Ticking a box keeps the
  // rows in view as they are; see viewOf.
  query: "",
  show: "all" as Show,
  view: null as Set<string> | null,
  keptOpen: false,
  // The tab disables its controls (an install or another change runs).
  tabBusy: false,
  // The Renderer list's choices, to name the renderer row's values as it does.
  renderers: [] as { id: string; label: string }[],
  // What had the focus when the list was asked for, and how far the tab was
  // scrolled: both come back when the list is left without a result.
  opener: null as HTMLElement | null,
  scrolledTo: 0,
};

let wired = false;
let hooks: ImportHooks = {
  changed: () => {},
  newestBackup: () => null,
  backupsKept: () => undefined,
  readBackups: () => Promise.resolve(undefined),
};
// Bumped by every read and by leaving the list: a read that answers after
// either is dropped.
let readSeq = 0;
// The card was last drawn as the tab's only content.
let drawnOpen = false;

function escape(value: string): string {
  return value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

function list(names: string[]): string {
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

function rows(p: Preview): Row[] {
  return p.groups.flatMap((g) => g.rows);
}

function shown(value: string | null, bind: boolean): string {
  if (value === null) return `<span class="src">not set</span>`;
  if (value === "") return `<span class="src">${bind ? "unbound" : "empty"}</span>`;
  return `<code>${escape(value)}</code>`;
}

// "sensitivity 6 → 1.36, field of view 106 → 101" for the mouse group.
function mouseSummary(group: Row[]): string {
  const entries = group.flatMap((r) => r.entries);
  const pick = (key: string) => entries.find((e) => e.key === key);
  const num = (v: string | null) => (v === null ? "?" : String(Number.parseFloat(v)));
  const parts: string[] = [];
  const sens = pick("MouseSensitivity");
  if (sens) parts.push(`sensitivity ${escape(num(sens.now))} → ${escape(num(sens.yours))}`);
  const fov = pick("DefaultFOV") ?? pick("DesiredFOV");
  if (fov) parts.push(`field of view ${escape(num(fov.now))} → ${escape(num(fov.yours))}`);
  return parts.length ? parts.join(", ") : settings(entries.length);
}

// The renderer row (mirrors look::RENDERER): its values are named as the
// Renderer list names them; a value the list doesn't offer shows as it is.
const RENDERER_ROW = "look:renderer";

function rendererName(value: string): string {
  const id = value.trim().toLowerCase();
  return imp.renderers.find((r) => r.id.toLowerCase() === id)?.label ?? value;
}

// What a player calls the section a picture setting is in: the renderer, or
// the game itself for the brightness slider.
const SECTION_NAMES: Record<string, string> = {
  "d3d11drv.d3d11renderdevice": "Direct3D 11",
  "vulkandrv.vulkanrenderdevice": "Vulkan",
  "icbindx11drv.icbindx11renderdevice": "ICBIND",
  "opengldrv.openglrenderdevice": "OpenGL",
  "xopengldrv.xopenglrenderdevice": "XOpenGL",
  "d3d9drv.d3d9renderdevice": "Direct3D 9",
  "windrv.windowsclient": "Game on Windows",
  "sdldrv.sdlclient": "Game on Linux",
};

const CLIENT_SECTIONS = ["windrv.windowsclient", "sdldrv.sdlclient"];

// The game's brightness slider is written into both client sections with
// the same value; the list shows it once, from the client of the system
// the launcher runs on.
const OWN_CLIENT = navigator.userAgent.includes("Windows") ? "windrv.windowsclient" : "sdldrv.sdlclient";

// The sub-rows a row shows: what it writes with the answer given to its
// question; the picture rows show the game's brightness once.
function shownEntries(r: Row): Entry[] {
  if (r.group !== "picture") return rowEntries(r, imp.answers);
  const clients = r.entries.filter((e) => CLIENT_SECTIONS.includes(e.section.toLowerCase()));
  const keep = clients.find((e) => e.section.toLowerCase() === OWN_CLIENT) ?? clients[0];
  return r.entries.filter((e) => !clients.includes(e) || e === keep);
}

// What the row writes with the ticks and answers as they are: null when it
// writes nothing (unticked, or left out by the crosshair question).
function chosen(r: Row): Choice["rows"][number] | null {
  return imp.choice?.rows.find((c) => c.id === r.id) ?? null;
}

// Ask the backend what the ticked rows and answers write; the list is drawn
// again with it. An answer for an older list or older ticks is dropped.
let choiceSeq = 0;
async function refreshChoice(): Promise<void> {
  const p = imp.preview;
  if (!p || imp.list === null) return;
  const seq = ++choiceSeq;
  imp.choosing = true;
  redraw();
  try {
    const c = await invoke<Choice>("ut99_import_choose", chooseRequest(imp.list, p.groups, imp.ticked, imp.answers));
    if (seq === choiceSeq) imp.choice = c;
  } catch (err) {
    // A refusal is never shown as "nothing to import": it is said (and
    // logged by invoke).
    if (seq === choiceSeq) {
      imp.choice = null;
      showResult("import", `<span class="warn">${escape(refusal(err).message)}</span>`);
    }
  }
  if (seq === choiceSeq) {
    imp.choosing = false;
    redraw();
  }
}

// A sub-row's name: a picture setting names its renderer ("XOpenGL:
// GammaMultiplier"), the game's brightness is "Brightness"; other keys
// name their renderer only when the row has that key more than once.
function subName(r: Row, e: Entry): string {
  const section = e.section.toLowerCase();
  if (CLIENT_SECTIONS.includes(section) && r.group === "picture") return e.key;
  const where = SECTION_NAMES[section];
  const repeats = r.entries.filter((x) => x.key === e.key).length > 1;
  return where && (r.group === "picture" || repeats) ? `${where}: ${e.key}` : e.key;
}

// The old folder's value: an empty cell when it has none.
function oldCell(e: Entry | undefined, bind: boolean): string {
  return e?.old == null ? "<span></span>" : `<span>${shown(e.old, bind)}</span>`;
}

// The list (or its reading) is the tab's only content.
function isOpen(): boolean {
  return imp.preview !== null || imp.scanning;
}

function settings(n: number): string {
  return `${n} setting${n === 1 ? "" : "s"}`;
}

// A row of the list is an "item" (one box), which can hold several
// settings: the counts name each for what it counts.
function items(n: number): string {
  return `${n} item${n === 1 ? "" : "s"}`;
}

// The list as the search sees it: each row under its group's name, its own
// and the names of the renderers its settings are in, with the keys of what
// it writes on Yes and on No.
function findGroups(p: Preview): FindGroup[] {
  return p.groups.map((g) => ({
    group: g.group,
    rows: g.rows.map((r) => {
      const entries = [...r.entries, ...(r.question?.no ?? [])];
      const where = entries.map((e) => SECTION_NAMES[e.section.toLowerCase()]).filter((n): n is string => n !== undefined);
      return { id: r.id, names: [g.label, r.label, ...where], keys: entries.map((e) => e.key) };
    }),
  }));
}

// The search or the Show filter changed: the rows in view are taken again
// with the ticks as they are, and every group with a row in view opens so
// its rows are seen. Ticks, answers and counts stay as they are.
function applyView(): void {
  const p = imp.preview;
  if (!p || !filtering(imp.query, imp.show)) {
    imp.view = null;
    return;
  }
  const view = viewOf(findGroups(p), imp.query, imp.show, imp.ticked);
  imp.view = view;
  for (const g of p.groups) if (g.rows.some((r) => view.has(r.id))) imp.open.add(g.group);
}

// The groups with a row in view.
function shownGroups(p: Preview): Preview["groups"] {
  const view = imp.view;
  return view === null ? p.groups : p.groups.filter((g) => g.rows.some((r) => view.has(r.id)));
}

// The "After import" value: what the import writes at that setting with the
// ticks and answers as they are (the last row written that writes it, as
// Import does), marked when it differs from this install's; this install's
// value, dimmed, where no row written writes it.
function afterCell(e: Entry | undefined, bind: boolean): string {
  const value = e ? afterValue(imp.choice?.rows ?? null, e) : null;
  if (value === null) return `<span class="ut99-import-after ut99-import-same">${shown(e?.now ?? null, bind)}</span>`;
  const changed = (e?.now ?? null) !== value;
  return `<span class="ut99-import-after${changed ? " ut99-import-changed" : ""}">${shown(value, bind)}</span>`;
}

// A row's question, with Yes and No; neither is chosen to start with.
// Without a No (PG's crosshair can't be selected here), Yes is a box to tick
// and the line under it says what happens when it isn't. While the row isn't
// ticked its choices are off and it has no answer: neither crosshair changes.
function questionHtml(r: Row, disabled: string): string {
  const q = r.question;
  if (!q) return "";
  const answer = imp.answers.get(r.id);
  const name = `ut99-import-q-${escape(r.id)}`;
  const choice = (type: string, yes: boolean, label: string): string =>
    `<label class="ut99-import-choice"><input type="${type}" name="${name}" data-ut99-import-answer="${escape(r.id)}" value="${
      yes ? "yes" : "no"
    }"${answer === yes ? " checked" : ""}${disabled} />${escape(label)}</label>`;
  const choices =
    q.no_label === null
      ? choice("checkbox", true, "Yes")
      : `${choice("radio", true, "Yes")}${choice("radio", false, q.no_label)}`;
  const hint = q.no_label === null ? `<div class="src ut99-import-if-not">${escape(q.no_line)}</div>` : "";
  return `<div class="ut99-import-question" role="${q.no_label === null ? "group" : "radiogroup"}" aria-labelledby="${name}-text">
    <div class="ut99-import-ask" id="${name}-text">${escape(q.text)}</div>
    <div class="ut99-import-choices">${choices}</div>${hint}</div>`;
}

// The four column names, as the head of a group and of each row that lists
// several settings (a long row scrolls the group's own head out of view).
function headCells(): string {
  return `<span>Setting</span><span>This install</span><span>${
    imp.zip ? "File you picked" : "Folder you picked"
  }</span><span>After import</span>`;
}

function rowHtml(r: Row, disabled: string): string {
  const bind = r.group === "key_binds";
  const on = imp.ticked.has(r.id);
  // What the row writes now; No writes the question's own settings,
  // without the row's packs.
  const now = chosen(r);
  const no = r.question !== null && imp.answers.get(r.id) === false;
  const box = `<input type="checkbox" data-ut99-import-row="${escape(r.id)}"${on ? " checked" : ""}${disabled} />`;
  const packs =
    now && now.packs.length
      ? `<div class="src">Also copied: ${now.packs
          .map((p) => `${escape(p.name)} (${Math.max(1, Math.round(p.bytes / 1024))} KB) from your ${escape(p.folder)} folder`)
          .join(", ")}.</div>`
      : "";
  // The row's note, its question, then each of its settings that is
  // skipped, with why.
  const note =
    (r.note ? `<div class="warn">${escape(r.note)}</div>` : "") +
    questionHtml(r, on ? disabled : " disabled") +
    (no ? "" : r.left_out.map((n) => `<div class="ut99-import-skip">${escape(n)}</div>`).join("")) +
    r.lines.map((l) => `<div class="src">${escape(l)}</div>`).join("");
  const cls = `ut99-import-row${r.unit ? " ut99-import-unit" : ""}${on ? "" : " ut99-import-off"}`;
  // A ticked row the crosshair question leaves out says so: only a row the
  // answer for the ticks as they are does not write, in a list that asks.
  // With the question's own row unticked there is nothing to answer: it
  // names the row to tick.
  const asked = imp.preview ? rows(imp.preview).find((x) => x.question !== null) : undefined;
  const settled = imp.choice !== null && !imp.choosing;
  const held =
    on && !now && r.question === null && settled && asked
      ? `<div class="ut99-import-skip">${
          imp.answers.size && [...imp.answers.values()].includes(false)
            ? "Not imported: you chose PG's crosshair."
            : asked && !imp.ticked.has(asked.id)
              ? `Not imported: tick ${escape(asked.label)} and answer Yes to import it.`
              : "Not imported unless you answer Yes to the crosshair question."
        }</div>`
      : "";
  if (r.id === RENDERER_ROW) {
    const e = r.entries[0];
    const name = (v: string | null | undefined) => shown(v == null ? null : rendererName(v), false);
    const after = now ? `<span class="ut99-import-after ut99-import-changed">${name(e?.yours)}</span>` : `<span class="ut99-import-after ut99-import-same">${name(e?.now)}</span>`;
    return `<li class="${cls}"><label>${box}<span class="ut99-import-key">${escape(r.label)}</span></label>
      <span>${name(e?.now)}</span><span>${name(e?.old)}</span>${after}${note}${held}</li>`;
  }
  if (!r.unit) {
    const e = r.entries[0];
    return `<li class="${cls}"><label>${box}<span class="ut99-import-key">${escape(r.label)}</span></label>
      <span>${shown(e?.now ?? null, bind)}</span>${oldCell(e, bind)}${afterCell(e, bind)}${note}${held}${packs}</li>`;
  }
  const subs = shownEntries(r);
  const inner = subs
    .map((e) => {
      const b = e.section === "Engine.Input";
      return `<div class="ut99-import-sub"><span>${escape(subName(r, e))}</span><span>${shown(e.now, b)}</span>
        ${oldCell(e, b)}${afterCell(e, b)}</div>`;
    })
    .join("");
  return `<li class="${cls}"><label>${box}<span class="ut99-import-key">${escape(r.label)}</span></label>
    <span class="src">${settings(subs.length)}, imported together</span>${note}${held}${packs}<div class="ut99-import-subs"><div class="ut99-import-sub ut99-import-subhead src" aria-hidden="true">${headCells()}</div>${inner}</div></li>`;
}

// A group: its box ticks or clears every row of the group, the ones the
// search or the Show filter hides too (its header says how many are
// hidden); the rest of its header shows or hides the rows, whatever the box
// says. A group with no row in view isn't drawn.
function groupHtml(g: Preview["groups"][number], dis: string): string {
  const ids = g.rows.map((r) => r.id);
  const box = groupBox(ids, imp.ticked);
  const seen = groupView(ids, imp.view, imp.ticked);
  if (seen.shown === 0) return "";
  const view = imp.view;
  const inView = view === null ? g.rows : g.rows.filter((r) => view.has(r.id));
  // A group with some rows ticked sends those rows: its box shows that
  // (drawn mixed by markMixed), with the count beside it.
  const mark = box.state === "all" ? " checked" : box.state === "some" ? ` data-ut99-import-mixed aria-checked="mixed"` : "";
  const boxSays = `Select or clear all ${items(box.total)} in ${g.label}${seen.hidden ? ", including the ones not shown" : ""}`;
  const check = `<input type="checkbox" data-ut99-import-group="${escape(g.group)}" aria-label="${escape(boxSays)}" title="${escape(boxSays)}"${mark}${dis} />`;
  const writes = g.rows.reduce((n, r) => n + (chosen(r)?.entries.length ?? 0), 0);
  const summary = g.group === "mouse" ? mouseSummary(g.rows) : writes === 0 ? "no settings to import" : `${settings(writes)} to import`;
  const isOpen = imp.open.has(g.group);
  const id = `ut99-import-g-${escape(g.group)}`;
  const body = isOpen
    ? `<div id="${id}"><div class="ut99-import-head src">${headCells()}</div>
       <ul>${inView.map((r) => rowHtml(r, dis)).join("")}</ul></div>`
    : "";
  // Rows out of view still count and are still sent: said under the header.
  const hidden = seen.hidden
    ? `<div class="src ut99-import-hidden">${seen.hidden} of its ${items(box.total)} ${seen.hidden === 1 ? "is" : "are"} not shown${
        seen.hiddenTicked ? ` (${seen.hiddenTicked} still selected)` : ""
      }. The group's box selects or clears all of them.</div>`
    : "";
  const notes = g.notes.map((n) => `<div class="src">${escape(n)}</div>`).join("");
  return `<section class="ut99-import-group">
    <div class="ut99-import-ghead">${check}
      <button type="button" class="ut99-import-gtoggle" data-ut99-import="toggle" data-group="${escape(g.group)}" aria-expanded="${isOpen}"${
        isOpen ? ` aria-controls="${id}"` : ""
      }>
        <span class="ut99-import-chev" aria-hidden="true"></span><strong>${escape(g.label)}</strong>
        <span class="src">${summary}</span>
        <span class="ut99-import-count ut99-import-${box.state}">${box.on} of ${items(box.total)} selected</span></button></div>
    ${hidden}${notes}${body}</section>`;
}

// Above the groups: the search, the Show filter and Collapse all. They
// change what is in view only. Under them, how many items are in view and,
// when ticking has made the rows in view differ from what the filter would
// pick now, a way to take the view again (the rows stay put until then, so
// a row just ticked doesn't vanish from under the pointer or the focus).
function toolsHtml(p: Preview): string {
  const showBtn = (show: Show, label: string) =>
    `<button type="button" class="ut99-import-seg" data-ut99-import="show" data-show="${show}" aria-pressed="${imp.show === show}">${label}</button>`;
  const anyOpen = shownGroups(p).some((g) => imp.open.has(g.group));
  const view = imp.view;
  const status = view === null ? "" : `Showing ${view.size} of ${items(rows(p).length)}.`;
  const stale =
    view !== null && viewStale(view, findGroups(p), imp.query, imp.show, imp.ticked)
      ? `<span class="src">Rows stay in place while you tick them.</span><button type="button" class="link-btn" data-ut99-import="refreshview">Refresh the view</button>`
      : "";
  return `<div class="ut99-import-tools">
      <input type="search" id="ut99-import-search" class="ut99-import-search" placeholder="Search names and keys" aria-label="Search settings by name or key" autocomplete="off" spellcheck="false" value="${escape(imp.query)}" />
      <div class="ut99-import-segs" role="group" aria-label="Show">${showBtn("all", "All")}${showBtn("selected", "Selected")}${showBtn("unselected", "Not selected")}</div>
      <button type="button" class="link-btn ut99-import-collapse" data-ut99-import="collapse">${anyOpen ? "Collapse all" : "Expand all"}</button>
    </div>
    <div class="ut99-row ut99-import-viewline"><span class="src" role="status">${status}</span>${stale}</div>`;
}

// The top of the list and of its reading: the way back, and the title the
// focus goes to.
function topHtml(): string {
  return `<div class="ut99-import-top"><button type="button" class="link-btn" data-ut99-import="back"${
    imp.busy ? " disabled" : ""
  }>← Back to UT99</button></div>
    <h3 id="ut99-import-title" tabindex="-1">Import settings</h3>`;
}

function readingHtml(): string {
  return `${topHtml()}<div class="src">Reading your settings from <code>${escape(imp.reading)}</code>…</div>`;
}

function msgHtml(): string {
  return resultHtml("import");
}

function previewHtml(p: Preview): string {
  const dis = imp.busy || imp.tabBusy ? " disabled" : "";
  const what = imp.zip ? "file" : "folder";
  const found = p.found.length
    ? `Found ${list(p.found)}. That ${what} won't be changed.`
    : `That ${what} won't be changed.`;
  const change = imp.zip
    ? `<button type="button" class="link-btn" data-ut99-import="pickzip"${dis}>Change file…</button>`
    : `<button type="button" class="link-btn" data-ut99-import="pick"${dis}>Change folder…</button>`;
  const from = `<div class="ut99-row ut99-import-from"><span class="src">From</span><code>${escape(p.source)}</code>
      ${change}</div>
    <div class="src">${found}</div>`;
  const unread = p.unread.map((u) => `<div class="warn">${escape(u)}</div>`).join("");
  // "Already match" is only true when every file was read and nothing was
  // held back; otherwise the list is empty for another reason, named below.
  const nothingText =
    p.unread.length === 0 && p.kept.length === 0
      ? `The settings in the ${what} you picked already match this install. Nothing to import.`
      : `There are no settings to import from the ${what} you picked.`;
  const nothing = p.groups.length === 0 ? `<div class="${p.unread.length ? "warn" : "ok"}">${nothingText}</div>` : "";
  const groups = p.groups.map((g) => groupHtml(g, dis)).join("");
  // The search and the filter left nothing in view.
  const noMatch =
    imp.view !== null && imp.view.size === 0
      ? `<div class="src ut99-import-nomatch">No items match. Ticks and counts are unchanged. <button type="button" class="link-btn" data-ut99-import="clearfilter">Show all items</button></div>`
      : "";
  const tools = p.groups.length ? toolsHtml(p) : "";
  // Crosshair and hit sound files in the list are loaded by the game.
  const trust = rows(p).some((r) => r.packs.length > 0) ? `<div class="ut99-import-trust" role="note">${TRUST}</div>` : "";
  const kept = p.kept.length
    ? `<div class="ut99-import-kept"><div class="ut99-row"><strong>Kept as it is: ${settings(p.kept.length)}</strong>
        <button type="button" class="link-btn" data-ut99-import="kept" aria-expanded="${imp.keptOpen}">${
          imp.keptOpen ? "Hide reasons" : "Show reasons"
        }</button></div>
        ${imp.keptOpen ? `<ul class="ut99-import-keptlist">${p.kept.map((k) => `<li>${escape(k)}</li>`).join("")}</ul>` : ""}</div>`
    : "";
  const demos = p.demos
    ? `<div class="ut99-row ut99-import-demos"><span class="src">Your demos and screenshots stay in the folder you picked.</span>
        <button type="button" class="link-btn" data-ut99-import="source">Open the folder</button></div>`
    : "";
  const total = settingsTotal(p.groups, imp.answers);
  const all = rows(p);
  const on = all.filter((r) => imp.ticked.has(r.id)).length;
  const n = imp.choice?.settings ?? 0;
  // With backups kept, Import backs up first without asking; with none, it
  // asks (askStep), so the line only says what will happen.
  const backupLine = backsUpAutomatically(hooks.backupsKept())
    ? "Your settings are backed up first, so you can undo the import."
    : "Import will ask whether to back up your settings first. Without a backup, the import can't be undone.";
  const footer = p.groups.length
    ? `<div class="ut99-import-footrow">
        <div><strong class="ut99-import-total">${
          // The count is of the choice before, while the one for the ticks and answers as they are is asked for.
          imp.choosing ? "Updating the list…" : `${n} of ${settings(total)} selected`
        }</strong> <span class="src ut99-import-items">in ${on} of ${items(all.length)}</span>
          <div class="src">${backupLine}</div></div>
        <div class="ut99-row ut99-import-footbtns">
          <button type="button" class="link-btn" data-ut99-import="cancel"${imp.busy ? " disabled" : ""}>Cancel</button>
          <button type="button" class="ut99-primary" data-ut99-import="apply"${n === 0 || dis || imp.choosing ? " disabled" : ""}>${
            imp.busy ? "Importing…" : imp.choosing ? "Updating the list…" : `Import ${settings(n)}`
          }</button></div></div>`
    : `<div class="ut99-import-footrow"><span></span><div class="ut99-row ut99-import-footbtns">
        <button type="button" class="ut99-secondary" data-ut99-import="cancel">Back to UT99</button></div></div>`;
  return `${topHtml()}${from}${trust}${unread}${nothing}${tools}<div class="ut99-import-groups"${imp.choosing ? ` aria-busy="true"` : ""}>${groups}${noMatch}</div>${kept}${demos}
    <div class="ut99-import-footer">${msgHtml()}${footer}</div>`;
}

// Said wherever the player picks what to import from, and above a list that
// copies such files: a folder or a file can carry crosshair and hit sound
// files, which the game loads.
const TRUST =
  "Only import from sources you trust. UT99 loads imported crosshair and hit sound files.";

// The card when no list is open, in two equal columns: Import settings and
// Export settings. Only states what each is for; what an Import or an export
// did is that click's result (the store), never this.
function idleHtml(): string {
  const dis = imp.busy || imp.tabBusy || imp.scanning ? " disabled" : "";
  return `<h3 class="ut99-import-h">Transfer settings</h3>
    <div class="ut99-import-transfer">
      <section class="ut99-import-col" aria-labelledby="ut99-import-in">
        <h4 id="ut99-import-in">Import settings</h4>
        <div class="src">Review binds, mouse, HUD and IG+ settings before importing. Choose the folder containing System or a launcher ZIP.</div>
        <div class="src">Your original files stay unchanged.</div>
        <div class="ut99-row ut99-import-btns">
          <button type="button" class="ut99-secondary" data-ut99-import="pick"${dis}>${icon("folder")}From UT99 folder…</button>
          <button type="button" class="ut99-secondary" data-ut99-import="pickzip"${dis}>${icon("zip")}From ZIP file…</button>
        </div>
      </section>
      <section class="ut99-import-col" aria-labelledby="ut99-import-out">
        <h4 id="ut99-import-out">Export settings</h4>
        <div class="src">Save your settings, crosshairs and hit sounds in one ZIP file for another PC.</div>
        <div class="src ut99-import-nopw">Saved passwords and binds that might contain one are excluded.</div>
        <div class="ut99-row ut99-import-btns">
          <button type="button" class="ut99-secondary" data-ut99-import="export"${dis}>${icon("export")}${imp.exporting ? "Exporting…" : "Export to ZIP…"}</button>
        </div>
      </section>
    </div>
    <div class="ut99-import-trust" role="note">${TRUST}</div>${msgHtml()}`;
}

function inner(): string {
  if (imp.scanning) return `${readingHtml()}${msgHtml()}`;
  if (imp.preview) return previewHtml(imp.preview);
  return idleHtml();
}

// The card, inside a holder that is drawn again in place. `disabled` while
// another change or an install runs.
export function importHtml(disabled: boolean, renderers: { id: string; label: string }[]): string {
  imp.tabBusy = disabled;
  imp.renderers = renderers;
  const wide = isOpen() ? " ut99-import-open" : "";
  const keep = focusMark();
  // The tab puts the returned markup in place right after this call.
  queueMicrotask(() => {
    markMixed();
    restoreFocus(keep);
  });
  return `<div id="ut99-import" class="ut99-card${wide}">${inner()}</div>`;
}

// A box's mixed look can only be set on the element, not in markup.
function markMixed(): void {
  document
    .querySelectorAll<HTMLInputElement>("#ut99-import input[data-ut99-import-mixed]")
    .forEach((box) => (box.indeterminate = true));
}

// The control in the card that has the focus, to find it again after the
// card is drawn again: a selector for it and, in the search, where the caret
// was. `null` when the focus is elsewhere.
interface FocusMark {
  key: string;
  caret: [number, number] | null;
}

function focusMark(): FocusMark | null {
  const a = document.activeElement;
  if (!(a instanceof HTMLElement) || !a.closest("#ut99-import")) return null;
  const caret: [number, number] | null =
    a instanceof HTMLInputElement && a.selectionStart !== null && a.selectionEnd !== null ? [a.selectionStart, a.selectionEnd] : null;
  const d = a.dataset;
  const attr = (name: string, value: string | undefined) => (value === undefined ? "" : `[${name}="${CSS.escape(value)}"]`);
  const key =
    d.ut99ImportRow !== undefined
      ? attr("data-ut99-import-row", d.ut99ImportRow)
      : d.ut99ImportGroup !== undefined
        ? attr("data-ut99-import-group", d.ut99ImportGroup)
        : d.ut99ImportAnswer !== undefined
          ? `${attr("data-ut99-import-answer", d.ut99ImportAnswer)}${attr("value", (a as HTMLInputElement).value)}`
          : d.ut99Import !== undefined
            ? `${attr("data-ut99-import", d.ut99Import)}${attr("data-group", d.group)}${attr("data-show", d.show)}`
            : a.id
              ? `#${CSS.escape(a.id)}`
              : null;
  return key === null ? null : { key, caret };
}

// The focus back on that control (and the caret where it was); on the
// list's title when it is gone or off while the list is open.
function restoreFocus(mark: FocusMark | null): void {
  if (!mark) return;
  const el = document.getElementById("ut99-import")?.querySelector<HTMLElement>(mark.key);
  if (el && !(el instanceof HTMLButtonElement && el.disabled) && !(el instanceof HTMLInputElement && el.disabled)) {
    el.focus({ preventScroll: true });
    if (mark.caret && el instanceof HTMLInputElement && el.type === "search") el.setSelectionRange(...mark.caret);
  } else if (isOpen()) {
    document.getElementById("ut99-import-title")?.focus({ preventScroll: true });
  }
}

// The list was left. With a result, the card is shown where it is with the
// focus on its folder button; otherwise the tab goes back to where it was
// scrolled and the focus to what opened the list.
function leave(card: HTMLElement, content: HTMLElement | null): void {
  const opener = imp.opener;
  imp.opener = null;
  const pick = card.querySelector<HTMLElement>('[data-ut99-import="pick"]:not(:disabled)');
  if (resultOf("import")) {
    card.scrollIntoView({ block: "nearest" });
    (pick ?? card.querySelector<HTMLElement>("button:not(:disabled)"))?.focus({ preventScroll: true });
    return;
  }
  if (content) content.scrollTop = imp.scrolledTo;
  const back = opener?.isConnected && opener.getClientRects().length > 0 ? opener : pick;
  back?.focus({ preventScroll: true });
}

function redraw(): void {
  const el = document.getElementById("ut99-import");
  if (!el) {
    drawnOpen = false;
    return;
  }
  const open = isOpen();
  const content = el.closest<HTMLElement>(".content");
  const keep = focusMark();
  if (open && !drawnOpen) imp.scrolledTo = content?.scrollTop ?? 0;
  el.classList.toggle("ut99-import-open", open);
  el.innerHTML = inner();
  markMixed();
  if (open && !drawnOpen) {
    if (content) content.scrollTop = 0;
    document.getElementById("ut99-import-title")?.focus({ preventScroll: true });
  } else if (!open && drawnOpen) {
    leave(el, content);
  } else {
    restoreFocus(keep);
  }
  drawnOpen = open;
}

// The tab's status and the backups read again and handed to the tab; a
// failure said under the result shown. The newest backup's folder name, or
// `undefined` when the backups can't be read.
async function refreshStatus(): Promise<string | null | undefined> {
  if (!(await readStatus())) showResult("import", `${resultOf("import")}<div class="warn">${STATUS_UNREAD}</div>`);
  return hooks.readBackups();
}

// Reads the tab's status again and hands it to the tab; false when it
// couldn't be read (invoke logged it).
async function readStatus(): Promise<boolean> {
  try {
    hooks.changed(await invoke<ImportStatus>("ut99_status"));
    return true;
  } catch {
    return false;
  }
}

// Ask for the other folder, then read it. Also called from the message
// after a first install, from the old-ini note and from Change folder.
export async function pickUt99ImportFolder(): Promise<void> {
  if (imp.busy || imp.scanning) return;
  if (!isOpen()) {
    const a = document.activeElement;
    imp.opener = a instanceof HTMLElement && a !== document.body ? a : null;
  }
  let dir: string | string[] | null;
  try {
    dir = await open({ directory: true, multiple: false, title: "Choose your other UT99 folder, the one that has the System folder inside it" });
  } catch (err) {
    console.error("ut99 import folder dialog failed:", err);
    return;
  }
  if (typeof dir !== "string" || imp.busy || imp.scanning) return;
  await scan(dir);
}

// Ask for a .zip file made with Export settings; the backend checks it and
// unpacks it into a folder of the launcher's own, which is then read like
// a picked folder. Also called from Change file.
async function pickUt99ImportZip(): Promise<void> {
  if (imp.busy || imp.scanning) return;
  if (!isOpen()) {
    const a = document.activeElement;
    imp.opener = a instanceof HTMLElement && a !== document.body ? a : null;
  }
  let file: string | string[] | null;
  try {
    file = await open({
      directory: false,
      multiple: false,
      title: "Choose a .zip file made with Export to ZIP",
      filters: [{ name: "Settings export", extensions: ["zip"] }],
    });
  } catch (err) {
    console.error("ut99 import file dialog failed:", err);
    return;
  }
  if (typeof file !== "string" || imp.busy || imp.scanning) return;
  // A list from another export file is replaced: its unpacked folder goes
  // when the new list is shown.
  const seq = ++readSeq;
  imp.scanning = true;
  imp.reading = file;
  startUt99Action();
  redraw();
  let unpacked: Unpacked;
  try {
    unpacked = await invoke<Unpacked>("ut99_import_unpack", { path: file });
  } catch (err) {
    if (seq !== readSeq) return;
    imp.scanning = false;
    showResult("import", `<span class="warn">${escape(String(err))}</span>`);
    redraw();
    return;
  }
  if (seq !== readSeq) {
    void invoke("ut99_import_discard", { id: unpacked.id }).catch(() => {});
    return;
  }
  imp.pending = unpacked.id;
  await scan("", unpacked.name, file, unpacked.id);
}

// The list is gone; the folder of an export file it came from goes too, and
// the search and the filter start empty for the next list.
function dropList(): void {
  imp.preview = null;
  imp.choice = null;
  imp.zip = null;
  imp.unpacked = null;
  imp.query = "";
  imp.show = "all";
  imp.view = null;
  if (imp.list !== null) {
    void invoke("ut99_import_discard", { id: imp.list }).catch(() => {});
    imp.list = null;
  }
}

// The player's choices on a list shown, carried to the same folder read
// again (carryChoices).
interface Carry {
  rows: Row[];
  ticked: ReadonlySet<string>;
  answers: ReadonlyMap<string, boolean>;
  open: ReadonlySet<string>;
}

// Read the folder (`zip`: the name of the export file it was unpacked
// from, `reading`: what the player picked, `unpacked`: its id). A list
// already shown stays, with the folder it was read from, when the new one
// can't be read. With `carry` (the same folder read again because it
// changed), rows that didn't change keep the player's ticks and answers;
// when any other row matters, the search and the filter are cleared and
// its group opens, and the answer is true.
async function scan(
  dir: string,
  zip: string | null = null,
  reading: string = dir,
  unpacked: number | null = null,
  carry: Carry | null = null,
): Promise<boolean> {
  const seq = ++readSeq;
  imp.scanning = true;
  imp.reading = reading;
  startUt99Action();
  redraw();
  let reset = false;
  try {
    const r = await invoke<ImportList>("ut99_import_scan", { path: dir, unpacked });
    if (seq !== readSeq) {
      // Not shown here: the backend lets it go.
      if (r.id !== imp.list) void invoke("ut99_import_discard", { id: r.id }).catch(() => {});
      return false;
    }
    imp.path = dir;
    imp.zip = zip;
    imp.list = r.id;
    imp.unpacked = unpacked;
    imp.preview = r.preview;
    imp.choice = null;
    const p = r.preview;
    // A group with a question starts open, so the question is seen.
    const asked = p.groups.filter((g) => g.rows.some((r) => r.question)).map((g) => g.group);
    if (carry) {
      const c = carryChoices(carry.rows, rows(p), carry.ticked, carry.answers, (a, b) => JSON.stringify(a) === JSON.stringify(b));
      imp.ticked = c.ticked;
      imp.answers = c.answers;
      const resetGroups = rows(p)
        .filter((r) => c.reset.includes(r.id))
        .map((r) => r.group);
      imp.open = new Set([...carry.open, ...asked, ...resetGroups]);
      reset = c.reset.length > 0;
      if (reset) {
        imp.query = "";
        imp.show = "all";
      }
    } else {
      imp.ticked = new Set(rows(p).filter((r) => r.ticked).map((r) => r.id));
      imp.answers = new Map();
      imp.open = new Set(asked);
    }
    imp.keptOpen = false;
    // A list read again (Change folder, or a list that changed before
    // Import) keeps the search and the filter, applied to the new rows,
    // unless ticks the player didn't make could hide behind them.
    applyView();
    void refreshChoice();
  } catch (err) {
    if (seq !== readSeq) return false;
    showResult("import", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    if (unpacked !== null && imp.pending === unpacked) imp.pending = null;
    if (seq === readSeq) imp.scanning = false;
  }
  redraw();
  return reset;
}

// Back to UT99, Cancel and Escape: the list is dropped, a read still
// running is ignored when it answers. Not while an Import runs.
function closeList(): void {
  if (imp.busy || !isOpen()) return;
  readSeq++;
  imp.scanning = false;
  // An export file unpacked whose list is still being read goes too.
  if (imp.pending !== null) {
    void invoke("ut99_import_discard", { id: imp.pending }).catch(() => {});
    imp.pending = null;
  }
  dropList();
  clearResult("import");
  redraw();
}

// Check the settings, then ask where to save, then save this install's
// settings into one .zip file. The save dialog asks before it replaces a
// file of that name.
async function exportSettings(): Promise<void> {
  if (imp.busy || imp.scanning) return;
  // The settings must pass PG's settings check: asked before the save
  // dialog, so a refusal comes first. The export checks again on the
  // files it writes.
  imp.busy = true;
  imp.exporting = true;
  startUt99Action();
  redraw();
  let ready = true;
  try {
    await invoke("ut99_settings_export_ready");
  } catch (err) {
    ready = false;
    showResult("import", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    imp.busy = false;
    imp.exporting = false;
  }
  redraw();
  if (!ready) return;
  let dest: string | null;
  try {
    dest = await save({
      title: "Save your settings as a .zip file",
      defaultPath: "UT99 settings.zip",
      filters: [{ name: "Settings export", extensions: ["zip"] }],
    });
  } catch (err) {
    console.error("ut99 export dialog failed:", err);
    return;
  }
  if (typeof dest !== "string" || imp.busy || imp.scanning) return;
  imp.busy = true;
  imp.exporting = true;
  redraw();
  try {
    const r = await invoke<Exported>("ut99_settings_export", { path: dest });
    const packs =
      r.packs === 0 ? "" : r.packs === 1 ? " It also holds 1 crosshair or hit sound file." : ` It also holds ${r.packs} crosshair and hit sound files.`;
    const n = r.left_out.length;
    const left =
      n === 0
        ? ""
        : `<div class="warn">${n === 1 ? "1 crosshair or hit sound file was" : `${n} crosshair and hit sound files were`} left out because ${
            n === 1 ? "it is" : "they are"
          } larger than 16 MB, and an import never copies files that large: ${list(r.left_out.map((f) => `<code>${escape(f)}</code>`))}.</div>`;
    const binds =
      r.binds === 0
        ? ""
        : r.binds === 1
          ? " 1 key bind that might hold a password was left out."
          : ` ${r.binds} key binds that might hold a password were left out.`;
    showResult("import", `<span class="ok">✓ Saved your settings to <code>${escape(r.name)}</code>. Saved passwords were left out.${binds}${packs}</span>${left}`);
  } catch (err) {
    showResult("import", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    imp.busy = false;
    imp.exporting = false;
  }
  redraw();
}

async function apply(): Promise<void> {
  const p = imp.preview;
  if (!p || imp.list === null || imp.busy || imp.scanning || imp.choosing) return;
  const req = applyRequest(imp.list, p, imp.ticked, imp.answers);
  if (req.rows.length === 0) return;
  // Import has no confirmation of its own: only the backup question asks.
  const backup = await askStep(backsUpAutomatically(hooks.backupsKept()), { kind: "import", settings: settings(imp.choice?.settings ?? 0) }, null);
  if (backup === null) return;
  const before = hooks.newestBackup();
  let relist = false;
  imp.busy = true;
  startUt99Action();
  redraw();
  try {
    const done = await invoke<Done<ImportStatus>>("ut99_import_apply", withBackup(req, backup));
    dropList();
    imp.busy = false;
    // The import is done either way; a status that couldn't be read with it
    // is read again.
    let statusRead = true;
    if (done.status !== null) hooks.changed(done.status);
    else statusRead = await readStatus();
    // Undo the import is promised only once the list read again shows this
    // import as the step it undoes; otherwise its own backup is named.
    const read = await hooks.readBackups();
    const taken = done.backup === null ? null : { id: done.backup, at: done.backup_at ?? "" };
    const back = importBackHtml(taken, read !== undefined, stepUt99Backup()?.id ?? null, backupDate());
    showResult(
      "import",
      `${importDoneHtml(settings(done.settings), back, done.lines, done.status_warning)}${
        statusRead ? "" : `<div class="warn">${STATUS_UNREAD}</div>`
      }${notesHtml(done.notes)}`,
    );
    redraw();
  } catch (err) {
    const refused = refusal(err);
    showResult("import", `<span class="warn">${escape(refused.message)}</span>${notesHtml(refused.done?.notes ?? [])}`);
    // An import that stopped after it changed a settings file: the list is
    // out of date and goes. Import says which files it wrote; when it can't
    // (another failure) and the backups moved on or can't be read, the
    // list goes too. A backup alone doesn't make the list out of date.
    const now = await refreshStatus();
    if (refused.done ? refused.done.written.length > 0 : now === undefined ? refused.kind === "other" : now !== before) dropList();
    else if (refused.kind === "changed") relist = true;
    // The unanswered question is shown: the search and the filter are
    // cleared, so its row is in view, and its group opens.
    else if (refused.kind === "unanswered" && imp.preview) {
      imp.query = "";
      imp.show = "all";
      imp.view = null;
      for (const g of imp.preview.groups) if (g.rows.some((r) => r.question)) imp.open.add(g.group);
    }
    // User.ini may have changed before it stopped, as after a whole import.
    void refreshUt99Mouse();
  } finally {
    imp.busy = false;
  }
  // The list changed since it was shown (a question may be new or gone):
  // it is read again, with the reason kept above it. The player's choices
  // on rows that didn't change stay; when other ticks were reset, every
  // row is shown and the line says so, before another Import.
  if (relist && imp.preview && (imp.path !== null || imp.unpacked !== null)) {
    const message = resultOf("import");
    const carry: Carry = { rows: rows(imp.preview), ticked: imp.ticked, answers: imp.answers, open: imp.open };
    const reset = await scan(imp.path ?? "", imp.zip, imp.zip ?? imp.path ?? "", imp.unpacked, carry);
    if (!resultOf("import")) showResult("import", `${message}${reset ? `<div class="src">${RESET_LINE}</div>` : ""}`);
  }
  redraw();
}

function toggleGroup(group: string, on: boolean): void {
  const g = imp.preview?.groups.find((x) => x.group === group);
  if (!g) return;
  imp.ticked = setGroup(
    g.rows.map((r) => r.id),
    imp.ticked,
    on,
  );
  imp.answers = answersFor(imp.ticked, imp.answers);
  void refreshChoice();
  redraw();
}

// The installed tree changed: a list made for the old one, or being read
// for it, is dropped.
export function resetUt99Import(): void {
  readSeq++;
  imp.scanning = false;
  dropList();
  redraw();
}

// Wires the card to the tab ([`ImportHooks`]).
export function initUt99Import(given: ImportHooks): void {
  hooks = given;
  if (wired) return;
  wired = true;
  const view = document.getElementById("view-ut99");
  view?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-import]");
    if (!btn || btn.disabled) return;
    const action = btn.dataset.ut99Import;
    if (action === "pick") void pickUt99ImportFolder();
    else if (action === "pickzip") void pickUt99ImportZip();
    else if (action === "export") void exportSettings();
    else if (action === "apply") void apply();
    else if (action === "source") {
      void invoke("ut99_import_open_source", { list: imp.list }).catch((err) =>
        showResult("import", `<span class="warn">${escape(String(err))}</span>`),
      );
    } else if (action === "cancel" || action === "back") closeList();
    else if (action === "kept") {
      imp.keptOpen = !imp.keptOpen;
      redraw();
    } else if (action === "toggle") {
      const group = btn.dataset.group ?? "";
      if (imp.open.has(group)) imp.open.delete(group);
      else imp.open.add(group);
      redraw();
    } else if (action === "show") {
      const show = btn.dataset.show;
      if (show !== "all" && show !== "selected" && show !== "unselected") return;
      imp.show = show;
      applyView();
      redraw();
    } else if (action === "collapse" && imp.preview) {
      // Collapse all when a group in view is open, else Expand all.
      const groups = shownGroups(imp.preview);
      if (groups.some((g) => imp.open.has(g.group))) imp.open.clear();
      else for (const g of groups) imp.open.add(g.group);
      redraw();
    } else if (action === "refreshview" || action === "clearfilter") {
      if (action === "clearfilter") {
        imp.query = "";
        imp.show = "all";
      }
      applyView();
      redraw();
      // The button clicked is gone: the focus goes to the search.
      document.getElementById("ut99-import-search")?.focus({ preventScroll: true });
    }
  });
  // Typing in the search takes the rows in view again; the card is drawn
  // again with the focus and the caret kept in the search.
  view?.addEventListener("input", (ev) => {
    const t = ev.target;
    if (!(t instanceof HTMLInputElement) || t.id !== "ut99-import-search") return;
    imp.query = t.value;
    applyView();
    redraw();
  });
  view?.addEventListener("change", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (!t) return;
    const answered = t.dataset.ut99ImportAnswer;
    if (answered !== undefined && (t.type === "radio" || t.type === "checkbox")) {
      // Yes without a No is a box: cleared, the question is unanswered again.
      const yes = t.type === "checkbox" && !t.checked ? null : t.value === "yes";
      imp.answers = answer(answered, yes, imp.ticked, imp.answers);
      void refreshChoice();
      redraw();
      return;
    }
    if (t.type !== "checkbox") return;
    const row = t.dataset.ut99ImportRow;
    const group = t.dataset.ut99ImportGroup;
    if (row !== undefined) {
      if (t.checked) imp.ticked.add(row);
      else imp.ticked.delete(row);
      // An unticked row's question has no answer: ticking it again asks again.
      imp.answers = answersFor(imp.ticked, imp.answers);
      void refreshChoice();
      redraw();
    } else if (group !== undefined) {
      toggleGroup(group, t.checked);
    }
  });
  // Escape in a search with text clears the search; otherwise Escape leaves
  // the list wherever the focus is, while the card is shown.
  document.addEventListener("keydown", (ev) => {
    if (ev.key !== "Escape" || ev.defaultPrevented || !isOpen()) return;
    if (!document.getElementById("ut99-import")?.getClientRects().length) return;
    const t = ev.target;
    if (t instanceof HTMLInputElement && t.id === "ut99-import-search" && imp.query !== "") {
      ev.preventDefault();
      imp.query = "";
      applyView();
      redraw();
      return;
    }
    if (imp.busy) return;
    ev.preventDefault();
    closeList();
  });
}
