// ---- UT99 tab: mouse sensitivity card ---------------------------------------
//
// Sets the installed game's mouse sensitivity, at the field of view and the
// two mouse speeds in the editor, in one of three ways. "UT99 sensitivity" has
// a distance box (centimetres for a full turn at the player's DPI) linked
// (⇄) with a Game sensitivity box. The distance (typed, or as shown) is kept:
// the Game sensitivity box shows the sensitivity that gives it at the DPI,
// field of view and left/right speed, so a new field of view or speed alone
// keeps the turn and changes the sensitivity. Only once the player types in
// the Game sensitivity box (and until they type a distance again, or an
// Apply goes through) is that value kept and sent, and the distance box
// shows the turn it gives. Both filled-in values come from the backend's
// preview. "Match UT4" and "Match UT2004" work the sensitivity out from the
// player's sensitivity in that game. The backend (src-tauri ut99::mouse)
// reads the game's User.ini on every call; this file only keeps what the
// player typed and does no turn maths of its own. The field of view and the
// two mouse speed boxes (left/right and up/down, each on its own) show the file's values
// until the player types in them; Apply sends each only when the player
// typed it since the last Apply that went through, and the backend then
// writes it together with the sensitivity; the rest it reads from the file
// at that moment. A change that rests on a box
// the player did not type in (a shared box, the game's sensitivity as shown,
// or the box filled in from the other one) sends the basis that box was
// filled from; the backend refuses it when User.ini changed since (in the
// game, by a settings import or by a restore of PG's User.ini), and the
// boxes are read again. Opening the editor reads the file again, and Apply
// waits while a read is on its way, so it never sends a box that is about to
// change. The card shows a short summary of what the game has now; "Adjust
// sensitivity", "Match UT4" and "Match UT2004"
// open the editor below it, one way (and its fields) at a time; the field of
// view and mouse speed boxes are shared by all and folded away under a line
// that shows their values.
// While they type, a Before / After comparison and the "After" line show
// what Apply would write, asked from the same backend code (a preview that
// writes nothing). When up and down turn at another rate than left and
// right, their distance is shown too. When a setting the turn formula does
// not model is on (mouse smoothing, acceleration), every distance says
// "about" and the summary says why. While something typed is not applied,
// Done reads Cancel and puts every box back to what is saved. The field of
// view box holds the number the game's video menu shows: the angle on
// screen in Stretch, the 4:3 angle in Hor+ (with the angle on screen
// beside it). The editor's "Field of view mode" switches between the two;
// with the box not typed in, a switch keeps the picture (the box then shows
// the number that draws it), and switching back shows the saved number
// again.

import { invoke } from "./ut99-log";
import { flashResult, resultHtml, showResult, startUt99Action } from "./ut99-result";
import {
  applyCall,
  COMMANDS,
  dpiOf,
  fovBox,
  mouseRequest,
  nowChanged,
  previewWanted,
  UT2004_STOCK_FOV,
  UT2004_STOCK_SPEED,
  WAYS,
  wayForKey,
  type Command,
  type FovMode,
  type Ut99MouseBasis,
  type Way,
} from "./ut99-sens-wire";
import "./ut99-sens.css";

// Mirrors src-tauri ut99::mouse::Ut99MouseLook: up and down, when MouseY's
// mouse speed differs from MouseX's (negative speed: inverted).
interface Ut99MouseLook {
  speed: number;
  cm360: number | null;
}

