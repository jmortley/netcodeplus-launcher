// The DPI Apply sensitivity sends: where the DPI is optional, one the
// backend can't hold goes as none; where it is needed, the tab refuses.
// The field of view box and mode: what the box shows from the reading the
// backend sends (mouse-status.json, written by its tests_wire test), and
// what a switch of mode sends. What Match UT2004 sends (mouse-ut2004.json,
// read by the backend's tests_wire as the commands read it).

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  applyCall,
  COMMANDS,
  dpiOf,
  fovBox,
  mouseRequest,
  nowChanged,
  previewWanted,
  WAYS,
  wayForKey,
  type FovReading,
  type MouseBoxes,
  type Ut99MouseBasis,
} from "../../src/ut99-sens-wire.js";

const basis: Ut99MouseBasis = { values: "MouseSensitivity=3|DefaultFOV=100|MouseX=1|MouseY=1", dpi: null };

const boxes = (b: Partial<MouseBoxes>): MouseBoxes => ({
  dpi: "",
  cm: "",
  gameSens: "3",
  ut4Sensitivity: "",
  ut4Fov: "",
  ut2004Sensitivity: "",
  ut2004Fov: "",
  ut2004Speed: "2",
  fov: "100",
  turnSpeed: "1",
  lookSpeed: "1",
  last: null,
  fovTyped: false,
  turnSpeedTyped: false,
  lookSpeedTyped: false,
  fovMode: "stretch",
  fovModeTyped: false,
  ...b,
});

const tooBig = "5000000000";

test("a DPI too big to send is none", () => {
  assert.equal(dpiOf(tooBig), null);
  assert.equal(dpiOf("4294967295"), 4294967295);
  assert.equal(dpiOf("4294967296"), null);
  assert.equal(dpiOf("1600"), 1600);
});

test("the game's sensitivity and Match UT4 send no DPI for one too big", () => {
  const game = mouseRequest("cm", boxes({ dpi: tooBig, gameSens: "3", last: "sens" }), basis);
  assert.equal(typeof game, "object", String(game));
  if (typeof game !== "string") assert.equal(game.args.dpi, null);
  const ut4 = mouseRequest("ut4", boxes({ dpi: tooBig, ut4Sensitivity: "1", ut4Fov: "100" }), basis);
  assert.equal(typeof ut4, "object", String(ut4));
  if (typeof ut4 !== "string") assert.equal(ut4.args.dpi, null);
});

const ut2004 = JSON.parse(readFileSync("tests/wire/mouse-ut2004.json", "utf8")) as {
  basis: Ut99MouseBasis;
  cases: { name: string; boxes: MouseBoxes; preview: unknown; apply: unknown }[];
};

test("Match UT2004 previews and applies the three UT2004 boxes, the shared boxes only when typed", () => {
  for (const c of ut2004.cases) {
    assert.equal(previewWanted("ut2004", c.boxes), true, c.name);
    const req = mouseRequest("ut2004", c.boxes, ut2004.basis);
    assert.equal(typeof req, "object", `${c.name}: ${String(req)}`);
    if (typeof req === "string") continue;
    assert.deepEqual({ command: COMMANDS[req.command].preview, args: req.args }, c.preview, c.name);
    assert.deepEqual(applyCall(req), c.apply, c.name);
  }
});

test("Match UT2004 names the box that holds no number", () => {
  const filled = { ut2004Sensitivity: "1.25", ut2004Fov: "100", ut2004Speed: "2" };
  const why = (b: Partial<MouseBoxes>): unknown => mouseRequest("ut2004", boxes({ ...filled, ...b }), basis);
  assert.equal(why({ ut2004Sensitivity: "" }), "Type your UT2004 sensitivity.");
  assert.equal(why({ ut2004Fov: "wide" }), "Type your UT2004 field of view.");
  assert.equal(why({ ut2004Speed: "" }), "Type your UT2004 mouse speed.");
  // Nothing to preview until a sensitivity is typed.
  assert.equal(previewWanted("ut2004", boxes({})), false);
});

