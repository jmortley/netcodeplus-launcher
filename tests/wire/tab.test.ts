// What the UT99 tab sends with Install, Update, Clean reinstall, Repair and
// Apply sensitivity. selected-build.json and previous-build.json are what
// the backend sends (written by its tests_wire tests); offers.json and
// mouse-apply.json are what the tab must send, read by those same tests as
// the commands read them.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { datesFor, errorText, exactWhen, relativeDatesFor, when } from "../../src/ut99-format.js";
import { applyCall, mouseRequest, type MouseBoxes, type Ut99MouseBasis } from "../../src/ut99-sens-wire.js";
import {
  firstRepair,
  revertCall,
  GAME_KNOWN,
  gameHeading,
  gameLine,
  installRequest,
  lookFailed,
  launchWaitOver,
  LAUNCH_WAIT_MS,
  noteLines,
  offerOf,
  reinstallAfterQuestion,
  reinstallOffer,
  reinstallQuestion,
  reinstallBackedUpQuestion,
  repairAgain,
  type GameLook,
  type NoteFacts,
  backupArg,
  backsUpAutomatically,
  backupsKeptOf,
  setBackupsKeptCall,
  usePgAllCall,
  shownBackups,
  BACKUPS_KEPT_REFUSAL,
  backupPrompt,
  type BackupStep,
  backupNowCall,
  dismissStepCall,
  resetSettingsCall,
  withBackup,
  type Ut99Pruned,
  type Ut99ResetBackup,
  backupReasonText,
  backupShortReason,
  backupsListCall,
  otherBuildText,
  restoreCall,
  restoreQuestion,
  restoreRequest,
  refusalShown,
  REMOVALS_CHANGED,
  STEP_MOVED,
  repairBackupOf,
  repairStoppedLines,
  prunedText,
  NO_REPAIR_BACKUP,
  REPAIR_BACKED_UP,
  restoreStep,
  rowRemovesText,
  shownStep,
  newestMade,
  installFailure,
  installFailureLines,
  installedText,
  SWITCHED_UNRECORDED,
  NO_BACKUP,
  usePgAllNoBackup,
  newSettingsText,
  filledText,
  restoreRefusal,
  restoredText,
  stepBackup,
  stepLine,
  isLocked,
  isPinned,
  lockButton,
  lockRefusal,
  setLockedCall,
  renameCall,
  overwriteCall,
  overwriteQuestion,
  splitBackups,
  otherToggle,
  backupTitle,
  backupCellsHtml,
  backupAria,
  NO_PINNED,
  PROFILES_NOTE,
  afterBackUpNow,
  LOCKED_NOT_COUNTED,
  type Ut99BackedUp,
  type Ut99Backup,
  type Ut99BackupReason,
  type Ut99Backups,
  type Ut99LockRefusal,
  type Ut99Restored,
  type Ut99RestoreRefusal,
  type OfferSource,
  type Ut99PreviousBuild,
  borderlessBox,
  rendererName,
  setBorderlessCall,
  RENDERER_GUIDE,
  type Ut99Settings,
} from "../../src/ut99-wire.js";

const read = (name: string): unknown => JSON.parse(readFileSync(`tests/wire/${name}`, "utf8"));

const selected = read("selected-build.json") as NonNullable<OfferSource["selected"]>;
const offers = read("offers.json") as { build: unknown; files: unknown };
const previous = read("previous-build.json") as Ut99PreviousBuild;
const mouse = read("mouse-apply.json") as {
  basis: Ut99MouseBasis;
  cases: { name: string; boxes: MouseBoxes; call: unknown }[];
};
const video = read("video-settings.json") as {
  settings: Record<"fullscreen" | "borderless" | "window" | "sdl", Ut99Settings>;
  calls: { tick: unknown; untick: unknown };
};

test("the Borderless fullscreen box shows how the game starts and sends what the command reads", () => {
  const box = (name: keyof typeof video.settings) => borderlessBox(video.settings[name].screen_mode);
  assert.deepEqual(box("fullscreen"), { checked: false, note: null });
  assert.deepEqual(box("borderless"), { checked: true, note: null });
  assert.deepEqual(box("window"), {
    checked: false,
    note: "The game is set to run in a window. Tick this box for borderless fullscreen.",
  });
  // The game doesn't use its Windows client: no box.
  assert.equal(box("sdl"), null);
  assert.deepEqual(setBorderlessCall(true), video.calls.tick);
  assert.deepEqual(setBorderlessCall(false), video.calls.untick);
});

test("the renderer list starts with ICBIND, and the guide gives the same order", () => {
  const { renderers } = video.settings.fullscreen;
  assert.deepEqual(
    renderers.map((r) => r.label),
    ["ICBIND (default)", "Vulkan", "Direct3D 11", "OpenGL", "XOpenGL", "Direct3D 9"],
  );
  const names = renderers.map((r) => rendererName(renderers, r.id));
  assert.equal(names[0], "ICBIND");
  assert.equal(RENDERER_GUIDE[0].order, names.slice(0, 5).join(" → "));
  assert.equal(rendererName(renderers, " icbindx11drv.icbindx11renderdevice"), "ICBIND");
  assert.equal(rendererName(renderers, "SoftDrv.SoftwareRenderDevice"), "SoftDrv.SoftwareRenderDevice");
});

test("Install and Update offer the selected build, or files only when it is current", () => {
  const build = offerOf({ selected, up_to_date: false }, null, false);
  assert.deepEqual(build, offers.build);
  assert.deepEqual(offerOf({ selected, up_to_date: true }, null, true), offers.files);
  assert.deepEqual(installRequest(false, "C:\\Games\\UT99", build!, false), {
    command: "ut99_install",
    args: { path: "C:\\Games\\UT99", offer: offers.build, backup: false },
  });
  assert.deepEqual(installRequest(true, null, build!, true), {
    command: "ut99_reinstall",
    args: { offer: offers.build, backup: true },
  });
});

test("no offer when the tab can't name one: the tab shows Check for updates", () => {
  assert.equal(offerOf(null, null, false), null);
  assert.equal(offerOf({ selected, up_to_date: false }, "offline", false), null);
  assert.equal(offerOf({ selected: null, up_to_date: false }, null, false), null);
  // Files only while the build is not current would update nothing.
  assert.equal(offerOf({ selected, up_to_date: false }, null, true), null);
});

test("Repair sends the previous build back exactly as received, and the runtime yes as a boolean", () => {
  const asked = repairAgain(firstRepair(true), { previous, runtime: true });
  assert.deepEqual(asked, { consent: previous, runtimeConsent: true, backup: true });
  assert.equal(JSON.stringify(asked.consent), JSON.stringify(previous));
  // A later question keeps the earlier answers.
  assert.deepEqual(repairAgain(asked, { previous: null, runtime: false }), { consent: previous, runtimeConsent: true, backup: true });
  assert.deepEqual(firstRepair(false), { consent: null, runtimeConsent: false, backup: false });
});

test("Apply sensitivity sends the distance and shared boxes only when typed, the basis unchanged", () => {
  for (const c of mouse.cases) {
    const req = mouseRequest("cm", c.boxes, mouse.basis);
    assert.equal(typeof req, "object", `${c.name}: ${String(req)}`);
    if (typeof req === "string") continue;
    assert.deepEqual(applyCall(req), c.call, c.name);
  }
});

test("a refusal sent as an object is logged by its sentence", () => {
  assert.equal(errorText({ kind: "other", message: "The list changed." }), "The list changed.");
  assert.equal(errorText("That folder isn't there to open."), "That folder isn't there to open.");
});

test("Clean reinstall names the build in its question and sends that build, only while it is still on offer", () => {
  const before = reinstallOffer({ selected, up_to_date: false }, null);
  if (!before) throw new Error("no build to reinstall");
  assert.deepEqual(before, offers.build);
  const question = reinstallQuestion(before);
  assert.equal(question.startsWith(`Make a clean install of ${selected.tag} (`), true, question);
  assert.equal(question.includes(selected.arch === "windows-amd64" ? "(64-bit)" : "(32-bit)"), true, question);
  // Nothing changed while the question was open: the build asked about.
  assert.deepEqual(reinstallAfterQuestion(before, reinstallOffer({ selected, up_to_date: false }, null)), before);
  // A check that ended meanwhile with another build, another archive or
  // another architecture, or that is still running or failed: nothing.
  const other = { ...selected, tag: `${selected.tag}-next` };
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected: other, up_to_date: false }, null)), null);
  const rebuilt = { ...selected, sha256: "0".repeat(64) };
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected: rebuilt, up_to_date: false }, null)), null);
  const arch = selected.arch === "windows-amd64" ? "windows-x86" : "windows-amd64";
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected: { ...selected, arch }, up_to_date: false }, null)), null);
  assert.equal(reinstallAfterQuestion(before, reinstallOffer(null, null)), null);
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected, up_to_date: false }, "offline")), null);
  // No build to name: no Clean reinstall.
  assert.equal(reinstallOffer(null, null), null);
  assert.equal(reinstallOffer({ selected: null, up_to_date: false }, null), null);
  assert.equal(reinstallOffer({ selected, up_to_date: true }, "offline"), null);
});

