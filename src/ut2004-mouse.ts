// ---- UT2004 tab: mouse sensitivity arithmetic ------------------------------
//
// The formulas and constants are those of the converter at
// https://sens.alde.dev/ (its functions `Te` for UT2k4 and `ze` for UT4).
// UT2004's own code gives the same turn to within 0.1%: 32 * 0.2 * 0.01111
// view units per count (`PlayerInput.uc`, `UpdateRotation`), 65536 a turn.

export const CM_PER_INCH = 2.54;

// Degrees per mouse count.
export const ut2004Turn = (sensitivity: number, fov: number, speed: number): number =>
  0.07027132539528 * (speed / 2) * 0.01111 * fov * sensitivity;
export const ut4Turn = (sensitivity: number, fov: number): number => 0.01 * 0.02222 * fov * sensitivity;

// The editor's boxes, as text.
export interface MouseBoxes {
  dpi: string;
  cm: string;
  sensitivity: string;
  fov: string;
  speed: string;
  ut4: string;
  ut4fov: string;
}

// A typed number above 0, with a comma or a point; NaN otherwise.
export function typed(text: string): number {
  const t = text.trim().replace(",", ".");
  const n = t === "" ? NaN : Number(t);
  return Number.isFinite(n) && n > 0 ? n : NaN;
}

export const round = (n: number, digits: number): string => (Number.isFinite(n) ? String(Number(n.toFixed(digits))) : "");

// The boxes after the player typed in `box`. Of the distance and the
// sensitivity, the one typed last (`kept`) stays and the other follows; with
// neither typed, a new field of view or speed keeps the distance shown.
export function refill(b: MouseBoxes, box: string, kept: "cm" | "sensitivity" | null): MouseBoxes {
  const [dpi, fov, speed] = [typed(b.dpi), typed(b.fov), typed(b.speed)];
  const cm = (sensitivity: number): string =>
    round((360 * CM_PER_INCH) / (dpi * ut2004Turn(sensitivity, fov, speed)), 2);
  const withCm = (s: MouseBoxes): MouseBoxes => ({ ...s, cm: cm(typed(s.sensitivity)) });
  if (box === "ut4" || box === "ut4fov") {
    const same = round(ut4Turn(typed(b.ut4), typed(b.ut4fov)) / ut2004Turn(1, fov, speed), 6);
    return same ? withCm({ ...b, sensitivity: same }) : b;
  }
  const keepsDistance = kept === "cm" || (kept === null && (box === "fov" || box === "speed"));
  if (!keepsDistance || Number.isNaN(typed(b.cm))) return withCm(b);
  const same = round((360 * CM_PER_INCH) / (dpi * typed(b.cm) * ut2004Turn(1, fov, speed)), 6);
  return same ? { ...b, sensitivity: same } : b;
}
