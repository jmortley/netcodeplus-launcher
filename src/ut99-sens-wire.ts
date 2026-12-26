// ---- UT99 tab: what the mouse sensitivity card sends ----------------------
//
// The request of ut99-sens.ts's Apply and preview, built here without the
// page so tests/wire can check it.

// Mirrors src-tauri ut99::mouse::Ut99MouseBasis: what the boxes the player
// did not type in were filled from. Opaque; sent back with a change.
export interface Ut99MouseBasis {
  values: string;
  dpi: number | null;
}

// Mirrors ncp_host ut99::mouse::FovMode: the field of view mode (FOVFix).
export type FovMode = "stretch" | "hor_plus";

// Mirrors src-tauri ut99::mouse::Ut99MouseShared: the shared boxes the
// player typed in; null keeps the file's value. `mode` is the field of view
// mode the editor shows (the file's unless the player switched it).
export interface Ut99MouseShared {
  fov: number | null;
  turnSpeed: number | null;
  lookSpeed: number | null;
  mode: FovMode | null;
}

// The field of view values of src-tauri ut99::mouse::Ut99MouseNow the field
// of view box is filled from.
export interface FovReading {
  mode: FovMode;
  // The number the game's video menu shows in the file's mode.
  menu_fov: number;
  // The number after a switch to the other mode that keeps the picture;
  // null when the screen size is not known (the picture can't be kept).
  flip_fov: number | null;
}

// What the field of view box shows, not typed in, with the editor in
// `mode`: the file's number in its own mode; after a switch, the number that
// keeps the picture, at two decimals (`89.73`, `106`), or nothing when the
// screen size is not known (the player types the number; a switch alone is
// refused). Switching back shows the file's number exactly again.
export function fovBox(now: FovReading, mode: FovMode): string {
  if (mode === now.mode) return String(now.menu_fov);
  return now.flip_fov === null ? "" : String(Number(now.flip_fov.toFixed(2)));
}

// The editor's ways, in the order of its tabs: the distance (or the game's
// sensitivity), UT4, or UT2004.
export const WAYS = ["cm", "ut4", "ut2004"] as const;
export type Way = (typeof WAYS)[number];

// The way a key moves to in the tab list from `way`: the arrows to the one
// beside it (staying at either end), Home and End to the first and last;
// null for any other key.
export function wayForKey(way: Way, key: string): Way | null {
  const i = WAYS.indexOf(way);
  switch (key) {
    case "ArrowLeft":
      return WAYS[Math.max(i - 1, 0)];
    case "ArrowRight":
      return WAYS[Math.min(i + 1, WAYS.length - 1)];
    case "Home":
      return WAYS[0];
    case "End":
      return WAYS[WAYS.length - 1];
    default:
      return null;
  }
}

// What Apply sends: a distance, a UT4 or UT2004 sensitivity, or the game's
// own sensitivity.
export type Command = Way | "game";
export const COMMANDS: Record<Command, { set: string; preview: string }> = {
  cm: { set: "ut99_set_mouse", preview: "ut99_preview_mouse" },
  ut4: { set: "ut99_mouse_from_ut4", preview: "ut99_preview_mouse_from_ut4" },
  ut2004: { set: "ut99_mouse_from_ut2004", preview: "ut99_preview_mouse_from_ut2004" },
  game: { set: "ut99_set_game_sensitivity", preview: "ut99_preview_game_sensitivity" },
};

// UT2004's own values (its DefUser.ini): the mouse speed its box starts
// with, and the field of view an empty box stands for.
export const UT2004_STOCK_SPEED = "2";
export const UT2004_STOCK_FOV = 90;

// What the card's boxes hold and which of them the player typed in since
// the last Apply that went through (ut99-sens.ts's `mouse`).
export interface MouseBoxes {
  dpi: string;
  cm: string;
  gameSens: string;
  ut4Sensitivity: string;
  ut4Fov: string;
  ut2004Sensitivity: string;
  ut2004Fov: string;
  ut2004Speed: string;
  fov: string;
  turnSpeed: string;
  lookSpeed: string;
  // Which of the distance and Game sensitivity boxes was typed in last.
  last: "cm" | "sens" | null;
  fovTyped: boolean;
  turnSpeedTyped: boolean;
  lookSpeedTyped: boolean;
  // The field of view mode the editor shows (null before the first
  // reading), and whether the player switched it.
  fovMode: FovMode | null;
  fovModeTyped: boolean;
}

export interface MouseRequest {
  command: Command;
  args: Record<string, unknown>;
  shown: Ut99MouseBasis | null;
}

// The largest DPI the backend can hold (an unsigned 32-bit number).
const DPI_MAX = 4294967295;

// The DPI box as a whole number the backend can hold, or null.
export function dpiOf(text: string): number | null {
  const n = Number(text.trim());
  return text.trim() !== "" && Number.isInteger(n) && n > 0 && n <= DPI_MAX ? n : null;
}

function typedNumber(text: string): number | null {
  const n = Number(text.trim());
  return text.trim() !== "" && Number.isFinite(n) ? n : null;
}

// A shared box's value to send: null when the player did not type in it or
// emptied it (the game's own stays), else the number, or `bad` when it is
// not one.
function sharedValue(typed: boolean, text: string): number | null | "bad" {
  if (!typed || text.trim() === "") return null;
  return typedNumber(text) ?? "bad";
}

