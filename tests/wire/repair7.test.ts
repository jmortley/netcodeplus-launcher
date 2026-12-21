// What a Repair sends to continue a question, and what the tab shows when
// PG's list changed before the game build was switched in.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { repairRequest } from "../../src/ut99-result.js";
import { firstRepair, installFailure, installFailureLines, NO_REPAIR_BACKUP, repairAgain, repairBackupOf } from "../../src/ut99-wire.js";

const fixture = JSON.parse(readFileSync("tests/wire/repair7.json", "utf8"));

test("a Repair of its own carries no earlier backup", () => {
  assert.equal(repairRequest(firstRepair(true), NO_REPAIR_BACKUP).taken, null);
});

test("the continuation of a question carries the backup the question named", () => {
  const made = repairBackupOf({ backup_taken: "20261221-100000", pruned: ["old"] }, NO_REPAIR_BACKUP);
  const again = repairAgain(firstRepair(true), { previous: null, runtime: true });
  assert.deepEqual(repairRequest(again, made), { consent: null, runtimeConsent: true, backup: true, taken: "20261221-100000" });
});

test("a list change during Repair says the build wasn't switched and keeps what came before", () => {
  for (const name of ["after_backup", "after_recordings_moved"]) {
    const c = fixture.list_changed[name];
    const lines = installFailureLines(installFailure(c.error), "Repair cancelled. The game you have wasn't changed.");
    assert.equal(lines[0], c.error.message, name);
    assert.equal(lines[0].includes("Nothing was changed"), false, name);
    assert.deepEqual(lines.slice(1), c.error.notes, name);
  }
});