// Mirrors ncp_host ut99::mouse::Screen: the size of the picture the game
// opens with; `from_desktop` when it is the desktop's (a borderless window).
interface Ut99Screen {
  width: number;
  height: number;
  from_desktop: boolean;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseNow.
interface Ut99MouseNow {
  sensitivity: number | null;
  // The angle on screen, which the turn uses.
  fov: number;
  mode: FovMode;
  // The number the game's video menu shows: the angle in Stretch, the 4:3
  // angle in Hor+.
  menu_fov: number;
  // The number after a switch of mode that keeps the picture; null when the
  // screen size is not known.
  flip_fov: number | null;
  screen: Ut99Screen | null;
  cm360: number | null;
  dpi: number | null;
  speed: number;
  look_speed: number | null;
  look: Ut99MouseLook | null;
  // Why the turn is only approximate, one sentence each; empty when exact.
  inexact: string[];
}

// Mirrors src-tauri ut99::mouse::Ut99MouseStatus.
interface Ut99MouseStatus {
  dpi: number | null;
  now: Ut99MouseNow | null;
  problem: string | null;
  speed: number | null;
  basis: Ut99MouseBasis | null;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseChange.
interface Ut99MouseChange {
  status: Ut99MouseStatus;
  message: string;
}

// Mirrors src-tauri ut99::mouse::Ut99MousePreview.
interface Ut99MousePreview {
  after: {
    sensitivity: string;
    cm360: number | null;
    dpi: number | null;
    fov: number;
    mode: FovMode;
    menu_fov: number;
    speed: number;
    look: Ut99MouseLook | null;
    unchanged: boolean;
    approximate: boolean;
  } | null;
  refused: string | null;
}

const mouse = {
  status: null as Ut99MouseStatus | null,
  // What the boxes hold, kept across redraws of the tab.
  dpi: "",
  cm: "",
  // The turn the distance box shows when the player did not type in it, at
  // full precision, to notice a new one the rounded box hides. Apply then
  // sends no distance: the backend keeps the turn the file gives.
  cmExact: null as number | null,
  gameSens: "",
  ut4Sensitivity: "",
  ut4Fov: "",
  ut2004Sensitivity: "",
  ut2004Fov: "",
  ut2004Speed: UT2004_STOCK_SPEED,
  // The game's field of view and mouse speeds, as the shared boxes show
  // them.
  fov: "",
  turnSpeed: "",
  lookSpeed: "",
  // Which of the distance and Game sensitivity boxes the player typed in
  // last. Unless it is the Game sensitivity box, the distance (typed, or the
  // game's turn as shown) is sent and the Game sensitivity box is filled in
  // from it; otherwise the sensitivity is sent and the distance filled in.
  // Until either is typed, both show the game's values until a preview
  // fills the Game sensitivity box.
  last: null as "cm" | "sens" | null,
  // The player has typed in that box since the last Apply that went
  // through. Until then the boxes show what the game has now (remembered
  // DPI, field of view and mouse speeds); after it, nothing but the player
  // changes them. An Apply that went through retires them, so a value
  // already written is never sent again over a newer one in the file.
  dpiTyped: false,
  fovTyped: false,
  turnSpeedTyped: false,
  lookSpeedTyped: false,
  // The field of view mode the editor shows (the file's until the player
  // switches it; null before the first reading), and whether it differs
  // from the file's because the player switched it.
  fovMode: null as FovMode | null,
  fovModeTyped: false,
  // The angle on screen of the newest preview, for the line under the field
  // of view mode; null when none answered.
  drawn: null as number | null,
  // A change from this window is running.
  busy: false,
  // A read of the game's values is on its way (or waits for typing in the
  // DPI box to pause): the boxes the player did not type in may still
  // change, so Apply waits.
  refreshing: false,
  // The tab disables its controls (an install or another change runs).
  tabBusy: false,
  // Why the game's mouse values couldn't be read; "" when the last read
  // worked.
  readError: "",
  // The "After" line of each way (already escaped HTML); empty = none.
  after: { cm: "", ut4: "", ut2004: "" } as Record<Way, string>,
  // The UT4 boxes as of the last UT4 Apply that went through (they have no
  // saved value in the game): what Cancel brings back. The same for UT2004.
  ut4Kept: { sensitivity: "", fov: "" },
  ut2004Kept: { sensitivity: "", fov: "", speed: UT2004_STOCK_SPEED },
  // The field of view and mouse speeds fold-out is open.
  moreOpen: false,
  // The editor is open, showing `mode`'s fields; `opener` is the summary
  // button that opened it, which gets focus back on Done.
  open: false,
  mode: "cm" as Way,
  opener: "cm" as Way,
};

let mouseWired = false;
// Count reads and previews, so one overtaken by a newer one (or by a
// change) drops its answer.
let mouseRead = 0;
const previewGen: Record<Way, number> = { cm: 0, ut4: 0, ut2004: 0 };
// Typing waits this long before asking the backend.
const TYPING_MS = 250;
const timers: Record<"dpi" | "shared" | Way, number | undefined> = {
  dpi: undefined,
  shared: undefined,
  cm: undefined,
  ut4: undefined,
  ut2004: undefined,
};

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

// Put `value` in the input `id` (when drawn), so the box shows what is kept.
function setBox(id: string, value: string): void {
  const el = document.getElementById(id) as HTMLInputElement | null;
  if (el && el.value !== value) el.value = value;
}

// Take what the boxes show as what is kept, so a change sends exactly the
// values on screen.
function readBoxes(): void {
  const box = (id: string): string | null => (document.getElementById(id) as HTMLInputElement | null)?.value ?? null;
  mouse.dpi = box("ut99-dpi") ?? mouse.dpi;
  mouse.cm = box("ut99-cm360") ?? mouse.cm;
  mouse.gameSens = box("ut99-game-sens") ?? mouse.gameSens;
  mouse.ut4Sensitivity = box("ut99-ut4-sens") ?? mouse.ut4Sensitivity;
  mouse.ut4Fov = box("ut99-ut4-fov") ?? mouse.ut4Fov;
  mouse.ut2004Sensitivity = box("ut99-ut2004-sens") ?? mouse.ut2004Sensitivity;
  mouse.ut2004Fov = box("ut99-ut2004-fov") ?? mouse.ut2004Fov;
  mouse.ut2004Speed = box("ut99-ut2004-speed") ?? mouse.ut2004Speed;
  mouse.fov = box("ut99-fov") ?? mouse.fov;
  mouse.turnSpeed = box("ut99-speed-x") ?? mouse.turnSpeed;
  mouse.lookSpeed = box("ut99-speed-y") ?? mouse.lookSpeed;
}

// Drop `way`'s After line (and its preview on the way) while its fields
// change, so it never describes values the boxes no longer show.
function staleAfter(way: Way): void {
  ++previewGen[way];
  mouse.after[way] = "";
}

function warn(text: string): string {
  return `<div class="warn">${escape(text)}</div>`;
}

// Run `fn` once typing in `key` has paused.
function afterTyping(key: "dpi" | "shared" | Way, fn: () => void): void {
  clearTimeout(timers[key]);
  timers[key] = window.setTimeout(fn, TYPING_MS);
}

export function initUt99Mouse(): void {
  if (mouseWired) return;
  mouseWired = true;
  const view = document.getElementById("view-ut99");
  // `input` also fires for the number fields' arrows.
  view?.addEventListener("input", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-dpi") {
      mouse.dpi = t.value;
      mouse.dpiTyped = true;
      // The boxes not typed in are worked out again at this DPI: Apply
      // waits.
      mouse.refreshing = true;
      WAYS.forEach(staleAfter);
      drawMouseParts();
      // The DPI changes the Now line, the box not typed last and every
      // After line.
      afterTyping("dpi", () => {
        // Fired: the read below is the one Apply waits for now.
        timers.dpi = undefined;
        void readNow();
        WAYS.forEach((w) => void preview(w));
      });
    }
    if (t?.id === "ut99-cm360" || t?.id === "ut99-game-sens") {
      if (t.id === "ut99-cm360") {
        mouse.cm = t.value;
        mouse.last = "cm";
      } else {
        mouse.gameSens = t.value;
        mouse.last = "sens";
      }
      staleAfter("cm");
      drawMouseParts();
      afterTyping("cm", () => void preview("cm"));
    }
    if (t?.id === "ut99-ut4-sens" || t?.id === "ut99-ut4-fov") {
      if (t.id === "ut99-ut4-sens") mouse.ut4Sensitivity = t.value;
      else mouse.ut4Fov = t.value;
      staleAfter("ut4");
      drawMouseParts();
      afterTyping("ut4", () => void preview("ut4"));
    }
    if (t?.id === "ut99-ut2004-sens" || t?.id === "ut99-ut2004-fov" || t?.id === "ut99-ut2004-speed") {
      if (t.id === "ut99-ut2004-sens") mouse.ut2004Sensitivity = t.value;
      else if (t.id === "ut99-ut2004-fov") mouse.ut2004Fov = t.value;
      else mouse.ut2004Speed = t.value;
      staleAfter("ut2004");
      drawMouseParts();
      afterTyping("ut2004", () => void preview("ut2004"));
    }
    if (t?.id === "ut99-fov" || t?.id === "ut99-speed-x" || t?.id === "ut99-speed-y" || t?.id === "ut99-fov-mode") {
      if (t.id === "ut99-fov") {
        mouse.fov = t.value;
        mouse.fovTyped = true;
      } else if (t.id === "ut99-fov-mode") {
        switchMode(t.value === "hor_plus" ? "hor_plus" : "stretch");
      } else if (t.id === "ut99-speed-x") {
        mouse.turnSpeed = t.value;
        mouse.turnSpeedTyped = true;
      } else {
        mouse.lookSpeed = t.value;
        mouse.lookSpeedTyped = true;
      }
      WAYS.forEach(staleAfter);
      drawMouseParts();
      // The shared boxes change the box not typed last and every After
      // line.
      afterTyping("shared", () => WAYS.forEach((w) => void preview(w)));
    }
  });
  view?.addEventListener("click", (ev) => {
    const target = ev.target as HTMLElement | null;
    const btn = target?.closest<HTMLButtonElement>("#ut99-mouse [data-ut99-mouse]");
    if (btn && !btn.disabled) {
      const action = btn.dataset.ut99Mouse;
      const opens = WAYS.find((w) => action === `open-${w}`);
      if (opens) openEditor(opens);
      else if (action === "apply") void change(mouse.mode);
      return;
    }
    const ui = target?.closest<HTMLButtonElement>("#ut99-mouse [data-ut99-mouse-ui]")?.dataset.ut99MouseUi;
    const picked = WAYS.find((w) => w === ui);
    if (picked) selectMode(picked, false);
    // Cancel while something typed is not applied, else Done.
    else if (ui === "done") {
      if (hasEdits()) cancelEdits();
      else closeEditor();
    }
  });
  // `toggle` does not bubble: listen in the capture phase, so the fold-out
  // stays as the player left it across redraws of the tab.
  view?.addEventListener(
    "toggle",
    (ev) => {
      const t = ev.target;
      if (t instanceof HTMLDetailsElement && t.classList.contains("ut99-sens-more")) mouse.moreOpen = t.open;
    },
    true,
  );
  view?.addEventListener("keydown", (ev) => {
    const t = ev.target as HTMLElement | null;
    if (!t?.closest(".ut99-sens-editor")) return;
    if (ev.key === "Escape") {
      ev.preventDefault();
      closeEditor();
      return;
    }
    // The segmented control is a tab list: arrows and Home/End move between
    // the ways.
    if (t.getAttribute("role") !== "tab") return;
    const next = wayForKey(mouse.mode, ev.key);
    if (next === null) return;
    ev.preventDefault();
    selectMode(next, true);
  });
}