test("the arrow keys reach each way of the editor and stop at the ends", () => {
  assert.deepEqual(WAYS.map((w) => wayForKey(w, "ArrowRight")), ["ut4", "ut2004", "ut2004"]);
  assert.deepEqual(WAYS.map((w) => wayForKey(w, "ArrowLeft")), ["cm", "cm", "ut4"]);
  assert.deepEqual([wayForKey("ut4", "Home"), wayForKey("ut4", "End"), wayForKey("ut4", "Tab")], ["cm", "ut2004", null]);
});

test("a typed distance with a DPI too big is refused in the tab", () => {
  assert.equal(
    mouseRequest("cm", boxes({ dpi: tooBig, cm: "30", last: "cm" }), basis),
    "Type your mouse DPI as a whole number.",
  );
});

test("a typed distance needs a DPI; an untouched one with the DPI box empty does not", () => {
  assert.equal(mouseRequest("cm", boxes({ cm: "30", last: "cm" }), basis), "Type your mouse DPI as a whole number.");
  for (const shared of [{ fovTyped: true, fov: "110" }, { turnSpeedTyped: true, turnSpeed: "2" }, { lookSpeedTyped: true, lookSpeed: "-1" }]) {
    const req = mouseRequest("cm", boxes(shared), basis);
    assert.equal(typeof req, "object", String(req));
    if (typeof req === "string") continue;
    assert.equal(req.command, "cm");
    assert.equal(req.args.dpi, null);
    assert.equal(req.args.cm360, null);
  }
});

test("an untouched distance shown at a remembered DPI, the DPI box emptied, keeps the turn without a DPI", () => {
  const req = mouseRequest("cm", boxes({ cm: "34.50", lookSpeedTyped: true, lookSpeed: "-1" }), { ...basis, dpi: 1600 });
  assert.equal(typeof req, "object", String(req));
  if (typeof req === "string") return;
  assert.deepEqual(req.args, { dpi: null, cm360: null, shared: { fov: null, turnSpeed: null, lookSpeed: -1, mode: "stretch" } });
  assert.deepEqual(req.shown, { values: basis.values, dpi: null });
});

test("an untouched distance with a DPI typed that is not one is refused", () => {
  assert.equal(
    mouseRequest("cm", boxes({ dpi: tooBig, cm: "34.50", fovTyped: true, fov: "110" }), basis),
    "Type your mouse DPI as a whole number.",
  );
});

test("with no DPI, only a left/right speed typed is previewed and keeps the turn", () => {
  const m = boxes({ gameSens: "6", fov: "106", turnSpeedTyped: true, turnSpeed: "2" });
  assert.equal(previewWanted("cm", m), true);
  const req = mouseRequest("cm", m, basis);
  assert.equal(typeof req, "object", String(req));
  if (typeof req !== "string") assert.deepEqual(req.args, { dpi: null, cm360: null, shared: { fov: null, turnSpeed: 2, lookSpeed: null, mode: "stretch" } });
  assert.equal(previewWanted("cm", boxes({})), false);
  assert.equal(previewWanted("cm", boxes({ last: "cm" })), false);
});

test("a new reading with only the sensitivity changed redoes the After lines", () => {
  const now = { sensitivity: 6, fov: 106, cm360: null, dpi: null, speed: 1, look_speed: 1, look: null, inexact: [] };
  assert.equal(nowChanged(now, { ...now, sensitivity: 4 }), true);
  assert.equal(nowChanged(now, { ...now }), false);
  assert.equal(nowChanged(null, now), true);
});

const statuses = JSON.parse(readFileSync("tests/wire/mouse-status.json", "utf8")) as Record<
  "hor_plus" | "stretch" | "hor_plus_no_screen",
  FovReading & { fov: number; screen: { width: number; height: number } | null }
>;