// What the heading and the line under it say, for a game that runs or not.
function shown(look: GameLook, running: boolean): [string | null, string | null] {
  return [gameHeading(look, false, running), gameLine(look, false, running)];
}

const UNKNOWN_LINE =
  "The launcher can't tell whether Unreal Tournament is running. Click Check for updates to look again.";

test("after three looks without an answer the tab says it can't tell, until a poll or Check for updates answers", () => {
  // Each answer that ends it: the game poll, or the status a Check for
  // updates reads; both hand the tab the same known state.
  for (const answeredBy of ["poll", "Check for updates"]) {
    let look: GameLook = GAME_KNOWN;
    look = lookFailed(look, false);
    look = lookFailed(look, false);
    assert.equal(look.unknown, false, answeredBy);
    // Known as stopped so far: the heading says nothing about the game.
    assert.deepEqual(shown(look, false), [null, null], answeredBy);
    look = lookFailed(look, false);
    assert.equal(look.unknown, true, answeredBy);
    // Never "Game running" while it can't tell, whatever was known before.
    for (const running of [false, true]) {
      assert.deepEqual(shown(look, running), ["Can't tell if the game is running", UNKNOWN_LINE], answeredBy);
    }
    // More failures change nothing.
    assert.deepEqual(lookFailed(look, false), { failures: 4, unknown: true });
    // Answered: running. The warning is gone with the state that made it.
    look = GAME_KNOWN;
    assert.deepEqual(shown(look, true), [
      "Game running",
      "Close UT99 to change settings, import files or install updates.",
    ], answeredBy);
    // Then stopped: nothing about the game.
    assert.deepEqual(shown(look, false), [null, null], answeredBy);
  }
});

test("a launch whose wait is over without an answer can't tell at once; Launching is said while it waits", () => {
  assert.equal(lookFailed(GAME_KNOWN, true).unknown, true);
  assert.equal(gameHeading(GAME_KNOWN, true, false), "Launching…");
  assert.equal(gameLine(GAME_KNOWN, true, false), "Close UT99 to change settings, import files or install updates.");
});

test("the 30 seconds Launching waits for the game begin when the launch command has started it", () => {
  assert.equal(LAUNCH_WAIT_MS, 30000);
  // The launch command still runs (a slow disk): no deadline, however long.
  assert.equal(launchWaitOver(null, 0), false);
  assert.equal(launchWaitOver(null, 10 * 60 * 1000), false);
  // Started 45 s after the click: the wait ends 30 s after that, not after the click.
  const started = 45_000;
  assert.equal(launchWaitOver(started, started + LAUNCH_WAIT_MS - 1), false);
  assert.equal(launchWaitOver(started, started + LAUNCH_WAIT_MS), true);
});

test("the note at the top shows each line until it is followed or dismissed", () => {
  const facts: NoteFacts = { launcherLimit: true, limitSet: false, step: null, dismissed: [] };
  const kinds = (f: NoteFacts) => noteLines(f).map((l) => `${l.kind}${l.dismiss ? "+dismiss" : ""}`);
  // A build whose own limit works: the line has no Dismiss and goes once a limit is set.
  assert.deepEqual(kinds(facts), ["frame-here", "old-ini+dismiss"]);
  assert.deepEqual(kinds({ ...facts, dismissed: ["frame-driver", "frame-here"] }), ["frame-here", "old-ini+dismiss"]);
  assert.deepEqual(kinds({ ...facts, limitSet: true }), ["old-ini+dismiss"]);
  // An older build: the driver line has Dismiss.
  const older = { ...facts, launcherLimit: false };
  assert.deepEqual(kinds(older), ["frame-driver+dismiss", "old-ini+dismiss"]);
  assert.deepEqual(kinds({ ...older, dismissed: ["frame-driver"] }), ["old-ini+dismiss"]);
  // No build to tell: no frame line.
  assert.deepEqual(kinds({ ...facts, launcherLimit: null }), ["old-ini+dismiss"]);
  // Undo line: exactly while the backend names a step.
  const stepped = { ...facts, limitSet: true, step: "20261220-191600" };
  assert.deepEqual(noteLines(stepped)[1], { kind: "step", dismiss: "step" });
  // The launcher's own dismissed set never hides it; the step going does.
  assert.deepEqual(kinds({ ...stepped, dismissed: ["step", "step:20261220-191600"] }), ["old-ini+dismiss", "step+dismiss"]);
  assert.deepEqual(kinds({ ...stepped, step: null }), ["old-ini+dismiss"]);
  // Nothing left: no note.
  assert.deepEqual(noteLines({ ...stepped, step: null, dismissed: ["old-ini"] }), []);
});

// ---- Settings backups, against the backend's fixture ----

const backupsWire = read("backups.json") as {
  list: { command: string; args: unknown; returns: { name: string; value: Ut99Backups }[] };
  rename: {
    command: string;
    args: { id: string; name: string };
    requests: { name: string; args: { id: string; name: string } }[];
    returns: { name: string; value: Ut99Backups }[];
    refusals: { name: string; value: Ut99LockRefusal }[];
  };
  overwrite: {
    command: string;
    args: { id: string };
    requests: { name: string; args: { id: string } }[];
    returns: { name: string; value: Ut99BackedUp }[];
    refusals: { name: string; value: Ut99LockRefusal }[];
  };
  lock: {
    command: string;
    args: { id: string; locked: boolean };
    requests: { name: string; args: { id: string; locked: boolean } }[];
    returns: { name: string; value: Ut99Backups }[];
    refusals: { name: string; value: Ut99LockRefusal }[];
  };
  dismiss: {
    command: string;
    args: { id: string };
    requests: { name: string; args: { id: string } }[];
    returns: { name: string; value: Ut99Backups }[];
  };
  back_up_now: { command: string; args: unknown; returns: { value: Ut99BackedUp }[]; refusals: { value: string }[] };
  restore: {
    command: string;
    args: { id: string; backup: boolean; undo: boolean; removes: string[] };
    requests: { name: string; args: { id: string; backup: boolean; undo: boolean; removes: string[] } }[];
    returns: { name: string; value: Ut99Restored }[];
    refusals: { name: string; value: Ut99RestoreRefusal }[];
    other_build: { name: string; args: { id: string; backup: boolean; undo: boolean; removes: string[] } };
  };
  restore_pg: {
    command: string;
    args: { file: string; backup: boolean };
    requests: { name: string; args: { file: string; backup: boolean } }[];
    returns: { value: Ut99ResetBackup }[];
  };
  import_done: {
    command: string;
    args: Record<string, unknown>;
    requests: { name: string; args: Record<string, unknown> }[];
    returns: { value: Record<string, unknown> }[];
  };
};
const PRUNED_KEYS = { pruned: 1, notes: 1 } satisfies Record<keyof Ut99Pruned, 1>;

// Every field the tab reads, tied to its types: a field the backend doesn't
// send (or names otherwise) fails here.
const BACKUP_KEYS = {
  id: 1,
  at: 1,
  restored_at: 1,
  reason: 1,
  build: 1,
  same_build: 1,
  keys_recorded: 1,
  files: 1,
  removes: 1,
  pg_values: 1,
  locked: 1,
  name: 1,
  pinned: 1,
  older: 1,
} satisfies Record<keyof Ut99Backup, 1>;
// The backend sends these only when set.
const ROW_OPTIONAL_KEYS = ["locked", "name", "older", "pinned"];
const REFUSAL_KEYS = {
  message: 1,
  backup: 1,
  restored: 1,
  left: 1,
  step_changed: 1,
  removals_changed: 1,
  list: 1,
} satisfies Record<keyof Ut99RestoreRefusal, 1>;
// The backend sends these only when set; read absent as not set.
const REFUSAL_OPTIONAL_KEYS = ["list", "removals_changed", "step_changed"];
const REFUSAL_UNSET = { step_changed: null, removals_changed: false, list: null };
const refusalKeysOk = (value: object, name: string) => {
  const sent = keys(value);
  assert.deepEqual(sent.filter((k) => !REFUSAL_OPTIONAL_KEYS.includes(k)), ["backup", "left", "message", "restored"], name);
  for (const k of sent) assert.equal(k in REFUSAL_KEYS, true, `${name}: ${k}`);
};
const LIST_KEYS = { backups: 1, step: 1 } satisfies Record<keyof Ut99Backups, 1>;
const REASON_KEYS: Record<Ut99BackupReason["kind"], string[]> = {
  import: ["kind", "source"],
  restore_pg: ["file", "kind"],
  restore: ["from", "kind"],
  use_pg_all: ["kind"],
  clean_reinstall: ["kind"],
  update: ["arch", "kind", "tag"],
  repair_game: ["kind"],
  restore_previous: ["kind"],
  manual: ["kind"],
};
const keys = (o: object) => Object.keys(o).sort();