// Show the editor in field of view mode `mode`. A field of view box the
// player did not type in shows the number that keeps the picture (or the
// file's number again, back in its mode); a typed one stays.
function switchMode(mode: FovMode): void {
  const now = mouse.status?.now ?? null;
  mouse.fovMode = mode;
  mouse.fovModeTyped = now !== null && mode !== now.mode;
  mouse.drawn = null;
  if (!mouse.fovTyped && now) {
    mouse.fov = fovBox(now, mode);
    setBox("ut99-fov", mouse.fov);
  }
}

// Open the editor on `way`, read the game's values again (the player may
// have changed them in the game since they were shown) and move focus to
// its first empty field (else its first field).
function openEditor(way: Way): void {
  mouse.open = true;
  mouse.mode = way;
  mouse.opener = way;
  drawEditor();
  void readNow();
  const panel = document.getElementById(`ut99-sens-panel-${way}`);
  const inputs: HTMLInputElement[] = panel ? Array.from(panel.querySelectorAll<HTMLInputElement>("input")) : [];
  (inputs.find((i) => i.value.trim() === "") ?? inputs[0])?.focus();
}

// Show `way`'s fields; `focusTab` moves focus to its tab (arrow keys).
function selectMode(way: Way, focusTab: boolean): void {
  mouse.mode = way;
  drawEditor();
  if (focusTab) document.getElementById(`ut99-sens-tab-${way}`)?.focus();
}

// Fold the editor away (what was typed stays) and give focus back to the
// button that opened it.
function closeEditor(): void {
  mouse.open = false;
  drawEditor();
  document.querySelector<HTMLButtonElement>(`#ut99-mouse [data-ut99-mouse="open-${mouse.opener}"]`)?.focus();
}

// Something typed is not applied yet: a distance or Game sensitivity, a
// field of view or mouse speed, a DPI other than the remembered one, or UT4
// or UT2004 boxes other than the last applied. Not while a change runs (it
// retires them when it goes through).
function hasEdits(): boolean {
  if (mouse.busy) return false;
  const savedDpi = mouse.status?.dpi != null ? String(mouse.status.dpi) : "";
  return (
    mouse.last !== null ||
    mouse.fovTyped ||
    mouse.fovModeTyped ||
    mouse.turnSpeedTyped ||
    mouse.lookSpeedTyped ||
    (mouse.dpiTyped && mouse.dpi.trim() !== savedDpi) ||
    mouse.ut4Sensitivity !== mouse.ut4Kept.sensitivity ||
    mouse.ut4Fov !== mouse.ut4Kept.fov ||
    mouse.ut2004Sensitivity !== mouse.ut2004Kept.sensitivity ||
    mouse.ut2004Fov !== mouse.ut2004Kept.fov ||
    mouse.ut2004Speed !== mouse.ut2004Kept.speed
  );
}