test("the field of view box shows the game's menu number in each mode", () => {
  // Hor+ at 4:3 angle 90 on 2560 x 1440: the box holds 90; the picture is
  // 106.26 wide, which Stretch shows as its number.
  const hor = statuses.hor_plus;
  assert.equal(hor.mode, "hor_plus");
  assert.equal(fovBox(hor, "hor_plus"), "90");
  assert.equal(fovBox(hor, "stretch"), "106.26");
  // Stretch 106 on 1920 x 1080: Hor+ keeps the picture at 89.73.
  const stretch = statuses.stretch;
  assert.equal(fovBox(stretch, "stretch"), "106");
  assert.equal(fovBox(stretch, "hor_plus"), "89.73");
  // Without a screen size a switch can't keep the picture: the box is
  // emptied for the number to be typed, and the switch alone is refused.
  const unknown = statuses.hor_plus_no_screen;
  assert.equal(unknown.screen, null);
  assert.equal(fovBox(unknown, "stretch"), "");
  const alone = mouseRequest("cm", boxes({ fov: "", fovMode: "stretch", fovModeTyped: true }), basis);
  assert.equal(typeof alone, "object", String(alone));
  if (typeof alone !== "string")
    assert.deepEqual(alone.args.shared, { fov: null, turnSpeed: null, lookSpeed: null, mode: "stretch" });
});

test("switching there and back with nothing typed ends on the saved number exactly", () => {
  for (const now of Object.values(statuses)) {
    const other = now.mode === "stretch" ? "hor_plus" : "stretch";
    // There: the kept picture's number, rounded for the box.
    if (now.flip_fov !== null) assert.notEqual(fovBox(now, other), String(now.menu_fov));
    // Back: the saved number, not the rounded one turned back.
    assert.equal(fovBox(now, now.mode), String(now.menu_fov));
  }
});

test("a switch of mode alone is previewed and sends the mode, not the box", () => {
  const m = boxes({ dpi: "800", cm: "34.50", fov: "89.73", fovMode: "hor_plus", fovModeTyped: true });
  assert.equal(previewWanted("cm", m), true);
  const req = mouseRequest("cm", m, { ...basis, dpi: 800 });
  assert.equal(typeof req, "object", String(req));
  if (typeof req === "string") return;
  assert.deepEqual(req.args, { dpi: 800, cm360: null, shared: { fov: null, turnSpeed: null, lookSpeed: null, mode: "hor_plus" } });
  // The change rests on the file's values: the basis goes with it.
  assert.deepEqual(req.shown, { values: basis.values, dpi: 800 });
  // With a 4:3 angle typed, that number goes with the mode.
  const typed = mouseRequest("cm", { ...m, fov: "95", fovTyped: true }, basis);
  assert.equal(typeof typed, "object", String(typed));
  if (typeof typed !== "string") assert.deepEqual(typed.args.shared, { fov: 95, turnSpeed: null, lookSpeed: null, mode: "hor_plus" });
  // With a distance typed, the distance and the mode.
  const cm = mouseRequest("cm", { ...m, cm: "30", last: "cm" }, basis);
  assert.equal(typeof cm, "object", String(cm));
  if (typeof cm !== "string") {
    assert.equal(cm.args.cm360, 30);
    assert.deepEqual(cm.args.shared, { fov: null, turnSpeed: null, lookSpeed: null, mode: "hor_plus" });
  }
});

test("a mode left as read rests on the file, so the basis goes even with every box typed", () => {
  const all = { dpi: "800", cm: "30", gameSens: "", last: "cm" as const, fovTyped: true, turnSpeedTyped: true, lookSpeedTyped: true };
  const kept = mouseRequest("cm", boxes(all), basis);
  assert.equal(typeof kept, "object", String(kept));
  if (typeof kept !== "string") assert.deepEqual(kept.shown, basis);
  const switched = mouseRequest("cm", boxes({ ...all, fovMode: "hor_plus", fovModeTyped: true }), basis);
  assert.equal(typeof switched, "object", String(switched));
  if (typeof switched !== "string") assert.equal(switched.shown, null);
});
