// The UT99 card on Home: which buttons it has in each state.

import assert from "node:assert/strict";
import { test } from "node:test";

import { canPlay, topbarGame, ut99HomeCard, type Ut99HomeFacts } from "../../src/ut99-home.js";

const READY: Ut99HomeFacts = {
  known: true,
  failed: false,
  refused: false,
  tag: "v469e",
  working: false,
  launching: false,
  running: false,
  unsure: false,
  blocked: false,
  update: false,
};

const buttons = (f: Partial<Ut99HomeFacts>): string[] =>
  (ut99HomeCard({ ...READY, ...f })?.buttons ?? []).map((b) => `${b.action}:${b.label}${b.disabled ? ":off" : ""}`);

test("nothing is drawn before the status is read", () => {
  assert.equal(ut99HomeCard({ ...READY, known: false }), null);
});

test("a status that can't be read or a refused folder leads to the tab", () => {
  assert.deepEqual(buttons({ known: false, failed: true }), ["open:Open UT99"]);
  assert.deepEqual(buttons({ refused: true, tag: null }), ["open:Open UT99"]);
});

test("install, update and play", () => {
  assert.deepEqual(buttons({ tag: null }), ["open:Install"]);
  assert.deepEqual(buttons({}), ["play:Play"]);
  assert.deepEqual(buttons({ update: true }), ["play:Play", "open:Update"]);
});

test("Play is never offered while it can't work", () => {
  assert.deepEqual(buttons({ blocked: true }), ["open:Finish setup"]);
  assert.deepEqual(buttons({ blocked: true, update: true }), ["open:Update"]);
  assert.deepEqual(buttons({ working: true }), ["open:Show progress"]);
  assert.deepEqual(buttons({ working: true, tag: null }), ["open:Show progress"]);
  assert.deepEqual(buttons({ unsure: true }), ["open:Open UT99"]);
  assert.deepEqual(buttons({ launching: true }), ["play:Launching…:off"]);
  assert.deepEqual(buttons({ running: true }), ["play:Playing:off"]);
});

test("the top bar starts UT99 only when it was chosen and is installed", () => {
  assert.equal(topbarGame(true, "ut99"), "ut99");
  assert.equal(topbarGame(false, "ut99"), "ut4");
  assert.equal(topbarGame(true, "ut4"), "ut4");
  assert.equal(topbarGame(true, null), "ut4");
  assert.equal(topbarGame(true, "something else"), "ut4");
});

test("a Play from outside the tab starts the game only when it can", () => {
  assert.equal(canPlay(null), false);
  assert.equal(canPlay(ut99HomeCard(READY)), true);
  assert.equal(canPlay(ut99HomeCard({ ...READY, update: true })), true);
  for (const f of [{ tag: null }, { blocked: true }, { working: true }, { running: true }, { launching: true }, { unsure: true }])
    assert.equal(canPlay(ut99HomeCard({ ...READY, ...f })), false);
});