// Cancel: drop everything typed and not applied. Typing still to be
// answered is dropped; the DPI goes back to the remembered one, the UT4
// and UT2004 boxes to the last applied, and every other box to the game's
// values (the last read now, the read below brings any newer one). Then
// fold away.
function cancelEdits(): void {
  (["dpi", "shared", ...WAYS] as const).forEach((k) => {
    clearTimeout(timers[k]);
    timers[k] = undefined;
  });
  mouse.last = null;
  mouse.dpiTyped = false;
  mouse.fovTyped = false;
  mouse.turnSpeedTyped = false;
  mouse.lookSpeedTyped = false;
  mouse.fovModeTyped = false;
  mouse.fovMode = null;
  const s = mouse.status;
  const restore: [string, string, (v: string) => void][] = [
    ["ut99-dpi", s?.dpi != null ? String(s.dpi) : "", (v) => (mouse.dpi = v)],
    ["ut99-ut4-sens", mouse.ut4Kept.sensitivity, (v) => (mouse.ut4Sensitivity = v)],
    ["ut99-ut4-fov", mouse.ut4Kept.fov, (v) => (mouse.ut4Fov = v)],
    ["ut99-ut2004-sens", mouse.ut2004Kept.sensitivity, (v) => (mouse.ut2004Sensitivity = v)],
    ["ut99-ut2004-fov", mouse.ut2004Kept.fov, (v) => (mouse.ut2004Fov = v)],
    ["ut99-ut2004-speed", mouse.ut2004Kept.speed, (v) => (mouse.ut2004Speed = v)],
    // Emptied so keep() below fills them from the file.
    ["ut99-cm360", "", (v) => (mouse.cm = v)],
    ["ut99-game-sens", "", (v) => (mouse.gameSens = v)],
    ["ut99-fov", "", (v) => (mouse.fov = v)],
    ["ut99-speed-x", "", (v) => (mouse.turnSpeed = v)],
    ["ut99-speed-y", "", (v) => (mouse.lookSpeed = v)],
  ];
  restore.forEach(([id, value, set]) => {
    set(value);
    setBox(id, value);
  });
  mouse.cmExact = null;
  if (s) keep(s);
  // keep() asks for previews; Cancel shows none until the player types.
  WAYS.forEach(staleAfter);
  closeEditor();
  void readNow();
}

// Show the summary's buttons or the editor, and the chosen way's fields,
// leaving the inputs alone.
function drawEditor(): void {
  const root = document.getElementById("ut99-mouse");
  if (!root) return;
  root.querySelector(".ut99-sens-actions")?.toggleAttribute("hidden", mouse.open);
  root.querySelector(".ut99-sens-editor")?.toggleAttribute("hidden", !mouse.open);
  WAYS.forEach((w) => {
    const on = w === mouse.mode;
    const tab = document.getElementById(`ut99-sens-tab-${w}`);
    tab?.setAttribute("aria-selected", String(on));
    tab?.setAttribute("tabindex", on ? "0" : "-1");
    document.getElementById(`ut99-sens-panel-${w}`)?.toggleAttribute("hidden", !on);
  });
}

// The installed tree changed: the game's mouse values, the result of the
// last change and the After lines were about the old files. Reads and
// previews still on their way are dropped. What the player typed stays;
// the boxes filled in from the file or from another box are emptied.
export function resetUt99Mouse(): void {
  ++mouseRead;
  WAYS.forEach(staleAfter);
  mouse.status = null;
  mouse.readError = "";
  // The read that was on its way is dropped; Apply waits only for typing
  // in the DPI box, whose read comes later.
  mouse.refreshing = timers.dpi !== undefined;
  const clear = (filled: boolean, id: string, set: (v: string) => void): void => {
    if (!filled) return;
    set("");
    setBox(id, "");
  };
  clear(mouse.last !== "cm", "ut99-cm360", (v) => (mouse.cm = v));
  if (mouse.last !== "cm") mouse.cmExact = null;
  clear(mouse.last !== "sens", "ut99-game-sens", (v) => (mouse.gameSens = v));
  clear(!mouse.fovTyped, "ut99-fov", (v) => (mouse.fov = v));
  if (!mouse.fovModeTyped) mouse.fovMode = null;
  clear(!mouse.turnSpeedTyped, "ut99-speed-x", (v) => (mouse.turnSpeed = v));
  clear(!mouse.lookSpeedTyped, "ut99-speed-y", (v) => (mouse.lookSpeed = v));
  drawMouseParts();
}

// Called when the tab refreshes: re-read the game's mouse values, and redo
// the After lines that are shown (the file may have changed).
export async function refreshUt99Mouse(): Promise<void> {
  WAYS.filter((w) => mouse.after[w] !== "").forEach((w) => void preview(w));
  await readNow();
}

// Re-read the game's mouse values (cm/360 at the typed DPI) and redraw.
// Apply waits until the newest read is in.
async function readNow(): Promise<void> {
  const mine = ++mouseRead;
  mouse.refreshing = true;
  drawMouseParts();
  try {
    const s = await invoke<Ut99MouseStatus>("ut99_mouse", { dpi: dpiOf(mouse.dpi) });
    if (mine !== mouseRead) return;
    keep(s);
    mouse.readError = "";
  } catch (err) {
    if (mine !== mouseRead) return;
    mouse.readError = warn(String(err));
  }
  // Typing in the DPI box since this read asked for another one.
  mouse.refreshing = timers.dpi !== undefined;
  drawMouseParts();
}

