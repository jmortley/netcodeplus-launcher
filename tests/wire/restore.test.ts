// A restore of a backup made on another build, asked from a list read
// before PG's settings list (restore.json, read by src-tauri ut99::tests_wire
// as the commands read and send it): the request carries what the question
// said, the backend's refusal shows the list as it is now, and the question
// asked again from it says what the restore does then. Both entry points: a
// row's Restore and the note's Undo. Also what a finished import says when
// its status or the list couldn't be read after it, and the fill's notice
// when it stopped part-way.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { datesFor } from "../../src/ut99-format.js";
import {
  NO_BACKUP,
  PG_VALUES_CHANGED,
  UNDO_IMPORT,
  askedPgValues,
  filledText,
  importBackHtml,
  importDoneHtml,
  newestMade,
  refusalShown,
  restoreQuestion,
  restoreRefusal,
  restoreRefusalShown,
  restoreRequest,
  restoreStep,
  shownStep,
  stepLine,
  type Ut99Backups,
  type Ut99RestoreRefusal,
} from "../../src/ut99-wire.js";

type Args = { id: string; backup: boolean; undo: boolean; removes: string[]; pgValues?: string };

const wire = JSON.parse(readFileSync("tests/wire/restore.json", "utf8")) as {
  command: string;
  cold: Ut99Backups;
  loaded: Ut99Backups;
  refusal: Ut99RestoreRefusal & { pg_values_changed: boolean };
  requests: Record<"cold_restore" | "cold_undo" | "loaded_restore" | "loaded_undo" | "same_build", Args>;
  import: {
    done: {
      status: null;
      status_warning: string;
      backup: string;
      backup_at: string;
      settings: number;
      lines: string[];
    };
    later: Ut99Backups;
  };
};
const undoWire = JSON.parse(readFileSync("tests/wire/undo.json", "utf8")) as {
  restore: { removals_changed: { value: unknown }; step_changed: { value: unknown } };
};

const id = wire.cold.step ?? "";
const rowOf = (list: Ut99Backups) => {
  const b = list.backups.find((x) => x.id === id);
  if (!b) throw new Error("the backup is not listed");
  return b;
};
const date = "2026-12-10 21:30";
const NO_LIST_SAYS = "don't get PG's values, because the launcher doesn't have PG's settings list for this build right now";
const ADDED_SAYS = "Settings that are new in the build you have now get PG's values.";

for (const undo of [false, true]) {
  const entry = undo ? "the note's Undo" : "a row's Restore";
  const [coldArgs, loadedArgs] = undo
    ? [wire.requests.cold_undo, wire.requests.loaded_undo]
    : [wire.requests.cold_restore, wire.requests.loaded_restore];

  test(`${entry} asked from a cold list sends what its question said, and asks again from the list the refusal brings`, () => {
    // The note offers this backup's Undo from the cold list too.
    if (undo) {
      assert.equal(shownStep(wire.cold, false)?.id, id);
      assert.notEqual(stepLine(rowOf(wire.cold), () => date), null);
    }
    // Cold: the question says the new settings keep the game's defaults.
    const cold = restoreStep(rowOf(wire.cold), date);
    assert.equal(restoreQuestion(cold).includes(NO_LIST_SAYS), true);
    assert.equal(restoreQuestion(cold).includes(ADDED_SAYS), false);
    assert.deepEqual(restoreRequest(id, undo, true, wire.cold, false, cold.removes, askedPgValues(cold)), {
      command: wire.command,
      args: coldArgs,
    });
    // PG's list was read while the question was open: the request still
    // says what the question said, not what the list says now.
    assert.deepEqual(restoreRequest(id, undo, true, wire.loaded, false, cold.removes, askedPgValues(cold)), {
      command: wire.command,
      args: coldArgs,
    });
    // The backend refuses: nothing was put back, the sentence is its own,
    // and the list as it is now is kept.
    const shown = restoreRefusalShown(wire.refusal);
    assert.deepEqual(shown, { message: PG_VALUES_CHANGED, top: false, list: wire.loaded, filesChanged: false, reread: false });
    assert.equal(shown.message, wire.refusal.message);
    // Asked again from that list: PG's values are promised and sent.
    const fresh = shown.list;
    if (!fresh) throw new Error("the refusal brings the list");
    if (undo) assert.equal(shownStep(fresh, false)?.id, id);
    const again = restoreStep(rowOf(fresh), date);
    assert.equal(restoreQuestion(again).includes(ADDED_SAYS), true);
    assert.deepEqual(restoreRequest(id, undo, true, fresh, false, again.removes, askedPgValues(again)), {
      command: wire.command,
      args: loadedArgs,
    });
  });
}