function checkList(list: Ut99Backups, name: string): void {
  assert.deepEqual(keys(list), keys(LIST_KEYS), name);
  for (const b of list.backups) {
    // `locked`, `pinned` and `older` come only when true, `name` only when set.
    const sent = keys(b).filter((k) => !ROW_OPTIONAL_KEYS.includes(k));
    assert.deepEqual(sent, keys(BACKUP_KEYS).filter((k) => !ROW_OPTIONAL_KEYS.includes(k)), `${name}: ${b.id}`);
    for (const k of ["locked", "pinned", "older"] as const) if (k in b) assert.equal(b[k], true, `${name}: ${b.id} ${k}`);
    if ("name" in b) assert.equal(typeof b.name === "string" && b.name !== "", true, `${name}: ${b.id}`);
    assert.deepEqual(keys(b.reason), REASON_KEYS[b.reason.kind], `${name}: ${b.id}`);
    assert.deepEqual(keys(b.build), ["arch", "tag"], `${name}: ${b.id}`);
  }
}

test("a backup row is locked only when the backend says so", () => {
  const unlocked = backupsWire.list.returns[1].value.backups;
  assert.equal(unlocked.some((b) => "locked" in b), false);
  assert.deepEqual(unlocked.map(isLocked), unlocked.map(() => false));
  const after = backupsWire.lock.returns[0].value;
  checkList(after, "after Lock");
  assert.deepEqual(after.backups.filter(isLocked).map((b) => b.id), [backupsWire.lock.args.id]);
  checkList(backupsWire.lock.returns[1].value, "after Unlock");
  assert.deepEqual(backupsWire.lock.returns[1].value.backups.filter(isLocked), []);
});

test("Lock and Unlock are sent as the backend takes them, and a refusal keeps its list", () => {
  assert.deepEqual(setLockedCall(backupsWire.lock.args.id, backupsWire.lock.args.locked), {
    command: backupsWire.lock.command,
    args: backupsWire.lock.args,
  });
  for (const r of backupsWire.lock.requests) {
    assert.deepEqual(setLockedCall(r.args.id, r.args.locked).args, r.args, r.name);
  }
  const [gone, busy] = backupsWire.lock.refusals;
  assert.deepEqual(keys(gone.value), ["list", "message"]);
  const shown = lockRefusal(gone.value);
  assert.equal(shown.message, gone.value.message);
  assert.notEqual(shown.list, null);
  if (shown.list) checkList(shown.list, gone.name);
  assert.deepEqual(lockRefusal(busy.value), { message: busy.value.message, list: null });
  assert.deepEqual(lockRefusal("no"), { message: "no", list: null });
});

test("the backups the backend sends have exactly the fields the tab reads", () => {
  for (const r of backupsWire.list.returns) checkList(r.value, r.name);
  for (const r of backupsWire.back_up_now.returns) {
    assert.deepEqual(keys(r.value), keys({ ...PRUNED_KEYS, id: 1, list: 1 } satisfies Record<keyof Ut99BackedUp, 1>));
    checkList(r.value.list, "back up now");
  }
  for (const r of backupsWire.restore.returns) {
    assert.deepEqual(
      keys(r.value),
      keys({ ...PRUNED_KEYS, backup: 1, restored: 1, removed: 1, already: 1, pg_added: 1, pg_not_added: 1, list: 1 } satisfies Record<keyof Ut99Restored, 1>),
    );
    if (r.value.list !== null) checkList(r.value.list, "restore");
  }
  for (const r of backupsWire.dismiss.returns) checkList(r.value, "dismiss");
  for (const r of backupsWire.restore.refusals) {
    refusalKeysOk(r.value, r.name);
    assert.deepEqual(restoreRefusal(r.value), { ...REFUSAL_UNSET, ...r.value }, r.name);
  }
  for (const r of backupsWire.restore_pg.returns) {
    assert.deepEqual(keys(r.value), keys({ ...PRUNED_KEYS, backup: 1, kept: 1 } satisfies Record<keyof Ut99ResetBackup, 1>));
  }
  for (const r of backupsWire.import_done.returns) {
    for (const k of ["backup", "pruned", "notes"]) assert.equal(k in r.value, true, k);
  }
});

test("the tab sends the backups commands as the backend takes them", () => {
  assert.deepEqual(backupsListCall, { command: backupsWire.list.command, args: backupsWire.list.args });
  assert.deepEqual(backupNowCall, { command: backupsWire.back_up_now.command, args: backupsWire.back_up_now.args });
  assert.deepEqual(dismissStepCall(backupsWire.dismiss.args.id), { command: backupsWire.dismiss.command, args: backupsWire.dismiss.args });
  const listed = backupsWire.list.returns[1].value.backups.find((b) => b.id === backupsWire.restore.args.id);
  if (!listed) throw new Error("the restored backup is not in the list");
  assert.deepEqual(restoreCall(listed, backupsWire.restore.args.backup, false, []), { command: backupsWire.restore.command, args: backupsWire.restore.args });
  const pg = backupsWire.restore_pg.args;
  assert.deepEqual(resetSettingsCall(pg.file, pg.backup), { command: backupsWire.restore_pg.command, args: pg });
  // Import sends the rows as before, with `backup`.
  const imp = backupsWire.import_done.args;
  const sent = withBackup({ list: imp.list, digest: imp.digest, rows: imp.rows }, imp.backup === true);
  assert.deepEqual(sent, imp);
  // A plain sentence is a refusal with nothing put back.
  assert.deepEqual(restoreRefusal("no"), { message: "no", backup: null, restored: [], left: [], step_changed: null, removals_changed: false, list: null });
});

test("Dismiss of the Undo line takes it away, through the backend's answer", () => {
  const before = backupsWire.list.returns[1].value;
  const after = backupsWire.dismiss.returns[0].value;
  assert.equal(backupsWire.dismiss.requests[0].args.id, before.step);
  const undo = (step: string | null) =>
    noteLines({ launcherLimit: null, limitSet: false, step, dismissed: [] }).some((l) => l.kind === "step");
  assert.equal(undo(before.step), true);
  assert.equal(undo(after.step), false);
  assert.deepEqual(after.backups, before.backups);
});

test("Undo in the note puts back the step backup, and says what made it", () => {
  const date = (at: string) => `<${at}>`;
  for (const r of backupsWire.list.returns) {
    const b = stepBackup(r.value);
    assert.equal(b?.id ?? null, r.value.step, r.name);
    // No step, no Undo line, whatever backups a step made are listed.
    const undo = noteLines({ launcherLimit: null, limitSet: false, step: r.value.step, dismissed: [] }).some((l) => l.kind === "step");
    assert.equal(undo, r.value.step !== null, r.name);
  }
  assert.equal(stepBackup(null), null);
  const [restore, imported, manual, other] = backupsWire.list.returns[1].value.backups;
  assert.deepEqual(stepLine(restore, date), {
    text: "You put back your settings from <2026-12-19T18:02:00Z> on <2026-12-20T10:15:00Z>.",
    button: "Undo",
  });
  assert.deepEqual(stepLine(imported, date), {
    text: "You imported settings from C:\\UnrealTournament on <2026-12-20T09:15:00Z>.",
    button: "Undo the import",
  });
  assert.equal(stepLine(manual, date), null);
  const pg = backupsWire.list.returns[2].value.backups[1];
  assert.deepEqual(stepLine(pg, date), { text: "You restored PG's User.ini on <2026-12-20T08:30:00Z>.", button: "Undo" });
  assert.equal(backupReasonText(restore.reason, date), "Before restoring the backup from <2026-12-19T18:02:00Z>");
  assert.equal(backupReasonText(imported.reason, date), "Before the import from C:\\UnrealTournament");
  assert.equal(backupReasonText(manual.reason, date), "You made this backup");
  assert.equal(backupReasonText(pg.reason, date), "Before Restore PG settings (User.ini)");
  assert.equal(otherBuildText(other), "Made on v469e (32-bit)");
});


