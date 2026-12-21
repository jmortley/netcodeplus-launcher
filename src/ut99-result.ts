// ---- UT99 tab: results ----------------------------------------------------
//
// A result says what just happened because of something the player did in
// the tab (an install done, an import undone, a refusal). Every result in
// the tab is kept here and nowhere else, in memory only: it is shown until
// the player starts the next action that produces one (startUt99Action), or
// until the launcher is closed. Nothing here is saved, so no result is ever
// shown again after the launcher is started anew.
//
// A confirmation of a single setting ("✓ Saved") is a flash: it goes by
// itself after FLASH_MS, and at once when the player touches a control in
// the tab. A failure is never a flash.
//
// Each place has its own holder element; the markup comes from resultHtml,
// and a result that is set or cleared is written into its holder at once,
// so a redraw of the tab can neither bring back a result that is gone nor
// cut one short.

export type Ut99ResultPlace =
  | "tab"
  | "recovered"
  | "video"
  | "mouse"
  | "import"
  | "backups"
  | "profiles"
  | "check"
  | "checkNotice"
  | "trainer"
  | "verify"
  | "build"
  | "restore"
  | "performance"
  | "log";

// The holder of each place. The older ids are kept: the stylesheets use them.
const HOLDER: Record<Ut99ResultPlace, string> = {
  tab: "ut99-msg",
  recovered: "ut99-recovered",
  video: "ut99-video-feedback",
  mouse: "ut99-mouse-msg",
  import: "ut99-import-msg",
  backups: "ut99-backups-msg",
  profiles: "ut99-profiles-msg",
  check: "ut99-check-msg",
  checkNotice: "ut99-check-notice",
  trainer: "ut99-trainer-msg",
  verify: "ut99-verify-msg",
  build: "ut99-option-build-msg",
  restore: "ut99-option-restore-msg",
  performance: "ut99-option-performance-msg",
  log: "ut99-log-msg",
};

// How long a flash is shown.
export const FLASH_MS = 3000;

// What each place shows (already escaped HTML).
const shown = new Map<Ut99ResultPlace, string>();
// The timer of each place that shows a flash.
const flashes = new Map<Ut99ResultPlace, number>();

let wired = false;

function write(place: Ut99ResultPlace): void {
  const el = document.getElementById(HOLDER[place]);
  if (el) el.innerHTML = shown.get(place) ?? "";
}

function stopFlash(place: Ut99ResultPlace): void {
  const timer = flashes.get(place);
  if (timer === undefined) return;
  window.clearTimeout(timer);
  flashes.delete(place);
}

// The holder of `place`, with what it shows now. `cls`: the holder's class.
export function resultHtml(place: Ut99ResultPlace, cls = ""): string {
  return `<div id="${HOLDER[place]}" class="ut99-result${cls ? ` ${cls}` : ""}" role="status">${shown.get(place) ?? ""}</div>`;
}

// What `place` shows now ("" for nothing).
export function resultOf(place: Ut99ResultPlace): string {
  return shown.get(place) ?? "";
}

// Show `html` (already escaped) at `place` until the next action.
export function showResult(place: Ut99ResultPlace, html: string): void {
  stopFlash(place);
  if (html) shown.set(place, html);
  else shown.delete(place);
  write(place);
}

// Show `html` at `place` for FLASH_MS, or until a control is touched.
export function flashResult(place: Ut99ResultPlace, html: string): void {
  showResult(place, html);
  flashes.set(
    place,
    window.setTimeout(() => {
      flashes.delete(place);
      shown.delete(place);
      write(place);
    }, FLASH_MS),
  );
}

// Take the result at `place` away.
export function clearResult(place: Ut99ResultPlace): void {
  showResult(place, "");
}

// The player started an action that produces a result: every result shown
// so far goes.
export function startUt99Action(): void {
  for (const place of [...shown.keys()]) clearResult(place);
}

function clearFlashes(): void {
  for (const place of [...flashes.keys()]) clearResult(place);
}

// Keys that only move the focus or hold a modifier do not touch a control.
const NOT_A_TOUCH: Record<string, true> = { Tab: true, Shift: true, Control: true, Alt: true, Meta: true, CapsLock: true };
const CONTROL = "button, input, select, textarea, summary, label, a, [role='tab']";

// A press on a control in the tab, or a key typed into one, ends every
// flash. Called once with the tab's view.
export function initUt99Results(view: HTMLElement): void {
  if (wired) return;
  wired = true;
  view.addEventListener(
    "pointerdown",
    (ev) => {
      if ((ev.target as HTMLElement | null)?.closest(CONTROL)) clearFlashes();
    },
    true,
  );
  view.addEventListener(
    "keydown",
    (ev) => {
      if (!NOT_A_TOUCH[ev.key] && (ev.target as HTMLElement | null)?.closest(CONTROL)) clearFlashes();
    },
    true,
  );
}

// ---- UT99 tab: Repair requests ---------------------------------------------

// One Repair request: the player's answers (`args`) and, when it continues
// a question asked after this Repair made a settings backup (`made.taken`),
// that backup's id. The backend uses that backup, and tells it, only for
// the request that carries it; a Repair of its own sends null.
export function repairRequest<A extends object>(args: A, made: { taken: string | null }): A & { taken: string | null } {
  return { ...args, taken: made.taken };
}