// Keep a status. Boxes the player has not typed in show the remembered DPI,
// the game's field of view and mouse speeds, and (until the distance or
// Game sensitivity box is typed in) its sensitivity and the turn at the
// DPI; a new value there redoes the After lines and filled-in boxes it
// changes.
function keep(s: Ut99MouseStatus): void {
  const before = mouse.status?.now ?? null;
  mouse.status = s;
  if (!mouse.dpiTyped && mouse.dpi.trim() === "" && s.dpi !== null) {
    mouse.dpi = String(s.dpi);
    setBox("ut99-dpi", mouse.dpi);
  }
  const now = s.now;
  // Until the player switches it, the editor shows the file's mode.
  if (!mouse.fovModeTyped) mouse.fovMode = now?.mode ?? null;
  const select = document.getElementById("ut99-fov-mode") as HTMLSelectElement | null;
  if (select && mouse.fovMode !== null && select.value !== mouse.fovMode) select.value = mouse.fovMode;
  // Until the distance or Game sensitivity box is typed in, the distance
  // sent is the game's own turn, exact.
  const exact = now?.cm360 ?? null;
  const exactChanged = mouse.last === null && exact !== mouse.cmExact;
  if (mouse.last === null) mouse.cmExact = exact;
  // A box the player did not type in takes the file's value.
  const fileBoxes: [boolean, string, string, (v: string) => void, string][] = [
    [mouse.fovTyped, mouse.fov, now ? fovBox(now, mouse.fovMode ?? now.mode) : "", (v) => (mouse.fov = v), "ut99-fov"],
    [mouse.turnSpeedTyped, mouse.turnSpeed, now ? String(now.speed) : "", (v) => (mouse.turnSpeed = v), "ut99-speed-x"],
    [
      mouse.lookSpeedTyped,
      mouse.lookSpeed,
      now?.look_speed != null ? String(now.look_speed) : "",
      (v) => (mouse.lookSpeed = v),
      "ut99-speed-y",
    ],
    [
      mouse.last !== null,
      mouse.gameSens,
      now?.sensitivity != null ? String(now.sensitivity) : "",
      (v) => (mouse.gameSens = v),
      "ut99-game-sens",
    ],
    [
      mouse.last !== null,
      mouse.cm,
      exact !== null ? exact.toFixed(2) : "",
      (v) => (mouse.cm = v),
      "ut99-cm360",
    ],
  ];
  const changed = fileBoxes.filter(([typed, kept, file]) => !typed && file !== kept);
  changed.forEach(([, , file, set, id]) => {
    set(file);
    setBox(id, file);
  });
  // A new reading also redoes the After lines: their Before is the reading
  // they were shown with, and a preview answered first must not keep it.
  if (changed.length === 0 && !exactChanged && !nowChanged(before, now)) return;
  WAYS.forEach(staleAfter);
  WAYS.forEach((w) => void preview(w));
}

// Ask what `way`'s Apply would write now and show it as its After line; on
// the distance way, also fill the box not sent from the answer (the
// sensitivity for the distance, or the distance the typed sensitivity
// gives). An empty box to send shows no line; then the Game sensitivity box
// keeps the game's value until a box is typed in.
async function preview(way: Way): Promise<void> {
  const mine = ++previewGen[way];
  const req = mouseRequest(way, mouse, mouse.status?.basis ?? null);
  const sendsSens = mouse.last === "sens";
  let line = "";
  let answer: Ut99MousePreview | null = null;
  if (!previewWanted(way, mouse)) line = "";
  else if (typeof req === "string") line = warn(req);
  else {
    try {
      answer = await invoke<Ut99MousePreview>(COMMANDS[req.command].preview, req.args);
      line = afterHtml(req.command, answer);
    } catch (err) {
      line = warn(String(err));
    }
  }
  if (mine !== previewGen[way]) return;
  mouse.after[way] = line;
  const after = answer?.after ?? null;
  if (after) mouse.drawn = after.fov;
  if (way === "cm" && sendsSens) {
    mouse.cmExact = after?.cm360 ?? null;
    mouse.cm = mouse.cmExact !== null ? mouse.cmExact.toFixed(2) : "";
    setBox("ut99-cm360", mouse.cm);
  } else if (way === "cm" && (after !== null || mouse.last === "cm")) {
    // The value as it would be written, shown without trailing zeros (the
    // game's own 6 shows as 6).
    mouse.gameSens = after ? String(Number(after.sensitivity)) : "";
    setBox("ut99-game-sens", mouse.gameSens);
  }
  drawMouseParts();
}

// "Up and down: 37.50 cm for a full turn (mouse speed up/down 0.8)." for
// MouseY's own speed, ", inverted" when it is negative; empty when it has
// none.
function lookHtml(look: Ut99MouseLook | null, approximate: boolean): string {
  if (!look) return "";
  const about = approximate ? "about " : "";
  const turn = look.cm360 !== null ? `${about}${look.cm360.toFixed(2)} cm for a full turn` : "a different turn";
  const inverted = look.speed < 0 ? ", inverted" : "";
  return `<div class="src">${escape(`Up and down: ${turn} (mouse speed up/down ${look.speed}${inverted}).`)}</div>`;
}

// One side of the Before / After comparison: the turn when both sides have
// it at the same DPI, else the sensitivity alone.
function sideHtml(label: string, turn: string | null, sensitivity: string, after: boolean): string {
  const main = turn
    ? `<span class="ut99-sens-side-val">${escape(turn)}</span><span class="ut99-sens-side-sub">sensitivity ${escape(sensitivity)}</span>`
    : `<span class="ut99-sens-side-val">${escape(sensitivity)}</span><span class="ut99-sens-side-sub">sensitivity</span>`;
  return `<div class="ut99-sens-side${after ? " ut99-sens-side-after" : ""}"><span class="ut99-sens-side-label">${label}</span>${main}</div>`;
}

// What the game has now beside what Apply would write. No words about
// which is faster: the numbers say it.
function compareHtml(a: NonNullable<Ut99MousePreview["after"]>): string {
  const now = mouse.status?.now ?? null;
  const sameDpi = now !== null && now.dpi !== null && now.dpi === a.dpi;
  const turnOf = (cm: number | null, approximate: boolean): string | null =>
    cm !== null ? `${approximate ? "about " : ""}${cm.toFixed(2)} cm / 360°` : null;
  const beforeTurn = sameDpi ? turnOf(now.cm360, now.inexact.length > 0) : null;
  const afterTurn = sameDpi ? turnOf(a.cm360, a.approximate) : null;
  const both = beforeTurn !== null && afterTurn !== null;
  const beforeSens = now?.sensitivity != null ? String(now.sensitivity) : "Not set";
  return `<div class="ut99-sens-compare">${sideHtml(
    "Before",
    both ? beforeTurn : null,
    beforeSens,
    false,
  )}<span class="ut99-sens-compare-arrow" aria-hidden="true">→</span>${sideHtml(
    "After",
    both ? afterTurn : null,
    String(Number(a.sensitivity)),
    true,
  )}</div>`;
}

