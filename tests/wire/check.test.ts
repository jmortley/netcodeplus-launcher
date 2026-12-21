// Which settings check answer the tab shows when a check and a "Use PG's
// value" write answer out of order. The revisions are the backend's: a
// check that read the files while the write ran has a lower one than the
// write's answer, read after the write.

import assert from "node:assert/strict";
import { test } from "node:test";

import { CheckOrder } from "../../src/ut99-check-wire.js";

// The write begins, then a refresh that reads the old value (revision 4)
// before the write's answer is read (revision 5).
function race(first: "write" | "refresh"): number[] {
  const order = new CheckOrder();
  const shown: number[] = [];
  const write = order.begin();
  const refresh = order.begin();
  const answers = first === "write" ? [[write, 5] as const, [refresh, 4] as const] : [[refresh, 4] as const, [write, 5] as const];
  for (const [t, revision] of answers) if (order.take(t, revision)) shown.push(revision);
  return shown;
}

test("the write's answer stays when the refresh's older answer comes after it", () => {
  assert.deepEqual(race("write"), [5]);
});

test("the write's answer replaces the refresh's older answer that came first", () => {
  assert.deepEqual(race("refresh"), [4, 5]);
});

test("an answer begun before the installed tree changed is not shown", () => {
  const order = new CheckOrder();
  const old = order.begin();
  order.reset();
  assert.equal(order.take(old, 9), false);
  assert.equal(order.fails(old), false);
  assert.equal(order.take(order.begin(), 1), true);
});

test("a failed check is shown only when no answer was shown since it began", () => {
  const order = new CheckOrder();
  const failing = order.begin();
  const other = order.begin();
  assert.equal(order.fails(failing), true);
  assert.equal(order.take(other, 3), true);
  assert.equal(order.fails(failing), false);
});
