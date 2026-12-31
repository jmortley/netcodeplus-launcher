// ---- UT4 Settings: mouse sensitivity calculator ---------------------------
//
// Arithmetic and markup only, no DOM (ut4-mouse-card.ts wires it up). UT4
// keeps its sensitivity in the player's profile, which the launcher does not
// write, so the card only works a number out: the player types it into UT4
// under Settings, Controls, "Mouse Sensitivity (0-10)".
//
// The formulas are the ones of ut2004-mouse.ts and crates/host/src/sens.rs.
// UT4's agrees with its own code: the menu number is 100 times the mouse
// axis sensitivity (SUTControlSettingsDialog.cpp), the engine multiplies a
// count by that and by 0.01111 times the field of view (PlayerInput.cpp),
// and UT4 turns 2 degrees per unit (InputYawScale=2 in DefaultGame.ini).

import { CM_PER_INCH, round, typed, ut2004Turn, ut4Turn } from "./ut2004-mouse.js";

// Degrees per mouse count in UT99: 32 * 0.2 * 0.24 * 0.01111 view units per
// count at sensitivity, field of view and speed 1, with 65536 units a turn.
export const ut99Turn = (sensitivity: number, fov: number, speed: number): number =>
  (360 / 65536) * 32 * 0.2 * 0.24 * 0.01111 * fov * speed * sensitivity;

// The games a sensitivity can be matched from, with the `Speed=` their own
// `MouseX` binding ships with.
export const OTHER_GAMES = {
  ut99: { name: "UT99", stockSpeed: "6", turn: ut99Turn },
  ut2004: { name: "UT2004", stockSpeed: "2", turn: ut2004Turn },
} as const;
export type OtherGame = keyof typeof OTHER_GAMES;
export const isOtherGame = (game: string): game is OtherGame => game === "ut99" || game === "ut2004";

// UT4's default field of view (`ConfigDefaultFOV`).
export const UT4_STOCK_FOV = "100";
// What UT4's settings menu takes: its box refuses a number above 10, and OK
// saves nothing below 0.05.
export const UT4_MENU_MIN = 0.05;
export const UT4_MENU_MAX = 10;

// The card's boxes, as text.
export interface Ut4Boxes {
  dpi: string;
  cm: string;
  sensitivity: string;
  fov: string;
  game: string;
  other: string;
  otherFov: string;
  otherSpeed: string;
}

// The boxes of the other game; typing in one matches its sensitivity.
export const OTHER_BOXES: readonly string[] = ["game", "other", "otherFov", "otherSpeed"];

// What stays put when another box changes: the distance, the UT4
// sensitivity, or the other game's sensitivity (whichever was typed last).
export type Kept = "cm" | "sensitivity" | "other" | null;

// Degrees per count in the other game, NaN until its three boxes are typed.
function otherTurn(b: Ut4Boxes): number {
  if (!isOtherGame(b.game)) return NaN;
  return OTHER_GAMES[b.game].turn(typed(b.other), typed(b.otherFov), typed(b.otherSpeed));
}

// What `kept` becomes after the player typed in `box` of `b`. The other
// game takes over only once its three boxes hold numbers: picking a game or
// typing one of the three must not let go of a distance typed before.
export function keptAfter(box: string, kept: Kept, b: Ut4Boxes): Kept {
  if (box === "cm" || box === "sensitivity") return box;
  return OTHER_BOXES.includes(box) && !Number.isNaN(otherTurn(b)) ? "other" : kept;
}

// The boxes after the player typed in `box`, with `kept` as `keptAfter`
// gives it. The kept one stays and the rest follow; with nothing typed yet,
// a new field of view keeps the distance shown. A box that can't be worked
// out (a number missing) is left as it is, or emptied if it is the distance.
export function refillUt4(b: Ut4Boxes, box: string, kept: Kept): Ut4Boxes {
  const [dpi, fov] = [typed(b.dpi), typed(b.fov)];
  const withCm = (s: Ut4Boxes): Ut4Boxes => ({
    ...s,
    cm: round((360 * CM_PER_INCH) / (dpi * ut4Turn(typed(s.sensitivity), fov)), 2),
  });
  if (kept === "other") {
    const same = round(otherTurn(b) / ut4Turn(1, fov), 6);
    return same ? withCm({ ...b, sensitivity: same }) : b;
  }
  const keepsDistance = kept === "cm" || (kept === null && box === "fov");
  if (!keepsDistance || Number.isNaN(typed(b.cm))) return withCm(b);
  const same = round((360 * CM_PER_INCH) / (dpi * typed(b.cm) * ut4Turn(1, fov)), 6);
  return same ? { ...b, sensitivity: same } : b;
}

// What to tell the player about a sensitivity UT4's menu won't take; "" for
// one it takes, and for a box that holds no number.
export function ut4MenuNote(sensitivity: string): string {
  const s = typed(sensitivity);
  if (s > UT4_MENU_MAX)
    return `UT4's menu stops at ${UT4_MENU_MAX}, so it can't take this number. A higher mouse DPI brings it down.`;
  if (s < UT4_MENU_MIN)
    return `UT4 saves nothing below ${UT4_MENU_MIN}, so it can't take this number. A lower mouse DPI brings it up.`;
  return "";
}

// The card. Every value is a constant of this file: nothing typed, read
// from a file or sent by a server goes into the markup.
export function ut4MouseHtml(): string {
  const box = (name: string, label: string, value = ""): string =>
    `<label>${label}<input type="text" inputmode="decimal" autocomplete="off" name="${name}" value="${value}" /></label>`;
  const games = Object.entries(OTHER_GAMES)
    .map(([id, g]) => `<option value="${id}">${g.name}</option>`)
    .join("");
  return `<form id="ut4-mouse-form" class="controls" autocomplete="off">
      <p class="src">Type your DPI, then a distance or a sensitivity: the other one follows. Nothing on your PC is changed. Type the sensitivity into UT4 under <strong>Settings → Controls → Mouse Sensitivity</strong>.</p>
      <div class="ut4-mouse-grid">
        ${box("dpi", "Mouse DPI")}
        ${box("cm", "Distance for a full turn (cm)")}
        ${box("sensitivity", "UT4 sensitivity")}
        ${box("fov", "UT4 field of view", UT4_STOCK_FOV)}
      </div>
      <div class="warn" data-ut4-mouse-note hidden></div>
      <div class="discord-btns">
        <button type="button" data-copy="" data-ut4-mouse-copy disabled>Copy sensitivity</button>
      </div>
      <details>
        <summary>Match my UT99 or UT2004 sensitivity</summary>
        <div class="ut4-mouse-grid">
          <label>Game<select name="game">${games}</select></label>
          ${box("other", "Its sensitivity")}
          ${box("otherFov", "Its field of view")}
          ${box("otherSpeed", "Its mouse speed left/right", OTHER_GAMES.ut99.stockSpeed)}
        </div>
        <p class="src">Type them as that game has them: the launcher's UT99 and UT2004 tabs show all three under Mouse sensitivity. The UT4 sensitivity above then gives the same turn.</p>
      </details>
    </form>`;
}