test("restore, Restore PG settings and import send `backup` as decided, true and false alike", () => {
  const backups = backupsWire.list.returns[1].value.backups;
  for (const q of backupsWire.restore.requests) {
    const b = backups.find((x) => x.id === q.args.id);
    if (!b) throw new Error(`${q.name}: the backup is not in the list`);
    assert.deepEqual(restoreCall(b, q.args.backup, q.args.undo, q.args.removes), { command: backupsWire.restore.command, args: q.args }, q.name);
  }
  for (const q of backupsWire.restore_pg.requests) {
    assert.deepEqual(resetSettingsCall(q.args.file, q.args.backup), { command: backupsWire.restore_pg.command, args: q.args }, q.name);
  }
  for (const q of backupsWire.import_done.requests) {
    const { backup, ...rows } = q.args;
    assert.deepEqual(withBackup(rows, backup === true), q.args, q.name);
  }
  // Both answers are in the fixture, so neither value can be hard-coded.
  for (const cases of [backupsWire.restore.requests, backupsWire.restore_pg.requests, backupsWire.import_done.requests]) {
    assert.deepEqual(cases.map((q) => q.args.backup).sort(), [false, true]);
  }
});

test("a row says when its backup was last put back", () => {
  const date = (at: string) => `<${at}>`;
  const listed = backupsWire.restore.returns[0].value.list?.backups ?? [];
  const restored = listed.find((b) => b.restored_at !== null);
  if (!restored) throw new Error("the fixture has no restored backup");
  assert.deepEqual(backupCellsHtml(restored, date), {
    title: "Before import from C:\\UnrealTournament",
    sub: "&lt;2026-12-20T09:15:00Z&gt; · Restored &lt;2026-12-20T10:15:00Z&gt;",
  });
  const never = listed.find((b) => b.restored_at === null);
  if (!never) throw new Error("the fixture has no backup that was never restored");
  assert.deepEqual(backupCellsHtml(never, date), {
    title: "Before restoring &lt;2026-12-20T09:15:00Z&gt;",
    sub: `&lt;${never.at}&gt;`,
  });
  // Named: the name first, then the time, what made it and the restore.
  assert.deepEqual(backupCellsHtml({ ...restored, name: "Sniper" }, date), {
    title: `<strong class="ut99-backups-name">Sniper</strong>`,
    sub: "&lt;2026-12-20T09:15:00Z&gt; · Before import from C:\\UnrealTournament · Restored &lt;2026-12-20T10:15:00Z&gt;",
  });
});

test("Dismiss sends the backup of the line shown, and the line the answer names stays", () => {
  const d = backupsWire.dismiss;
  // Every request sends exactly the id of its line; the ids differ, so none can be hard-coded.
  for (const q of d.requests) assert.deepEqual(dismissStepCall(q.args.id), { command: d.command, args: q.args }, q.name);
  assert.equal(new Set(d.requests.map((q) => q.args.id)).size, d.requests.length);
  // Each request pairs with the return of the same index: the line shown goes; a stale one leaves the newer step's line.
  const undo = (list: Ut99Backups) =>
    noteLines({ launcherLimit: null, limitSet: false, step: list.step, dismissed: [] }).some((l) => l.kind === "step");
  assert.equal(undo(d.returns[0].value), false, d.returns[0].name);
  assert.equal(undo(d.returns[1].value), true, d.returns[1].name);
  assert.notEqual(d.returns[1].value.step, d.requests[1].args.id);
  assert.equal(stepBackup(d.returns[1].value)?.id, d.returns[1].value.step);
});

test("a restore says what it did: put back, put back without a backup, or already as in the backup", () => {
  const date = (at: string) => `<${at}>`;
  const at = "2026-12-20T09:15:00Z";
  const said = backupsWire.restore.returns.map((r) => restoredText(r.value, at, date));
  assert.deepEqual(said, [
    "✓ Your settings are back as they were on <2026-12-20T09:15:00Z>. Restore deleted your InstaGibPlus.ini, because the backup doesn't have it.",
    "✓ Your settings are back as they were on <2026-12-20T09:15:00Z>. No backup was made, so the launcher can't undo this.",
    "Your settings already are as they were on <2026-12-20T09:15:00Z>.",
    "✓ Your settings are back as they were on <2026-12-20T09:15:00Z>. Restore added PG's values for 3 settings that are new in this build: UseVSync, FrameRateLimit and bUseNewNetcode.",
    "✓ Your settings are back as they were on <2026-12-20T09:15:00Z>. Settings that are new in this build didn't get PG's values, because the launcher doesn't have PG's settings list for this build right now. Click Check for updates, then Restore this backup again.",
    "✓ Your settings are back as they were on <2026-12-20T09:15:00Z>. Settings that are new in this build didn't get PG's values, because this backup doesn't say which settings its build had. They keep the game's own defaults.",
  ]);
  // Already: the backend leaves the step as it was, so the note's Undo line doesn't change.
  const already = backupsWire.restore.returns[2].value;
  assert.equal(already.already, true);
  assert.equal(already.backup, null);
});

test("with automatic backups off a step asks once, and its button decides `backup`", () => {
  const steps: BackupStep[] = [
    { kind: "reset", file: "User.ini" },
    { kind: "restore", date: "2026-12-20 10:15", removes: [] },
    { kind: "import", settings: "12 settings" },
  ];
  const prompts = steps.map(backupPrompt);
  assert.deepEqual(prompts, [
    {
      title: "Restore PG's User.ini",
      text: "Replace User.ini with PG's settings?\n\nYour other settings files are not changed.\n\nBack up your current settings first?",
      yes: "Back up and replace",
      no: "Replace without a backup",
      cancel: "Cancel",
    },
    {
      title: "Restore settings",
      text: "Put your settings back as they were on 2026-12-20 10:15?\n\nBack up your current settings first?",
      yes: "Back up and restore",
      no: "Restore without a backup",
      cancel: "Cancel",
    },
    {
      title: "Import settings",
      text: "Import 12 settings?\n\nBack up your current settings first?",
      yes: "Back up and import",
      no: "Import without a backup",
      cancel: "Cancel",
    },
  ]);
  for (const p of prompts) {
    // Off: the first button backs up, the second doesn't, Cancel or closing sends nothing.
    assert.equal(backupArg(false, p.yes, p), true, p.title);
    assert.equal(backupArg(false, p.no, p), false, p.title);
    assert.equal(backupArg(false, p.cancel, p), null, p.title);
    assert.equal(backupArg(false, null, p), null, p.title);
    // The dialog's own answer for a window closed without a button.
    assert.equal(backupArg(false, "Cancel", p), null, p.title);
    // Another step's button never counts.
    for (const other of prompts.filter((o) => o !== p)) assert.equal(backupArg(false, other.yes, p), null, p.title);
    // On: always a backup, whatever was (not) asked.
    assert.equal(backupArg(true, null, p), true, p.title);
    assert.equal(backupArg(true, p.no, p), true, p.title);
  }
});

// ---- How many settings backups are kept ----

const keptWire = (read("backups.json") as {
  backups_kept: {
    command: string;
    args: { count: number };
    status_field: string;
    requests: { name: string; args: { count: number } }[];
    refusals: { name: string; args: { count: number }; value: string }[];
  };
}).backups_kept;

test("0 backups kept asks before a step; any other number backs up without asking", () => {
  const p = backupPrompt({ kind: "reset", file: "User.ini" });
  assert.equal(backsUpAutomatically(0), false);
  assert.equal(backupArg(backsUpAutomatically(0), null, p), null);
  assert.equal(backupArg(backsUpAutomatically(0), p.no, p), false);
  assert.equal(backsUpAutomatically(20), true);
  assert.equal(backupArg(backsUpAutomatically(20), null, p), true);
  // No status yet: asks.
  assert.equal(backsUpAutomatically(undefined), false);
});

test("Save sends the number as the backend reads it", () => {
  assert.equal(keptWire.status_field, "backups_kept");
  const sent = ["0", "20", "100"].map((t) => {
    const n = backupsKeptOf(t);
    assert.notEqual(n, null, t);
    return setBackupsKeptCall(n as number);
  });
  assert.deepEqual(
    sent,
    keptWire.requests.map((r) => ({ command: keptWire.command, args: r.args })),
  );
});

test("a number that isn't a whole number from 0 to 100 is refused in the tab", () => {
  for (const t of ["101", "2.5", "-1", "", "abc", "1e2", " "]) assert.equal(backupsKeptOf(t), null, t);
  assert.equal(backupsKeptOf(" 7 "), 7);
  // The tab's sentence is the backend's.
  for (const r of keptWire.refusals) assert.equal(r.value, BACKUPS_KEPT_REFUSAL, r.name);
});

test("the list shows the newest five and Show all the rest", () => {
  const six = [1, 2, 3, 4, 5, 6];
  assert.deepEqual(shownBackups(six, false), { rows: [1, 2, 3, 4, 5], more: "Show all (6)" });
  assert.deepEqual(shownBackups(six, true), { rows: six, more: "Show fewer" });
  assert.deepEqual(shownBackups([1, 2, 3, 4, 5], false), { rows: [1, 2, 3, 4, 5], more: null });
});

// ---- Use PG's value for all ----

