// The DPI Apply sensitivity sends: where the DPI is optional, one the
// backend can't hold goes as none; where it is needed, the tab refuses.

import assert from "node:assert/strict";
import { test } from "node:test";

import { dpiOf, mouseRequest, nowChanged, previewWanted, type MouseBoxes, type Ut99MouseBasis } from "../../src/ut99-sens-wire.js";

const basis: Ut99MouseBasis = { values: "MouseSensitivity=3|DefaultFOV=100|MouseX=1|MouseY=1", dpi: null };

const boxes = (b: Partial<MouseBoxes>): MouseBoxes => ({
  dpi: "",
  cm: "",
  gameSens: "3",
  ut4Sensitivity: "",
  ut4Fov: "",
  fov: "100",
  turnSpeed: "1",
  lookSpeed: "1",
  last: null,
  fovTyped: false,
  turnSpeedTyped: false,
  lookSpeedTyped: false,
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
  assert.deepEqual(req.args, { dpi: null, cm360: null, shared: { fov: null, turnSpeed: null, lookSpeed: -1 } });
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
  if (typeof req !== "string") assert.deepEqual(req.args, { dpi: null, cm360: null, shared: { fov: null, turnSpeed: 2, lookSpeed: null } });
  assert.equal(previewWanted("cm", boxes({})), false);
  assert.equal(previewWanted("cm", boxes({ last: "cm" })), false);
});

test("a new reading with only the sensitivity changed redoes the After lines", () => {
  const now = { sensitivity: 6, fov: 106, cm360: null, dpi: null, speed: 1, look_speed: 1, look: null, inexact: [] };
  assert.equal(nowChanged(now, { ...now, sensitivity: 4 }), true);
  assert.equal(nowChanged(now, { ...now }), false);
  assert.equal(nowChanged(null, now), true);
});