test("a refusal about PG's values without a list reads the list again; other refusals show as before", () => {
  assert.deepEqual(restoreRefusalShown({ ...wire.refusal, list: null }), {
    message: PG_VALUES_CHANGED,
    top: false,
    list: null,
    filesChanged: false,
    reread: true,
  });
  for (const other of [undoWire.restore.removals_changed.value, undoWire.restore.step_changed.value, "no"]) {
    assert.deepEqual(restoreRefusalShown(other), refusalShown(restoreRefusal(other)));
  }
});

test("a restore of a backup of this build sends no pgValues", () => {
  const same = wire.cold.backups.find((b) => b.id === wire.requests.same_build.id);
  if (!same) throw new Error("listed");
  const step = restoreStep(same, date);
  assert.equal(askedPgValues(step), null);
  assert.deepEqual(restoreRequest(same.id, false, true, wire.cold, false, step.removes, askedPgValues(step)), {
    command: wire.command,
    args: wire.requests.same_build,
  });
});

test("a fill that added some settings and stopped says both what it added and that it tries again", () => {
  assert.equal(
    filledText({ step: "update", added: ["NewKey"], not_added: "not_written" }),
    "Update added PG's value for 1 setting that is new in this build: NewKey. It couldn't add PG's values to your other settings files yet. The launcher tries again the next time it checks your settings while the game is closed.",
  );
  assert.equal(
    filledText({ step: "restore_previous", added: ["A", "B"], not_added: "not_written" }),
    "Restore previous build added PG's values for 2 settings that are new in this build: A and B. It couldn't add PG's values to your other settings files yet. The launcher tries again the next time it checks your settings while the game is closed.",
  );
  // Nothing added yet: only the retry.
  assert.equal(
    filledText({ step: "update", added: [], not_added: "not_written" }),
    "Update couldn't add PG's values for settings that are new in this build yet. The launcher tries again the next time it checks your settings while the game is closed.",
  );
});

test("an import whose status couldn't be read after it shows as done, with the warning", () => {
  const done = wire.import.done;
  const html = importDoneHtml(`${done.settings} settings`, UNDO_IMPORT, done.lines, done.status_warning);
  assert.equal(html.startsWith(`<span class="ok">✓ Imported 12 settings. Start the game to try them. ${UNDO_IMPORT}</span>`), true);
  assert.equal(
    html.endsWith(
      `<div class="warn">The import is done, but the launcher couldn&#39;t check the game afterwards (the launcher&#39;s state couldn&#39;t be read).</div>`,
    ),
    true,
    html,
  );
  assert.equal(importDoneHtml("1 setting", NO_BACKUP, [], null).includes("warn"), false);
});

test("an import whose backup list couldn't be read names its own backup, even once a later one is newest", () => {
  const done = wire.import.done;
  const later = wire.import.later;
  const newer = newestMade(later.backups);
  if (!newer) throw new Error("listed");
  // A later backup was made before the list is read again: it is the newest.
  assert.notEqual(newer.id, done.backup);
  const dates = datesFor(later.backups.map((b) => b.at));
  const taken = { id: done.backup, at: done.backup_at };
  const own = `<strong>${dates(done.backup_at)}</strong>`;
  const unread = importBackHtml(taken, false, null, dates);
  assert.equal(
    unread,
    `Your settings from before are saved in the backup from ${own}. The list of backups couldn't be read just now. To go back to them, click <strong>Check for updates</strong>, then <strong>Show backups</strong>, then <strong>Restore</strong> on that backup.`,
  );
  assert.equal(unread.includes(dates(newer.at)), false);
  assert.equal(unread.includes("newest"), false);
  // Read, but the step shown is another one: still its own backup.
  const other = importBackHtml(taken, true, newer.id, dates);
  assert.equal(
    other,
    `Your settings from before are saved in the backup from ${own}. To go back to them, click <strong>Show backups</strong>, then <strong>Restore</strong> on that backup.`,
  );
  // Read with this import as the step: Undo the import.
  assert.equal(importBackHtml(taken, true, later.step, dates), UNDO_IMPORT);
  // No backup: nothing to go back to.
  assert.equal(importBackHtml(null, false, null, dates), NO_BACKUP);
});