const usePgAllWire = (read("backups.json") as {
  use_pg_all: {
    command: string;
    requests: { name: string; args: { basis: string; backup: boolean } }[];
    returns: { name: string; value: Ut99Pruned & { backup: string | null; written: string[] } }[];
    backup: Ut99Backup;
  };
}).use_pg_all;

test("Use PG's value for all asks once, sends backup, and names its backup", () => {
  const p = backupPrompt({ kind: "use_pg_all" });
  assert.deepEqual(p, {
    title: "PG's settings",
    text: "Set these settings to PG's values?\n\nBack up your current settings first?",
    yes: "Back up and set them",
    no: "Set them without a backup",
    cancel: "Cancel",
  });
  const basis = usePgAllWire.requests[0].args.basis;
  const sent = [backupArg(backsUpAutomatically(20), null, p), backupArg(backsUpAutomatically(0), p.no, p)].map((b) =>
    usePgAllCall(basis, b as boolean),
  );
  assert.deepEqual(
    sent,
    usePgAllWire.requests.map((r) => ({ command: usePgAllWire.command, args: r.args })),
  );
  assert.equal(backupArg(backsUpAutomatically(0), p.cancel, p), null);
  for (const r of usePgAllWire.returns) assert.deepEqual(keys(r.value), ["backup", "notes", "pruned", "written"], r.name);
  // "Can't undo" only when it ran without a backup and wrote a file.
  assert.deepEqual(
    usePgAllWire.returns.map((r) => usePgAllNoBackup(r.value.backup !== null, null, r.value.written)),
    [false, true, false],
  );
  assert.equal(usePgAllNoBackup(false, "a note", ["User.ini"]), false);
  const b = usePgAllWire.backup;
  assert.deepEqual(keys(b.reason), REASON_KEYS[b.reason.kind]);
  const date = (at: string) => `<${at}>`;
  assert.equal(backupReasonText(b.reason, date), "Before Use PG's value for all");
  assert.deepEqual(stepLine(b, date), { text: "You set your settings to PG's values on <2026-12-20T11:00:00Z>.", button: "Undo" });
});

// ---- Clean reinstall ----

const reinstallWire = (read("backups.json") as {
  clean_reinstall: {
    command: string;
    requests: { name: string; args: { offer: unknown; backup: boolean } }[];
    backup: Ut99Backup;
  };
}).clean_reinstall;

test("Clean reinstall asks once about the backup and sends the answer with the build", () => {
  const build = reinstallOffer({ selected, up_to_date: false }, null);
  if (!build) throw new Error("no build to reinstall");
  const question = reinstallQuestion(build);
  assert.equal(reinstallBackedUpQuestion(build), `${question}\n\nYour settings are saved as a backup first.`);
  const p = backupPrompt({ kind: "reinstall", question });
  assert.deepEqual(p, {
    title: "Clean reinstall",
    text: `${question}\n\nBack up your current settings first?`,
    yes: "Back up and reinstall",
    no: "Reinstall without a backup",
    cancel: "Cancel",
  });
  const sent = [backupArg(backsUpAutomatically(20), null, p), backupArg(backsUpAutomatically(0), p.no, p)].map((b) =>
    installRequest(true, null, build, b as boolean),
  );
  assert.deepEqual(
    sent,
    reinstallWire.requests.map((r) => ({ command: reinstallWire.command, args: r.args })),
  );
  assert.equal(backupArg(backsUpAutomatically(0), p.cancel, p), null);
  const b = reinstallWire.backup;
  assert.deepEqual(keys(b.reason), REASON_KEYS[b.reason.kind]);
  const date = (at: string) => `<${at}>`;
  assert.equal(backupReasonText(b.reason, date), "Before the clean reinstall");
  assert.deepEqual(stepLine(b, date), {
    text: "You made a clean reinstall on <2026-12-20T12:00:00Z>. Your settings from before are saved as a backup.",
    button: "Restore my settings",
  });
});

// ---- Steps that swap the game folder ----

const switchWire = (read("backups.json") as {
  switch_steps: {
    requests: { name: string; command: string; args: Record<string, unknown> }[];
    backups: Ut99Backup[];
  };
}).switch_steps;

test("Update, Repair and Restore previous build ask once about the backup and send it", () => {
  const prompts = [
    backupPrompt({ kind: "update", build: "v469f-rc8 (64-bit)" }),
    backupPrompt({ kind: "repair" }),
    backupPrompt({ kind: "revert" }),
  ];
  assert.deepEqual(prompts, [
    {
      title: "Update UT99",
      text: "Update to v469f-rc8 (64-bit)?\n\nBack up your current settings first?",
      yes: "Back up and update",
      no: "Update without a backup",
      cancel: "Cancel",
    },
    {
      title: "Repair",
      text: "Repair makes the game's files again.\n\nBack up your current settings first?",
      yes: "Back up and repair",
      no: "Repair without a backup",
      cancel: "Cancel",
    },
    {
      title: "Go back to the previous build",
      text: "Go back to the build you had before the last change?\n\nBack up your current settings first?",
      yes: "Back up and go back",
      no: "Go back without a backup",
      cancel: "Cancel",
    },
  ]);
  for (const p of prompts) {
    assert.equal(backupArg(backsUpAutomatically(20), null, p), true, p.title);
    assert.equal(backupArg(backsUpAutomatically(0), p.no, p), false, p.title);
    assert.equal(backupArg(backsUpAutomatically(0), p.cancel, p), null, p.title);
  }
  const build = reinstallOffer({ selected, up_to_date: false }, null);
  if (!build) throw new Error("no build");
  const sent = [installRequest(false, null, build, true), { command: "ut99_repair", args: { ...firstRepair(true) } }, revertCall(false)];
  assert.deepEqual(
    sent,
    switchWire.requests.map((r) => ({ command: r.command, args: r.args })),
  );
});

test("the rows of those backups say which step made them, and the note never offers an Undo for them", () => {
  const date = (at: string) => `<${at}>`;
  const texts = switchWire.backups.map((b) => {
    assert.deepEqual(keys(b.reason), REASON_KEYS[b.reason.kind], b.id);
    assert.equal(stepLine(b, date), null, b.id);
    return [backupReasonText(b.reason, date), backupShortReason(b.reason, date)];
  });
  assert.deepEqual(texts, [
    ["Before the update to v469f-rc8 (64-bit)", "Before update to v469f-rc8 (64-bit)"],
    ["Before Repair rebuilt the game", "Before Repair"],
    ["Before going back to the previous build", "Before going back a build"],
  ]);
  // Every other reason, said short, keeps its path, file and time.
  const short = [
    { kind: "import" as const, source: "C:\\UT" },
    { kind: "restore_pg" as const, file: "User.ini" },
    { kind: "restore" as const, from: "2026-12-19T18:02:00Z" },
    { kind: "use_pg_all" as const },
    { kind: "clean_reinstall" as const },
    { kind: "manual" as const },
  ].map((r) => backupShortReason(r, date));
  assert.deepEqual(short, [
    "Before import from C:\\UT",
    "Before Restore PG settings (User.ini)",
    "Before restoring <2026-12-19T18:02:00Z>",
    "Before Use PG's value for all",
    "Before clean reinstall",
    "Manual backup",
  ]);
});

test("a backup of another build is restored like any other: the tab sends it, and the row and the question name its build", () => {
  const other = backupsWire.restore.other_build;
  const backups = backupsWire.list.returns[1].value.backups;
  const b = backups.find((x) => x.id === other.args.id);
  if (!b) throw new Error("the backup of another build is not in the list");
  assert.equal(b.same_build, false);
  assert.deepEqual(restoreCall(b, other.args.backup, other.args.undo, other.args.removes), { command: backupsWire.restore.command, args: other.args });
  assert.equal(otherBuildText(b), "Made on v469e (32-bit)");
  const date = "2026-12-10 21:30";
  // Automatic backups on: one confirmation.
  assert.equal(
    restoreQuestion(restoreStep(b, date)),
    "Put your settings back as they were on 2026-12-10 21:30?\n\nThis backup was made on v469e (32-bit). Your settings files are replaced with the ones from that backup. Settings that are new in the build you have now get PG's values. Your current settings are backed up first.",
  );
  const unrecorded = { ...b, pg_values: "no_record" as const };
  assert.equal(
    restoreQuestion(restoreStep(unrecorded, date)),
    "Put your settings back as they were on 2026-12-10 21:30?\n\nThis backup was made on v469e (32-bit). Your settings files are replaced with the ones from that backup. Settings that are new in the build you have now keep the game's own defaults. Your current settings are backed up first.",
  );
  // Automatic backups off: the one question with three buttons, which claims no backup.
  const asked = backupPrompt(restoreStep(b, date));
  assert.equal(
    asked.text,
    "Put your settings back as they were on 2026-12-10 21:30?\n\nThis backup was made on v469e (32-bit). Your settings files are replaced with the ones from that backup. Settings that are new in the build you have now get PG's values.\n\nBack up your current settings first?",
  );
  assert.equal(asked.yes, "Back up and restore");
  assert.equal(asked.no, "Restore without a backup");
  // A backup of the installed build asks as before.
  const same = backups.find((x) => x.same_build);
  if (!same) throw new Error("the fixture has no backup of the installed build");
  assert.deepEqual(restoreStep(same, date), { kind: "restore", date, removes: [] });
  assert.equal(restoreQuestion(restoreStep(same, date)), "Put your settings back as they were on 2026-12-10 21:30?\n\nYour settings as they are now are saved as a new backup first.");
});

