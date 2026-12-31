// ---- UT4 Settings: mouse sensitivity calculator, on the page --------------
//
// Draws ut4-mouse.ts's card into #ut4-mouse and keeps its boxes in step as
// the player types. It reads and writes no game file and calls no command:
// the only thing kept is the DPI, in localStorage like the UT2004 tab's.

import "./ut4-mouse.css";
import {
  isOtherGame,
  keptAfter,
  OTHER_GAMES,
  refillUt4,
  ut4MenuNote,
  ut4MouseHtml,
  type Kept,
  type Ut4Boxes,
} from "./ut4-mouse";
import { typed } from "./ut2004-mouse";

const DPI_KEY = "ncp-ut4-dpi";
// The UT2004 tab's key: a DPI typed there fills this card the first time.
const UT2004_DPI_KEY = "ncp-ut2004-dpi";

const NAMES = ["dpi", "cm", "sensitivity", "fov", "game", "other", "otherFov", "otherSpeed"] as const;
type BoxEl = HTMLInputElement | HTMLSelectElement;

let kept: Kept = null;

function retype(form: HTMLFormElement, name: string): void {
  const el = (n: string): BoxEl => form.elements.namedItem(n) as BoxEl;
  // A newly picked game starts from its own stock mouse speed.
  const game = el("game").value;
  if (name === "game" && isOtherGame(game)) el("otherSpeed").value = OTHER_GAMES[game].stockSpeed;
  const boxes = Object.fromEntries(NAMES.map((n) => [n, el(n).value])) as unknown as Ut4Boxes;
  kept = keptAfter(name, kept, boxes);
  const now = refillUt4(boxes, name, kept);
  for (const n of NAMES) if (n !== name && now[n] !== boxes[n]) el(n).value = now[n];

  const note = form.querySelector<HTMLElement>("[data-ut4-mouse-note]");
  if (note) {
    note.textContent = ut4MenuNote(now.sensitivity);
    note.hidden = note.textContent === "";
  }
  const copy = form.querySelector<HTMLButtonElement>("[data-ut4-mouse-copy]");
  if (copy) {
    const ready = !Number.isNaN(typed(now.sensitivity));
    copy.dataset.copy = ready ? now.sensitivity.trim().replace(",", ".") : "";
    copy.disabled = !ready;
  }
  if (name === "dpi" && !Number.isNaN(typed(boxes.dpi))) localStorage.setItem(DPI_KEY, boxes.dpi.trim());
}

// Draws the card once; later calls do nothing, so what was typed stays.
export function initUt4Mouse(): void {
  const host = document.getElementById("ut4-mouse");
  if (!host || host.querySelector("form")) return;
  host.innerHTML = ut4MouseHtml();
  const form = host.querySelector<HTMLFormElement>("form");
  if (!form) return;
  (form.elements.namedItem("dpi") as HTMLInputElement).value =
    localStorage.getItem(DPI_KEY) ?? localStorage.getItem(UT2004_DPI_KEY) ?? "";
  form.addEventListener("submit", (e) => e.preventDefault());
  const onType = (e: Event): void => {
    const name = (e.target as BoxEl | null)?.name;
    if (name && (NAMES as readonly string[]).includes(name)) retype(form, name);
  };
  form.addEventListener("input", onType);
  form.addEventListener("change", onType);
}
