// UT4 Settings, mouse sensitivity calculator: the numbers agree with
// crates/host/src/sens.rs (whose tests hold the converter site's values),
// and the box typed last is the one that stays.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  keptAfter,
  refillUt4,
  ut4MenuNote,
  ut4MouseHtml,
  ut99Turn,
  type Kept,
  type Ut4Boxes,
} from "../../src/ut4-mouse.js";

const B: Ut4Boxes = {
  dpi: "",
  cm: "",
  sensitivity: "",
  fov: "100",
  game: "ut99",
  other: "",
  otherFov: "",
  otherSpeed: "6",
};

// Types `value` into `box`, as ut4-mouse-card.ts does.
function type(b: Ut4Boxes, kept: Kept, box: keyof Ut4Boxes, value: string): [Ut4Boxes, Kept] {
  const typed = { ...b, [box]: value };
  const now = keptAfter(box, kept, typed);
  return [refillUt4(typed, box, now), now];
}

test("a distance gives the sensitivity of sens.rs, and back", () => {
  // (dpi, fov, cm, sensitivity): `ut4_matches_the_converter_site`.
  for (const [dpi, fov, cm, sens] of [
    ["800", "100", "37", "1.390274"],
    ["1600", "90", "30", "0.952595"],
    ["800", "106", "25", "1.941138"],
  ]) {
    const [got] = type({ ...B, dpi, fov }, null, "cm", cm);
    assert.equal(got.sensitivity, sens);
    assert.equal(got.cm, cm, "the typed distance is left alone");
    const [back] = type({ ...B, dpi, fov }, null, "sensitivity", sens);
    assert.equal(back.cm, cm);
  }
});

test("the box typed last stays when the DPI or the field of view changes", () => {
  let [b, kept] = type({ ...B, dpi: "800" }, null, "cm", "37");
  [b, kept] = type(b, kept, "dpi", "1600");
  assert.equal(b.cm, "37");
  assert.equal(b.sensitivity, "0.695137");
  [b, kept] = type(b, kept, "fov", "90");
  assert.equal(b.cm, "37");
  assert.equal(b.sensitivity, "0.772375");

  [b, kept] = type(b, kept, "sensitivity", "1");
  assert.equal(b.cm, "28.58");
  [b, kept] = type(b, kept, "fov", "100");
  assert.equal(b.sensitivity, "1");
  assert.equal(b.cm, "25.72");
  assert.equal(kept, "sensitivity");
});

test("before anything is typed, a new field of view keeps the distance shown", () => {
  // The card opens with no distance, so nothing can be kept yet.
  const [empty] = type({ ...B, dpi: "800" }, null, "fov", "90");
  assert.equal(empty.cm, "");
  assert.equal(empty.sensitivity, "");
});

test("a UT2004 sensitivity is matched as sens.rs matches it", () => {
  // (sensitivity, fov, speed, UT4 fov, UT4 sensitivity): `ut2004_to_ut4`.
  for (const [s, fov, speed, ut4Fov, want] of [
    ["0.268", "101", "2", "100", "0.951052"],
    ["1.25", "90", "2", "104", "3.800733"],
  ]) {
    const start = { ...B, fov: ut4Fov, game: "ut2004", otherFov: fov, otherSpeed: speed };
    const [got, kept] = type(start, null, "other", s);
    assert.equal(got.sensitivity, want);
    assert.equal(kept, "other");
    assert.equal(got.cm, "", "no DPI, no distance");
  }
});