// The After line for a preview of `command`, under the Before / After
// comparison when it changes something.
function afterHtml(command: Command, p: Ut99MousePreview): string {
  if (p.refused !== null || p.after === null) return warn(p.refused ?? "");
  const a = p.after;
  // The game whose turn is matched, if any.
  const matched = command === "ut4" ? "UT4" : command === "ut2004" ? "UT2004" : null;
  let text: string;
  if (a.unchanged)
    text =
      matched !== null
        ? `After: no change. Your sensitivity already turns the same as in ${matched}.`
        : command === "game"
          ? "After: no change. The game already has these values."
          : "After: no change. Your sensitivity already gives this turn.";
  else {
    const now = mouse.status?.now;
    const about = a.approximate ? "about " : "";
    const turn = a.cm360 !== null && a.dpi !== null && (now?.cm360 == null || now.dpi !== a.dpi)
      ? `${about}${a.cm360.toFixed(2)} cm / 360° at ${a.dpi} DPI. `
      : "";
    const match = matched !== null ? `Matches ${a.approximate ? "approximately " : ""}your ${matched} turn. ` : "";
    const hint = command === "game" && a.dpi === null ? " Enter your DPI to see cm / 360°." : "";
    const fov =
      a.mode === "hor_plus"
        ? `Field of view ${a.menu_fov} (Hor+, ${a.fov.toFixed(1)}° on screen)`
        : now && now.mode !== a.mode
          ? `Field of view ${Number(a.fov.toFixed(2))}° (Stretch)`
          : `Field of view ${a.fov}°`;
    text = `${turn}${match}Mouse speed ${a.speed} · ${fov}${hint}`;
  }
  return `${a.unchanged ? "" : compareHtml(a)}<div class="src">${escape(text)}</div>${
    a.unchanged ? "" : lookHtml(a.look, a.approximate)
  }`;
}

// Label/value pairs of the summary.
function statsHtml(rows: [string, string][]): string {
  return `<dl class="ut99-sens-stats">${rows
    .map(([k, v]) => `<div><dt>${escape(k)}</dt><dd>${escape(v)}</dd></div>`)
    .join("")}</dl>`;
}

// Up and down against left and right: the same unless MouseY has its own
// mouse speed; "inverted" when its speed is negative.
function upDownText(now: Ut99MouseNow, approximate: boolean): string {
  const look = now.look;
  const inverted = (now.look_speed ?? 0) < 0;
  if (!look) return inverted ? "Same as left/right, inverted" : "Same as left/right";
  const speed = `speed ${look.speed}${inverted ? ", inverted" : ""}`;
  return look.cm360 !== null
    ? `${approximate ? "about " : ""}${look.cm360.toFixed(2)} cm / 360° (${speed})`
    : `${speed.charAt(0).toUpperCase()}${speed.slice(1)}`;
}

// The summary of what the game has now, read from its User.ini: the turn
// in cm at the DPI when known ("about" and why when it is approximate), then
// its values. When the turn can't be worked out, why, and the mouse speed
// when it could be read.
function nowHtml(): string {
  const s = mouse.status;
  if (!s) return "";
  if (s.problem)
    return `${warn(s.problem)}${s.speed !== null ? statsHtml([["Mouse speed left/right", String(s.speed)]]) : ""}`;
  const now = s.now;
  if (!now) return "";
  const approximate = now.inexact.length > 0;
  let turn: string;
  if (now.sensitivity === null) turn = `<div class="ut99-sens-turn"><span class="ut99-sens-none">No sensitivity set yet</span></div>`;
  else if (now.cm360 !== null && now.dpi !== null)
    turn = `<div class="ut99-sens-turn">${
      approximate ? `<span class="ut99-sens-unit">about</span>` : ""
    }<span class="ut99-sens-cm">${now.cm360.toFixed(
      2,
    )}</span><span class="ut99-sens-unit">cm / 360°</span><span class="ut99-sens-dpi">at ${now.dpi} DPI</span></div>`;
  else turn = `<div class="ut99-sens-turn src">Enter your DPI under Adjust sensitivity to see cm / 360°.</div>`;
  const why = now.inexact.map((w) => `<div class="src">${escape(w)}</div>`).join("");
  return `${turn}${why}${statsHtml([
    ["Sensitivity", now.sensitivity === null ? "Not set" : String(now.sensitivity)],
    ["Field of view", fovText(now)],
    ["Mouse speed left/right", String(now.speed)],
    ["Up/down", upDownText(now, approximate)],
  ])}`;
}

// "2560 x 1440 screen", or "2560 x 1440 desktop" when the size is the
// desktop's.
function screenText(s: Ut99Screen): string {
  return `${s.width} x ${s.height} ${s.from_desktop ? "desktop" : "screen"}`;
}

// The summary's field of view: the number in Stretch; in Hor+ the 4:3
// number with the mode and the angle on screen, as far as it is known.
function fovText(now: Ut99MouseNow): string {
  if (now.mode === "stretch") return String(now.fov);
  return now.screen
    ? `${now.menu_fov} (Hor+, ${now.fov.toFixed(1)}° on your ${screenText(now.screen)})`
    : `${now.menu_fov} (Hor+)`;
}

// The line under the field of view mode: in Hor+ what the box holds and
// the angle on screen; after a switch with the box not typed in, that the
// picture is kept, or, without a screen size, that the number must be
// typed (Apply refuses the switch alone then).
function fovNoteHtml(): string {
  const now = mouse.status?.now ?? null;
  if (!now || mouse.fovMode === null) return "";
  const lines: string[] = [];
  const switchedUntyped = mouse.fovModeTyped && !mouse.fovTyped;
  if (mouse.fovMode === "hor_plus") {
    lines.push("In Hor+ this box holds the 4:3 field of view, as the game's video menu shows it.");
    const onScreen = !mouse.fovTyped ? now.fov : mouse.drawn;
    if (now.screen && onScreen !== null)
      lines.push(`On your ${screenText(now.screen)} you see ${onScreen.toFixed(1)}°.`);
    else if (!now.screen && !switchedUntyped)
      lines.push("The game works out how wide that is on your screen when it starts.");
  }
  if (switchedUntyped)
    lines.push(
      now.screen
        ? "Your view stays the same; only the way the game stores it changes."
        : `The launcher can't tell your screen size, so it can't keep your view the same. Type the field of view you want in ${
            mouse.fovMode === "hor_plus" ? "Hor+" : "Stretch"
          }.`,
    );
  return lines.map((l) => escape(l)).join(" ");
}