test("a step names the settings new in this build that got PG's values: a few, then how many more", () => {
  assert.equal(newSettingsText("Update", ["VkLowLatency"]), "Update added PG's value for 1 setting that is new in this build: VkLowLatency.");
  assert.equal(newSettingsText("Update", ["A", "B"]), "Update added PG's values for 2 settings that are new in this build: A and B.");
  assert.equal(
    newSettingsText("Update", ["A", "B", "C", "D", "E"]),
    "Update added PG's values for 5 settings that are new in this build: A, B, C and 2 more.",
  );
});

test("after a switch that carried the settings files, the tab says once what got PG's values, or why nothing did", () => {
  assert.equal(
    filledText({ step: "update", added: ["VkLowLatency"], not_added: null }),
    "Update added PG's value for 1 setting that is new in this build: VkLowLatency.",
  );
  assert.equal(
    filledText({ step: "restore_previous", added: ["A", "B", "C", "D"], not_added: null }),
    "Restore previous build added PG's values for 4 settings that are new in this build: A, B, C and 1 more.",
  );
  assert.equal(
    filledText({ step: "update", added: [], not_added: "no_record" }),
    "Update didn't add PG's values for settings that are new in this build, because the launcher doesn't know which settings your previous build had. They keep the game's own defaults.",
  );
  assert.equal(
    filledText({ step: "update", added: [], not_added: "unpublished" }),
    "Update didn't add PG's values for settings that are new in this build, because PG has no settings list for this build. They keep the game's own defaults.",
  );
  assert.equal(
    filledText({ step: "update", added: [], not_added: "not_written" }),
    "Update couldn't add PG's values for settings that are new in this build yet. The launcher tries again the next time it checks your settings while the game is closed.",
  );
});

// ---- The note's Undo and the list's Restore (undo.json) ----

const undoWire = read("undo.json") as {
  list_a: Ut99Backups;
  list_b: Ut99Backups;
  restore: {
    command: string;
    requests: { name: string; args: { id: string; backup: boolean; undo: boolean; removes: string[] } }[];
    step_changed: { name: string; value: Ut99RestoreRefusal };
    removals_changed: { name: string; value: Ut99RestoreRefusal; list_while_asking: Ut99Backups };
    removed: { name: string; value: Ut99Restored };
  };
  install_failures: { name: string; value: unknown }[];
};
const [stepA] = undoWire.list_a.backups;
const [stepB] = undoWire.list_b.backups;

test("undo.json has exactly the fields the tab reads", () => {
  checkList(undoWire.list_a, "list_a");
  checkList(undoWire.list_b, "list_b");
  for (const { name, value } of [undoWire.restore.step_changed, undoWire.restore.removals_changed]) {
    refusalKeysOk(value, name);
    assert.deepEqual(restoreRefusal(value), { ...REFUSAL_UNSET, ...value }, name);
  }
  // Each sends only its own field.
  assert.deepEqual(keys(undoWire.restore.step_changed.value).filter((k) => REFUSAL_OPTIONAL_KEYS.includes(k)), ["step_changed"]);
  assert.deepEqual(keys(undoWire.restore.removals_changed.value).filter((k) => REFUSAL_OPTIONAL_KEYS.includes(k)), ["list", "removals_changed"]);
  // The tab's own sentence for an Undo that is out of date is the backend's.
  assert.equal(STEP_MOVED, undoWire.restore.step_changed.value.message);
  checkList(undoWire.restore.removals_changed.list_while_asking, "list_while_asking");
  assert.deepEqual(
    keys(undoWire.restore.removed.value),
    keys({ ...PRUNED_KEYS, backup: 1, restored: 1, removed: 1, already: 1, pg_added: 1, pg_not_added: 1, list: 1 } satisfies Record<keyof Ut99Restored, 1>),
  );
});

test("the note's Undo sends the step it shows with `undo`; a Restore in the list sends `undo` false", () => {
  const [undo, listed] = undoWire.restore.requests;
  // Two imports from the same folder: the line shown is B's, and Undo sends B.
  assert.equal(shownStep(undoWire.list_b, false)?.id, stepB.id);
  assert.deepEqual(restoreRequest(stepB.id, true, true, undoWire.list_b, false, stepB.removes), { command: undoWire.restore.command, args: undo.args }, undo.name);
  // A Restore of A in the list is a choice of A, whatever the step is.
  assert.deepEqual(restoreRequest(stepA.id, false, false, undoWire.list_b, false, stepA.removes), { command: undoWire.restore.command, args: listed.args }, listed.name);
  assert.deepEqual(restoreCall(stepA, false, false, []), { command: undoWire.restore.command, args: listed.args });
  // A Restore of a backup the list no longer has sends nothing.
  assert.equal(restoreRequest("20200101-000000", false, true, undoWire.list_b, false, []), null);
});

test("an Undo clicked for A restores nothing once B may be the step", () => {
  // The click was on A's line; B's list answered while the question was open.
  assert.equal(restoreRequest(stepA.id, true, true, undoWire.list_a, false, [])?.args.id, stepA.id);
  assert.equal(restoreRequest(stepA.id, true, true, undoWire.list_b, false, []), null);
  assert.equal(restoreRequest(stepA.id, true, false, undoWire.list_b, false, []), null);
  // B's import answered, its list didn't yet (or its read failed): A's line
  // is gone, and an Undo clicked on it sends nothing.
  assert.equal(shownStep(undoWire.list_a, true), null);
  assert.equal(restoreRequest(stepA.id, true, true, undoWire.list_a, true, []), null);
  // Without a step, nothing; the history Restore of A still goes.
  assert.equal(restoreRequest(stepA.id, true, true, null, false, []), null);
  assert.notEqual(restoreRequest(stepA.id, false, true, undoWire.list_a, true, []), null);
});

test("an Undo the backend refuses because the step changed shows the step as it is now", () => {
  const r = restoreRefusal(undoWire.restore.step_changed.value);
  assert.deepEqual(r.restored, []);
  assert.deepEqual(r.step_changed, undoWire.list_b);
  assert.equal(shownStep(r.step_changed, false)?.id, stepB.id);
  // Every other refusal has none.
  for (const x of backupsWire.restore.refusals) assert.equal(restoreRefusal(x.value).step_changed, null, x.name);
  const shown = refusalShown(r);
  assert.deepEqual(shown, { message: r.message, top: true, list: undoWire.list_b, filesChanged: false, reread: false });
});

test("Restore sends the files its question named as deleted, even when the list changed while it was open", () => {
  const date = "2026-12-20 10:15";
  // The question for B named InstaGibPlus.ini.
  const asked = restoreStep(stepB, date);
  assert.deepEqual(asked.removes, ["InstaGibPlus.ini"]);
  assert.equal(restoreQuestion(asked).includes("Restore deletes your InstaGibPlus.ini"), true);
  // While it was open, a list came in where B would delete User.ini too.
  const now = undoWire.restore.removals_changed.list_while_asking;
  assert.deepEqual(now.backups.find((b) => b.id === stepB.id)?.removes, ["User.ini", "InstaGibPlus.ini"]);
  const [undo] = undoWire.restore.requests;
  assert.deepEqual(restoreRequest(stepB.id, true, true, now, false, asked.removes), { command: undoWire.restore.command, args: undo.args });
  // A question that named none sends none, whatever the list says now.
  assert.deepEqual(restoreRequest(stepB.id, false, true, now, false, [])?.args.removes, []);
});

test("a Restore refused because the files it would delete changed restores nothing and shows the list as it is now", () => {
  const refused = restoreRefusal(undoWire.restore.removals_changed.value);
  assert.equal(refused.removals_changed, true);
  assert.deepEqual(refused.restored, []);
  const shown = refusalShown(refused);
  assert.deepEqual(shown, {
    message: "Your settings files changed since the launcher asked, so nothing was restored. Click Restore again to see what it would delete now.",
    top: false,
    list: undoWire.restore.removals_changed.value.list,
    filesChanged: false,
    reread: false,
  });
  assert.equal(shown.message, REMOVALS_CHANGED);
  // Without a list it is read again; still nothing was put back.
  assert.deepEqual(refusalShown({ ...refused, list: null }), { ...shown, list: null, reread: true });
  // Every other refusal is no such refusal.
  for (const x of backupsWire.restore.refusals) assert.equal(restoreRefusal(x.value).removals_changed, false, x.name);
  // A part-way refusal still says files were put back.
  assert.equal(refusalShown(restoreRefusal(backupsWire.restore.refusals[0].value)).filesChanged, true);
});