test("a UT99 sensitivity is matched through the same turn", () => {
  // sens.rs (`ut99_matches_the_converter_site`): UT99 sensitivity 6 at field
  // of view 106 and speed 1 turns once in 19.17172849360408 cm at 800 DPI.
  // The matched UT4 sensitivity must turn once in that same distance.
  const cm = 19.17172849360408;
  const start = { ...B, dpi: "800", game: "ut99", otherFov: "106", otherSpeed: "1" };
  const [got] = type(start, null, "other", "6");
  assert.equal(got.cm, "19.17");
  const want = (360 * 2.54) / (0.01 * 0.02222 * 800 * 100 * cm);
  assert.equal(got.sensitivity, String(Number(want.toFixed(6))));
  // 65536 view units a turn, 32 * 0.2 * 0.24 * 0.01111 per count.
  assert.equal(Math.abs(360 / ut99Turn(1, 1, 1) - 65536 / (32 * 0.2 * 0.24 * 0.01111)) < 1e-6, true);
});

test("once matched, a new UT4 field of view or game matches again", () => {
  const start = { ...B, dpi: "800", game: "ut2004", otherFov: "101", otherSpeed: "2" };
  let [b, kept] = type(start, null, "other", "0.268");
  assert.equal(b.sensitivity, "0.951052");
  const cm = b.cm;
  [b, kept] = type(b, kept, "fov", "90");
  assert.equal(b.cm, cm, "the same turn at the new field of view");
  assert.notEqual(b.sensitivity, "0.951052");
  const before = b.sensitivity;
  [b, kept] = type(b, kept, "dpi", "1600");
  assert.equal(b.sensitivity, before, "a match does not depend on the DPI");
  assert.notEqual(b.cm, cm);
  assert.equal(kept, "other");
  [b, kept] = type(b, kept, "game", "ut99");
  assert.notEqual(b.sensitivity, before, "the same numbers mean another turn in UT99");
  // Typing a distance afterwards takes over again.
  [b, kept] = type(b, kept, "cm", "30");
  assert.equal(kept, "cm");
  assert.equal(b.cm, "30");
});

test("picking a game or half-typing it does not let go of a typed distance", () => {
  let [b, kept] = type({ ...B, dpi: "800" }, null, "cm", "37");
  [b, kept] = type(b, kept, "game", "ut2004");
  assert.equal(kept, "cm");
  [b, kept] = type(b, kept, "other", "0.5");
  assert.equal(kept, "cm", "its field of view is still missing");
  assert.equal(b.sensitivity, "1.390274");
  [b, kept] = type(b, kept, "dpi", "1600");
  assert.equal(b.cm, "37");
  assert.equal(b.sensitivity, "0.695137");
});

test("a missing or bad number leaves the other boxes as they are", () => {
  const [noDpi] = type({ ...B, sensitivity: "1" }, null, "cm", "37");
  assert.equal(noDpi.sensitivity, "1");
  for (const bad of ["", "0", "-3", "abc", "1e999"]) {
    const [got] = type({ ...B, dpi: "800", sensitivity: "1" }, "cm", "cm", bad);
    assert.equal(got.sensitivity, "1", bad);
  }
  // A comma works as a decimal point.
  assert.equal(type({ ...B, dpi: "800" }, null, "cm", "37,0")[0].sensitivity, "1.390274");
});

test("a sensitivity UT4's menu won't take gets a note", () => {
  assert.equal(ut4MenuNote("1.390274"), "");
  assert.equal(ut4MenuNote("10"), "");
  assert.equal(ut4MenuNote("0.05"), "");
  assert.equal(ut4MenuNote(""), "");
  assert.equal(ut4MenuNote("10.3").includes("stops at 10"), true);
  assert.equal(ut4MenuNote("0.04").includes("below 0.05"), true);
  // 400 DPI at 10 cm a turn is past the menu's end.
  const far = type({ ...B, dpi: "400" }, null, "cm", "10")[0].sensitivity;
  assert.equal(ut4MenuNote(far).includes("higher mouse DPI"), true, far);
});

test("the card names every box the calculator reads", () => {
  const html = ut4MouseHtml();
  for (const name of Object.keys(B)) assert.equal(html.includes(`name="${name}"`), true, name);
  assert.equal(html.includes('value="ut99"') && html.includes('value="ut2004"'), true);
  assert.equal(html.includes("data-ut4-mouse-note") && html.includes("data-ut4-mouse-copy"), true);
});