// The line on the folded field of view and mouse speeds: the values the
// boxes hold (the game's, or what was typed), "Hor+" in that mode, and
// "changed" when typed or switched.
function moreSummaryHtml(): string {
  const fov = mouse.fov.trim();
  const speed = mouse.turnSpeed.trim();
  const look = mouse.lookSpeed.trim();
  const mode = mouse.fovMode === "hor_plus" ? " (Hor+)" : mouse.fovModeTyped ? " (Stretch)" : "";
  const parts = [
    fov !== "" ? `Field of view ${fov}${mode}` : "",
    speed !== "" ? `mouse speed ${speed}` : "",
    look !== "" ? `up/down ${look}` : !mouse.lookSpeedTyped && speed !== "" ? "up/down same as left/right" : "",
  ].filter((p) => p !== "");
  const text = parts.join(", ");
  const changed = mouse.fovTyped || mouse.fovModeTyped || mouse.turnSpeedTyped || mouse.lookSpeedTyped;
  return `${escape(text.charAt(0).toUpperCase() + text.slice(1))}${
    changed ? `<span class="ut99-sens-more-changed">changed</span>` : ""
  }`;
}

// The mouse sensitivity card, shown with the installed game. `disabled` is
// the tab's own busy state.
export function mouseHtml(disabled: boolean): string {
  mouse.tabBusy = disabled;
  const dis = mouse.busy || disabled ? " disabled" : "";
  const applyDis = mouse.busy || disabled || mouse.refreshing ? " disabled" : "";
  const hide = (hidden: boolean): string => (hidden ? " hidden" : "");
  const tab = (w: Way, label: string): string => {
    const on = mouse.mode === w;
    return `<button type="button" role="tab" id="ut99-sens-tab-${w}" aria-controls="ut99-sens-panel-${w}" aria-selected="${on}" tabindex="${
      on ? 0 : -1
    }" data-ut99-mouse-ui="${w}">${label}</button>`;
  };
  const box = (label: string, id: string, attrs: string, value: string): string =>
    `<label>${label}<input id="${id}" type="number" ${attrs} value="${escape(value)}"${dis} /></label>`;
  return `
    <div id="ut99-mouse" class="ut99-card ut99-sens">
      <h3>Mouse sensitivity</h3>
      <div id="ut99-mouse-now">${nowHtml()}</div>
      <div class="ut99-sens-actions"${hide(mouse.open)}>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-cm"${dis}>Adjust sensitivity</button>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-ut4"${dis}>Match UT4</button>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-ut2004"${dis}>Match UT2004</button>
      </div>
      <div class="ut99-sens-editor"${hide(!mouse.open)}>
        <div class="ut99-sens-seg" role="tablist" aria-label="Set the sensitivity from">
          ${tab("cm", "UT99 sensitivity")}${tab("ut4", "Match UT4")}${tab("ut2004", "Match UT2004")}
        </div>
        <div id="ut99-sens-panel-cm" role="tabpanel" aria-labelledby="ut99-sens-tab-cm"${hide(mouse.mode !== "cm")}>
          <div class="controls ut99-sens-fields ut99-sens-linked">
            ${box("Mouse DPI", "ut99-dpi", `min="100" max="64000" step="50"`, mouse.dpi)}
            <div class="ut99-sens-pair" role="group" aria-label="Distance and game sensitivity, linked">
              ${box("cm / 360°", "ut99-cm360", `min="1" max="300" step="0.1"`, mouse.cm)}
              <span class="ut99-sens-link-mark" aria-hidden="true">⇄</span>
              ${box("Game sensitivity", "ut99-game-sens", `min="0.000001" max="10000" step="0.01"`, mouse.gameSens)}
            </div>
          </div>
          <div class="src ut99-sens-hint">Type the distance or the game sensitivity; the other one follows.</div>
          <div id="ut99-mouse-after-cm" class="ut99-sens-after">${mouse.after.cm}</div>
        </div>
        <div id="ut99-sens-panel-ut4" role="tabpanel" aria-labelledby="ut99-sens-tab-ut4"${hide(mouse.mode !== "ut4")}>
          <div class="controls ut99-sens-fields">
            ${box("UT4 sensitivity", "ut99-ut4-sens", `min="0.05" max="10" step="0.01"`, mouse.ut4Sensitivity)}
            ${box("UT4 field of view", "ut99-ut4-fov", `min="80" max="120" step="1" placeholder="100"`, mouse.ut4Fov)}
          </div>
          <div class="src ut99-sens-hint">Enter both as UT4's settings show them.</div>
          <div id="ut99-mouse-after-ut4" class="ut99-sens-after">${mouse.after.ut4}</div>
        </div>
        <div id="ut99-sens-panel-ut2004" role="tabpanel" aria-labelledby="ut99-sens-tab-ut2004"${hide(mouse.mode !== "ut2004")}>
          <div class="controls ut99-sens-fields ut99-sens-three">
            ${box("UT2004 sensitivity", "ut99-ut2004-sens", `min="0" max="10000" step="0.01"`, mouse.ut2004Sensitivity)}
            ${box("UT2004 field of view", "ut99-ut2004-fov", `min="80" max="170" step="1" placeholder="${UT2004_STOCK_FOV}"`, mouse.ut2004Fov)}
            ${box("UT2004 mouse speed", "ut99-ut2004-speed", `min="0" max="1000" step="0.1"`, mouse.ut2004Speed)}
          </div>
          <div class="src ut99-sens-hint">Enter your sensitivity and field of view from UT2004. Leave the mouse speed at ${UT2004_STOCK_SPEED} unless you changed it: it is the Speed= number of MouseX in UT2004's User.ini.</div>
          <div id="ut99-mouse-after-ut2004" class="ut99-sens-after">${mouse.after.ut2004}</div>
        </div>
        <details class="ut99-sens-more"${mouse.moreOpen ? " open" : ""}>
          <summary><span class="ut99-sens-more-title">Mouse speeds &amp; field of view</span><span id="ut99-mouse-more-sum" class="ut99-sens-more-sum">${moreSummaryHtml()}</span></summary>
          <div class="controls ut99-sens-fields ut99-sens-three">
            ${box("Mouse speed left/right", "ut99-speed-x", `min="0.001" max="1000" step="0.1"`, mouse.turnSpeed)}
            ${box("Mouse speed up/down", "ut99-speed-y", `min="-1000" max="1000" step="0.1"`, mouse.lookSpeed)}
            ${box("Field of view", "ut99-fov", fovAttrs(), mouse.fov)}
          </div>
          <div class="controls ut99-sens-fields">
            <label>Field of view mode<select id="ut99-fov-mode"${dis}>${(
              [
                ["stretch", "Stretch (default)"],
                ["hor_plus", "Hor+"],
              ] as const
            )
              .map(([v, label]) => `<option value="${v}"${mouse.fovMode === v ? " selected" : ""}>${label}</option>`)
              .join("")}</select></label>
          </div>
          <div id="ut99-fov-note" class="src ut99-sens-note">${fovNoteHtml()}</div>
          <div class="src ut99-sens-note">Apply sets the sensitivity together with this field of view and these mouse speeds. Boxes you leave as they are keep the game's values. A negative up/down speed turns up and down the other way.</div>
        </details>
        <div class="ut99-sens-buttons">
          <button type="button" data-ut99-mouse="apply"${applyDis}>Apply sensitivity</button>
          <button type="button" class="ut99-secondary" id="ut99-mouse-done" data-ut99-mouse-ui="done">${hasEdits() ? "Cancel" : "Done"}</button>
        </div>
      </div>
      <div id="ut99-mouse-error">${mouse.readError}</div>
      ${resultHtml("mouse")}
    </div>`;
}