test("rows made in the same minute read differently; others keep the minute", () => {
  const other = undoWire.list_b.backups[2];
  const date = datesFor(undoWire.list_b.backups.map((b) => b.at));
  assert.notEqual(date(stepA.at), date(stepB.at));
  assert.equal(date(stepA.at), when(stepA.at, true));
  assert.equal(date(stepB.at), when(stepB.at, true));
  assert.equal(date(other.at), when(other.at));
  // The same time twice is one time: no seconds.
  const same = datesFor([stepA.at, stepA.at, other.at]);
  assert.equal(same(stepA.at), when(stepA.at));
});

test("Last backup is the backup made last, not the one used last", () => {
  // Listed by last use: a backup restored at 10:15 comes before the one made at 10:15.
  const list = backupsWire.restore.returns[0].value.list;
  if (!list) throw new Error("the fixture has a list");
  assert.notEqual(list.backups[0].restored_at, null);
  assert.equal(newestMade(list.backups)?.id, "20261220-111500");
  assert.equal(newestMade([]), null);
});

test("Restore names the settings files it deletes, before and after", () => {
  const date = "2026-12-20 10:15";
  const one = stepB;
  const two = { ...stepB, removes: ["User.ini", "InstaGibPlus.ini"] };
  assert.equal(rowRemovesText(one), "Restoring it deletes your InstaGibPlus.ini.");
  assert.equal(rowRemovesText(two), "Restoring it deletes your User.ini and InstaGibPlus.ini.");
  assert.equal(rowRemovesText(stepA), null);
  // Backed up first without asking.
  assert.equal(
    restoreQuestion(restoreStep(one, date)),
    "Put your settings back as they were on 2026-12-20 10:15?\n\nRestore deletes your InstaGibPlus.ini, because this backup doesn't have it.\n\nYour settings as they are now are saved as a new backup first.",
  );
  // Asked: without a backup the files are lost.
  assert.equal(
    backupPrompt(restoreStep(two, date)).text,
    "Put your settings back as they were on 2026-12-20 10:15?\n\nRestore deletes your User.ini and InstaGibPlus.ini, because this backup doesn't have them. If you restore without a backup, you can't get them back.\n\nBack up your current settings first?",
  );
  // An empty backup deletes all three.
  const empty = { ...stepB, files: [], removes: ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"] };
  assert.equal(backupPrompt(restoreStep(empty, date)).text.includes("Restore deletes your UnrealTournament.ini, User.ini and InstaGibPlus.ini, because this backup doesn't have them."), true);
  // A backup of another build deletes nothing.
  const other = undoWire.list_b.backups[2];
  assert.deepEqual(restoreStep(other, date), { kind: "restore", date, removes: [], other: { build: "v469e (32-bit)", pg: "no_list" } });
  assert.equal(
    restoredText(undoWire.restore.removed.value, stepB.at, (at) => `<${at}>`),
    "✓ Your settings are back as they were on <2026-12-20T09:15:40Z>. Restore deleted your InstaGibPlus.ini, because the backup doesn't have it. No backup was made, so the launcher can't undo this.",
  );
});

test("a backup of another build promises PG's values only when the backend says Restore can add them", () => {
  const other = undoWire.list_b.backups[2];
  const date = "2026-12-10 21:30";
  const head = "Put your settings back as they were on 2026-12-10 21:30?\n\nThis backup was made on v469e (32-bit). Your settings files are replaced with the ones from that backup.";
  // Offline: PG's list for this build isn't at hand.
  assert.equal(other.pg_values, "no_list");
  assert.equal(
    restoreQuestion(restoreStep(other, date)),
    `${head} Settings that are new in the build you have now don't get PG's values, because the launcher doesn't have PG's settings list for this build right now. They keep the game's own defaults. Your current settings are backed up first.`,
  );
  assert.equal(
    backupPrompt(restoreStep(other, date)).text,
    `${head} Settings that are new in the build you have now don't get PG's values, because the launcher doesn't have PG's settings list for this build right now. They keep the game's own defaults.\n\nBack up your current settings first?`,
  );
  // Recorded, but the backend can't add them: no promise either.
  assert.equal(restoreQuestion(restoreStep({ ...other, keys_recorded: true, pg_values: "no_list" }, date)).includes("you have now get PG's values"), false);
  assert.equal(restoreQuestion(restoreStep({ ...other, pg_values: "added" }, date)).includes("new in the build you have now get PG's values."), true);
  assert.equal(restoreQuestion(restoreStep({ ...other, pg_values: "no_record" }, date)).includes("new in the build you have now keep the game's own defaults."), true);
});

test("Install, Update and Repair errors: a sentence or an object, the game switched and notes kept", () => {
  const read = undoWire.install_failures.map((f) => installFailure(f.value));
  assert.deepEqual(read, [
    { message: "The download failed.", cancelled: false, switched: false, notes: [] },
    { message: "cancelled", cancelled: true, switched: false, notes: [] },
    { message: "The launcher couldn't save which build is installed.", cancelled: false, switched: true, notes: [] },
    { message: "cancelled", cancelled: true, switched: false, notes: ["vcruntime140.dll stayed in System64."] },
  ]);
  const cancel = "Update cancelled.";
  assert.deepEqual(read.map((f) => installFailureLines(f, cancel)), [
    ["The download failed."],
    [cancel],
    ["The launcher couldn't save which build is installed.", SWITCHED_UNRECORDED],
    [cancel, "vcruntime140.dll stayed in System64."],
  ]);
  assert.equal(SWITCHED_UNRECORDED, "The game was changed anyway. Click Check for updates to see which build you have now.");
});

test("a Clean reinstall without a backup says it can't be undone", () => {
  assert.equal(installedText("Reinstalled", "v469f-rc8", true, false), `✓ Reinstalled v469f-rc8. ${NO_BACKUP}`);
  assert.equal(installedText("Reinstalled", "v469f-rc8", true, true), "✓ Reinstalled v469f-rc8.");
  assert.equal(installedText("Updated to", "v469f-rc8", false, false), "✓ Updated to v469f-rc8.");
});

test("a Repair that asks again after it made a settings backup says so, and the old backups it removed", () => {
  const answers = (read("undo.json") as { repair_asks: { name: string; value: { backup_taken?: string; pruned?: string[] } }[] }).repair_asks;
  // Missing fields: no backup made, none removed.
  const first = repairBackupOf(answers[0].value, NO_REPAIR_BACKUP);
  assert.deepEqual(first, { taken: null, pruned: [] });
  assert.deepEqual(repairStoppedLines(first), ["Repair didn't start. Nothing was changed."]);
  const second = repairBackupOf(answers[1].value, first);
  assert.deepEqual(second, { taken: "20261220-120000", pruned: ["20261201-100000", "20261202-100000"] });
  assert.deepEqual(repairStoppedLines(second), [
    "Repair didn't start. A settings backup was already made; it is in Profiles & backups.",
    "To keep the number of backups you chose, the launcher deleted 2 old backups.",
  ]);
  // Asked once more by the same Repair: what was made stays said.
  const third = repairBackupOf(answers[2].value, second);
  assert.deepEqual(third, second);
  // A later answer adds only backups not named yet.
  assert.deepEqual(repairBackupOf({ pruned: ["20261202-100000", "20261203-100000"] }, second).pruned, ["20261201-100000", "20261202-100000", "20261203-100000"]);
  // A backup made, none removed: one line.
  assert.deepEqual(repairStoppedLines({ taken: "x", pruned: [] }), [REPAIR_BACKED_UP]);
  assert.equal(prunedText(["a"]), "To keep the number of backups you chose, the launcher deleted 1 old backup.");
  assert.equal(prunedText([]), null);
});

// ---- Locked and the other backups; names and times ----

test("pinned rows always show under Locked; every other row is behind Show other backups (N)", () => {
  const after = backupsWire.overwrite.returns[0].value;
  checkList(after.list, "after Overwrite");
  const split = splitBackups(after.list.backups);
  assert.deepEqual(split.pinned.map((b) => b.id), [after.id]);
  assert.deepEqual(
    split.other.map((b) => b.id),
    after.list.backups.filter((b) => b.id !== after.id).map((b) => b.id),
  );
  assert.equal(otherToggle(split.other, false), `Show backups (${split.other.length})`);
  assert.equal(otherToggle(split.other, true), `Hide backups (${split.other.length})`);
  assert.equal(otherToggle([], false), null);
  // A row says it is pinned; locked alone (an older copy) is not pinned.
  const row = after.list.backups[1];
  assert.deepEqual(splitBackups([{ ...row, locked: true }]).pinned, []);
  assert.deepEqual(splitBackups([{ ...row, locked: true, pinned: true }]).pinned.length, 1);
  assert.equal(isPinned(row), false);
  // Every pinned row, however many: no cut there.
  const many = Array.from({ length: 12 }, (_, n) => ({ ...row, id: `p${n}`, pinned: true, locked: true }));
  assert.equal(splitBackups(many).pinned.length, 12);
  assert.equal(NO_PINNED, "No profiles yet. Use Save as profile to keep your current settings, or Lock a backup.");
  assert.equal(PROFILES_NOTE, "Profiles are settings you keep: Save as profile, or Lock a backup. The launcher never deletes them.");
  assert.equal(LOCKED_NOT_COUNTED, "Profiles are never deleted and don't count toward this number.");
});

test("Lock or Unlock on the newest copy only, Overwrite on a pinned row", () => {
  const after = backupsWire.overwrite.returns[0].value.list.backups;
  const old = after.find((b) => b.id === backupsWire.overwrite.args.id);
  if (!old) throw new Error("the replaced copy is listed");
  assert.equal(old.older, true);
  assert.equal(lockButton(old), null);
  assert.equal(lockButton(after[0]), "Unlock");
  assert.equal(lockButton(backupsWire.list.returns[1].value.backups[0]), "Lock");
  assert.deepEqual(overwriteCall(backupsWire.overwrite.args.id), { command: backupsWire.overwrite.command, args: backupsWire.overwrite.args });
  for (const r of backupsWire.overwrite.requests) assert.deepEqual(overwriteCall(r.args.id).args, r.args, r.name);
  // The row Overwrite was offered on was pinned.
  const shown = backupsWire.lock.returns[0].value.backups.find((b) => b.id === backupsWire.overwrite.args.id);
  assert.equal(shown && isPinned(shown), true);
  for (const r of backupsWire.overwrite.refusals) {
    assert.deepEqual(lockRefusal(r.value), { message: r.value.message, list: r.value.list ?? null }, r.name);
  }
});

test("Rename sends the name as typed; a refusal keeps its list", () => {
  assert.deepEqual(renameCall(backupsWire.rename.args.id, backupsWire.rename.args.name), {
    command: backupsWire.rename.command,
    args: backupsWire.rename.args,
  });
  for (const r of backupsWire.rename.requests) assert.deepEqual(renameCall(r.args.id, r.args.name).args, r.args, r.name);
  assert.equal(backupsWire.rename.requests[1].args.name, "");
  for (const r of backupsWire.rename.refusals) {
    assert.deepEqual(lockRefusal(r.value), { message: r.value.message, list: r.value.list ?? null }, r.name);
  }
  for (const r of backupsWire.rename.returns) checkList(r.value, r.name);
});

test("a row's title is its name, else what made it; the name is escaped everywhere it is shown", () => {
  const date = (at: string) => `[${at}]`;
  const plain = backupsWire.list.returns[1].value.backups[0];
  assert.equal(backupTitle(plain, date), date(plain.at));
  assert.deepEqual(backupCellsHtml(plain, date), { title: "Before restoring [2026-12-19T18:02:00Z]", sub: `[${plain.at}]` });
  const name = `<b>"x" & 'y'</b>`;
  const b = { ...plain, name, reason: { kind: "import" as const, source: "C:\\UT" } };
  assert.equal(backupTitle(b, date), name);
  const cells = backupCellsHtml(b, date);
  const escaped = "&lt;b&gt;&quot;x&quot; &amp; &#39;y&#39;&lt;/b&gt;";
  assert.equal(cells.title, `<strong class="ut99-backups-name">${escaped}</strong>`);
  assert.equal(cells.sub, `[${plain.at}] · Before import from C:\\UT`);
  for (const html of [cells.title, cells.sub, backupAria("Restore", b, date), backupAria("Overwrite", b, date)]) {
    assert.equal(html.includes("<b>") || html.includes(`"x"`), false, html);
  }
  assert.equal(backupAria("Restore", b, date), `Restore the backup &quot;${escaped}&quot;`);
  // Dialogs and the top line are plain text (a dialog, or escaped by the
  // tab): the name as typed, in quotes.
  assert.equal(overwriteQuestion(b, date), `Overwrite "${name}" with your current settings? The copy it replaces moves to Automatic backups.`);
  assert.equal(overwriteQuestion(plain, date), `Overwrite [${plain.at}] with your current settings? The copy it replaces moves to Automatic backups.`);
  assert.equal(restoreQuestion(restoreStep(b, "2026-12-20 10:15")).startsWith(`Restore "${name}"? It puts your settings back as they were on 2026-12-20 10:15.`), true);
  assert.equal(backupPrompt(restoreStep(b, "2026-12-20 10:15")).text.startsWith(`Restore "${name}"?`), true);
  const line = stepLine(b, date);
  assert.equal(line?.text, `You imported settings from C:\\UT on [${b.at}] (backup "${name}").`);
});

test("a backup's time reads YYYY-MM-DD HH:MM, with seconds when two share a minute", () => {
  assert.equal(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/.test(when("2026-12-20T10:15:05Z")), true, when("2026-12-20T10:15:05Z"));
  assert.equal(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:05$/.test(when("2026-12-20T10:15:05Z", true)), true, when("2026-12-20T10:15:05Z", true));
  const two = datesFor(["2026-12-20T10:15:05Z", "2026-12-20T10:15:40Z", "2026-12-20T11:00:00Z"]);
  assert.equal(/:40$/.test(two("2026-12-20T10:15:40Z")), true, two("2026-12-20T10:15:40Z"));
  assert.equal(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/.test(two("2026-12-20T11:00:00Z")), true, two("2026-12-20T11:00:00Z"));
  assert.equal(when("not a time"), "not a time");
});

test("the list says Today, Yesterday or the day, with seconds exactly when two times share a minute", () => {
  // Local times, so the test reads the same in every time zone.
  const at = (y: number, mo: number, d: number, h: number, mi: number, s = 0) => new Date(y, mo - 1, d, h, mi, s).toISOString();
  const now = new Date(2026, 11, 21, 0, 30);
  const today = at(2026, 12, 21, 0, 5);
  const yesterday = at(2026, 12, 20, 23, 59, 59);
  const older = at(2026, 12, 18, 9, 7);
  const lastYear = at(2025, 12, 21, 0, 5);
  const a = at(2026, 12, 19, 10, 15, 5);
  const b = at(2026, 12, 19, 10, 15, 40);
  const all = [today, yesterday, older, lastYear, a, b, a];
  const date = relativeDatesFor(all, now);
  assert.equal(date(today), "Today 00:05");
  assert.equal(date(yesterday), "Yesterday 23:59");
  assert.equal(date(older), "Dec 18 09:07");
  // The same day a year earlier is not Today.
  assert.equal(date(lastYear), "Dec 21, 2025 00:05");
  assert.equal(date(a), "Dec 19 10:15:05");
  assert.equal(date(b), "Dec 19 10:15:40");
  // Seconds exactly where the absolute dates have them; no two times read the same.
  const absolute = datesFor(all);
  for (const t of all) assert.equal(date(t).split(":").length, absolute(t).split(":").length, t);
  assert.equal(new Set(all.map(date)).size, new Set(all).size);
  assert.equal(date("not a time"), "not a time");
  // Yesterday across a month end and a year end; older days of last year carry it.
  assert.equal(relativeDatesFor([], new Date(2026, 11, 1, 8))(at(2026, 11, 30, 0, 0)), "Yesterday 00:00");
  assert.equal(relativeDatesFor([], new Date(2027, 0, 1, 8))(at(2026, 12, 31, 22, 0)), "Yesterday 22:00");
  assert.equal(relativeDatesFor([], new Date(2027, 0, 1, 8))(yesterday), "Dec 20, 2026 23:59");
  // The tooltip: the exact local time to the second.
  assert.equal(exactWhen(a), when(a, true));
  assert.equal(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/.test(exactWhen(today)), true, exactWhen(today));
  assert.equal(exactWhen("not a time"), "not a time");
});

test("a manual backup opens the automatic backups at its Lock; a profile or a missing row opens nothing", () => {
  const done = backupsWire.back_up_now.returns[0].value;
  const after = afterBackUpNow(done.list, done.id);
  assert.deepEqual(after, { open: true, focus: `[data-ut99-backup="lock"][data-id="${done.id}"]` });
  assert.deepEqual(afterBackUpNow(done.list, "20261220-999999"), { open: false, focus: null });
  const pinnedList = {
    ...done.list,
    backups: done.list.backups.map((b) => (b.id === done.id ? { ...b, locked: true, pinned: true } : b)),
  };
  assert.deepEqual(afterBackUpNow(pinnedList, done.id), { open: false, focus: null });
});