// What `way`'s Apply sends with the boxes `m` and the basis they were
// filled from, or why it can't be sent. The preview uses the same, so it
// refuses in the same words. The field of view and each mouse speed go only
// when the player typed them: otherwise the game's own stay. The field of
// view mode the editor shows always goes; a switch with the field of view
// box left as shown keeps the picture (the backend works the number out).
// The distance way sends the distance (typed, or as shown) unless the Game
// sensitivity box was typed in last; then it sends that sensitivity.
// `shown` is the basis of the boxes the change rests on that the player did
// not type in, sent with the change only; with the distance as shown it
// carries the DPI that distance was worked out at, none with the DPI box
// empty.
export function mouseRequest(way: Way, m: MouseBoxes, basis: Ut99MouseBasis | null): MouseRequest | string {
  const fov = sharedValue(m.fovTyped, m.fov);
  const turnSpeed = sharedValue(m.turnSpeedTyped, m.turnSpeed);
  const lookSpeed = sharedValue(m.lookSpeedTyped, m.lookSpeed);
  if (fov === "bad") return "Type your field of view.";
  if (turnSpeed === "bad") return "Type your mouse speed left/right.";
  if (lookSpeed === "bad") return "Type your mouse speed up/down.";
  const shared: Ut99MouseShared = { fov, turnSpeed, lookSpeed, mode: m.fovMode };
  // A box the player did not type in shows the file's value, or one filled
  // in from it: the change rests on the basis. On the distance way that is
  // also the box not sent (filled in from the other one), when it shows a
  // value.
  const sendsSens = m.last === "sens";
  const other = sendsSens ? m.cm : m.gameSens;
  const rests =
    !m.fovTyped ||
    !m.turnSpeedTyped ||
    !m.lookSpeedTyped ||
    !m.fovModeTyped ||
    (way === "cm" && (m.last === null || other.trim() !== ""));
  // The distance box left as shown is the turn at the DPI it was read at.
  const shownTurn = way === "cm" && m.last === null;
  const shown = basis && rests ? { values: basis.values, dpi: shownTurn ? basis.dpi : null } : null;
  if (way === "ut4") {
    const sensitivity = typedNumber(m.ut4Sensitivity);
    const ut4Fov = typedNumber(m.ut4Fov) ?? (m.ut4Fov.trim() === "" ? 100 : null);
    if (sensitivity === null) return "Type your UT4 sensitivity.";
    if (ut4Fov === null) return "Type your UT4 field of view.";
    return { command: "ut4", args: { sensitivity, fov: ut4Fov, dpi: dpiOf(m.dpi), shared }, shown };
  }
  if (way === "ut2004") {
    const sensitivity = typedNumber(m.ut2004Sensitivity);
    const ut2004Fov = typedNumber(m.ut2004Fov) ?? (m.ut2004Fov.trim() === "" ? UT2004_STOCK_FOV : null);
    const speed = typedNumber(m.ut2004Speed);
    if (sensitivity === null) return "Type your UT2004 sensitivity.";
    if (ut2004Fov === null) return "Type your UT2004 field of view.";
    if (speed === null) return "Type your UT2004 mouse speed.";
    return { command: "ut2004", args: { sensitivity, fov: ut2004Fov, speed, dpi: dpiOf(m.dpi), shared }, shown };
  }
  if (sendsSens) {
    const sensitivity = typedNumber(m.gameSens);
    if (sensitivity === null) return "Type the game's sensitivity.";
    return { command: "game", args: { sensitivity, dpi: dpiOf(m.dpi), shared }, shown };
  }
  const dpi = dpiOf(m.dpi);
  // An untouched distance box sends no distance: the backend keeps the turn
  // the file gives when it reads it, exactly, outside the typed limits too.
  const typedCm = m.last === "cm";
  const cm360 = typedCm ? typedNumber(m.cm) : null;
  // That turn needs no DPI: with the DPI box empty none is sent, and the
  // change rests on no turn shown at a DPI.
  if (!typedCm && m.dpi.trim() === "")
    return { command: "cm", args: { dpi: null, cm360: null, shared }, shown: shown && { ...shown, dpi: null } };
  if (dpi === null) return "Type your mouse DPI as a whole number.";
  if (typedCm ? cm360 === null : m.cm.trim() === "") return "Type the centimetres for a full turn.";
  return { command: "cm", args: { dpi, cm360, shared }, shown };
}

// `way`'s preview has something to show: the box it sends holds a value,
// or, on the distance way with neither linked box typed in, a shared box
// was typed in (the turn the file gives is kept, with or without a DPI).
export function previewWanted(way: Way, m: MouseBoxes): boolean {
  const distance = m.last === "sens" ? m.gameSens : m.cm;
  const field = { cm: distance, ut4: m.ut4Sensitivity, ut2004: m.ut2004Sensitivity }[way];
  if (field.trim() !== "") return true;
  return way === "cm" && m.last === null && (m.fovTyped || m.turnSpeedTyped || m.lookSpeedTyped || m.fovModeTyped);
}

// The game's values read now differ from those read before, so an After
// line worked out against the old ones shows a stale Before.
export function nowChanged(before: unknown, now: unknown): boolean {
  return JSON.stringify(before ?? null) !== JSON.stringify(now ?? null);
}

// The command and arguments Apply sends for `req`: the preview's arguments
// and the basis.
export function applyCall(req: MouseRequest): { command: string; args: Record<string, unknown> } {
  return { command: COMMANDS[req.command].set, args: { ...req.args, shown: req.shown } };
}