// Redraw the card's text and the controls' disabled state, leaving the
// inputs (and what has focus) alone. The tabs and Done stay usable while a
// change runs; Apply also waits while a read is on its way. Done reads
// Cancel while something typed is not applied.
function drawMouseParts(): void {
  const parts: [string, string][] = [
    ["ut99-mouse-now", nowHtml()],
    ...WAYS.map((w): [string, string] => [`ut99-mouse-after-${w}`, mouse.after[w]]),
    ["ut99-mouse-error", mouse.readError],
    ["ut99-mouse-more-sum", moreSummaryHtml()],
    ["ut99-fov-note", fovNoteHtml()],
  ];
  parts.forEach(([id, html]) => {
    const el = document.getElementById(id);
    if (el) el.innerHTML = html;
  });
  const done = document.getElementById("ut99-mouse-done");
  const label = hasEdits() ? "Cancel" : "Done";
  if (done && done.textContent !== label) done.textContent = label;
  const off = mouse.busy || mouse.tabBusy;
  document
    .querySelectorAll<HTMLInputElement | HTMLButtonElement | HTMLSelectElement>(
      "#ut99-mouse input, #ut99-mouse select, #ut99-mouse [data-ut99-mouse]",
    )
    .forEach((el) => (el.disabled = off || (el.dataset.ut99Mouse === "apply" && mouse.refreshing)));
  // The field of view box takes what the game takes in the editor's mode.
  const fovBoxEl = document.getElementById("ut99-fov") as HTMLInputElement | null;
  if (fovBoxEl) fovBoxEl.min = mouse.fovMode === "hor_plus" ? "1" : "80";
}

// The field of view box's limits: Stretch 80 to 130 (the angle on screen);
// Hor+ up to 130 (the 4:3 angle, which may be under 80 on a wide screen;
// the backend checks the angle on screen).
function fovAttrs(): string {
  return `min="${mouse.fovMode === "hor_plus" ? 1 : 80}" max="130" step="1"`;
}

// Send `way`'s Apply. A change that went through hides every After line
// (and drops previews still on their way) until the player types again,
// and retires what was typed: every box then shows what the file holds now,
// the one filled in from the other too. A refused one reads the game's
// values again: it may have been refused because the game changed them
// since they were shown.
async function change(way: Way): Promise<void> {
  if (mouse.busy || mouse.refreshing) return;
  readBoxes();
  const req = mouseRequest(way, mouse, mouse.status?.basis ?? null);
  startUt99Action();
  if (typeof req === "string") {
    showResult("mouse", `<span class="warn">${escape(req)}</span>`);
    return drawMouseParts();
  }
  mouse.busy = true;
  drawMouseParts();
  ++mouseRead;
  let refused = false;
  try {
    const call = applyCall(req);
    const c = await invoke<Ut99MouseChange>(call.command, call.args);
    mouse.last = null;
    mouse.fovTyped = false;
    mouse.fovModeTyped = false;
    mouse.turnSpeedTyped = false;
    mouse.lookSpeedTyped = false;
    if (way === "ut4") mouse.ut4Kept = { sensitivity: mouse.ut4Sensitivity, fov: mouse.ut4Fov };
    if (way === "ut2004")
      mouse.ut2004Kept = { sensitivity: mouse.ut2004Sensitivity, fov: mouse.ut2004Fov, speed: mouse.ut2004Speed };
    keep(c.status);
    flashResult("mouse", `<span class="ok">${escape(c.message)}</span>`);
    clearTimeout(timers.dpi);
    timers.dpi = undefined;
    clearTimeout(timers.shared);
    WAYS.forEach((w) => {
      ++previewGen[w];
      clearTimeout(timers[w]);
      mouse.after[w] = "";
    });
  } catch (err) {
    refused = true;
    showResult("mouse", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    mouse.busy = false;
  }
  drawMouseParts();
  if (refused) void readNow();
}
