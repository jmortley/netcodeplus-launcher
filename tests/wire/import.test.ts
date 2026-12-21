// What "Settings from another UT99" sends: the rows of the list the backend
// sent (import-preview.json, written by crates/host import::tests_wire) for
// the ticks and answers of each case in import-picks.json. The same backend
// test reads those picks with Import's own rule and writes what Import
// writes for each (import-choices.json), which the "After import" values
// must agree with.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  afterValue,
  answer,
  answersFor,
  applyRequest,
  carryChoices,
  chooseRequest,
  filtering,
  groupBox,
  groupView,
  picksOf,
  searchTerms,
  setGroup,
  settingsTotal,
  viewOf,
  viewStale,
  type FindGroup,
  type Show,
} from "../../src/ut99-import-pick.js";

interface Entry {
  file: string;
  section: string;
  key: string;
  now: string | null;
  old: string | null;
  yours: string;
}

// The list as the backend sends it: a question has its text and its key.
interface Preview {
  digest: string;
  groups: {
    group: string;
    label: string;
    rows: {
      id: string;
      group: string;
      label: string;
      ticked: boolean;
      entries: Entry[];
      question: { text: string; key: string; no_label: string | null; no: Entry[]; no_line: string; with: string[] } | null;
    }[];
  }[];
}

interface PickCase {
  name: string;
  ticked: string[];
  answers: Record<string, boolean>;
  // The question rows sent unticked, each with its question's key.
  unticked: unknown[];
  picks: unknown[];
}

const preview = JSON.parse(readFileSync("tests/wire/import-preview.json", "utf8")) as Preview;
const cases = JSON.parse(readFileSync("tests/wire/import-picks.json", "utf8")) as PickCase[];
const answersOf = (c: PickCase) => new Map(Object.entries(c.answers));

test("each answer goes back with the question's key, never its text", () => {
  const question = preview.groups[0].rows[0].question;
  assert.notEqual(question?.key, question?.text, "the fixture's key must differ from its text");
  for (const c of cases) {
    const picks = picksOf(preview.groups, new Set(c.ticked), answersOf(c));
    for (const p of picks) if (p.answer) assert.equal(p.answer.question, question?.key, c.name);
    assert.deepEqual(picks, c.picks, c.name);
  }
});

test("Import sends the list, its digest, the rows the count was asked for and the question rows left unticked", () => {
  for (const c of cases) {
    const ticked = new Set(c.ticked);
    const apply = applyRequest(7, preview, ticked, answersOf(c));
    assert.deepEqual(apply, { list: 7, digest: preview.digest, rows: c.picks, unticked: c.unticked }, c.name);
    assert.deepEqual(
      chooseRequest(7, preview.groups, ticked, answersOf(c)),
      { list: 7, rows: apply.rows, unticked: apply.unticked },
      c.name,
    );
  }
});

test("an unticked question row goes back with its question's key and no answer", () => {
  const question = preview.groups[0].rows[0].question;
  const ticked = new Set(caseNamed("question unticked").ticked);
  // Answered before it was unticked: the answer is taken back.
  const answers = answersFor(ticked, new Map([[questionRow, false]]));
  assert.deepEqual(applyRequest(7, preview, ticked, answers).unticked, [{ id: questionRow, question: question?.key }]);
});

// What Import writes for each case, by its name (ChoiceView).
const choices = JSON.parse(readFileSync("tests/wire/import-choices.json", "utf8")) as Record<
  string,
  { rows: { id: string; entries: Entry[] }[]; settings: number }
>;
const caseNamed = (name: string) => {
  const c = cases.find((x) => x.name === name);
  assert.notEqual(c, undefined, name);
  return c as PickCase;
};
const rowIds = preview.groups[0].rows.map((r) => r.id);
const [questionRow] = rowIds;

test("unticking the crosshair question's row counts as not answering, whichever is clicked first", () => {
  const unticked = caseNamed("question unticked").picks;
  for (const yes of [true, false]) {
    // Answer, then untick the row.
    let ticked = new Set(rowIds);
    let answers = answer(questionRow, yes, ticked, new Map());
    ticked.delete(questionRow);
    answers = answersFor(ticked, answers);
    assert.deepEqual([...answers], [], `answer ${yes}, then untick`);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), unticked, `answer ${yes}, then untick`);
    // Untick the row, then try to answer: its choices are off.
    ticked = new Set(rowIds);
    ticked.delete(questionRow);
    answers = answer(questionRow, yes, ticked, answersFor(ticked, new Map()));
    assert.deepEqual([...answers], [], `untick, then answer ${yes}`);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), unticked, `untick, then answer ${yes}`);
    // Ticking it again asks again.
    ticked.add(questionRow);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), caseNamed("unanswered").picks, `tick again after ${yes}`);
  }
});

test("the group's box takes the answer back too, and ticking it again asks again", () => {
  for (const yes of [true, false]) {
    let ticked = new Set(rowIds);
    let answers = answer(questionRow, yes, ticked, new Map());
    ticked = setGroup(rowIds, ticked, false);
    answers = answersFor(ticked, answers);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), caseNamed("group unticked").picks, `${yes}`);
    ticked = setGroup(rowIds, ticked, true);
    answers = answersFor(ticked, answers);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), caseNamed("unanswered").picks, `${yes}`);
  }
});

test("each After import value is what Import writes at that setting", () => {
  const shown = preview.groups[0].rows.flatMap((r) => [...r.entries, ...(r.question?.no ?? [])]);
  const where = (e: Entry) => `${e.file}|${e.section}|${e.key}`.toLowerCase();
  for (const c of cases) {
    const choice = choices[c.name];
    assert.notEqual(choice, undefined, c.name);
    // What Import writes, setting by setting, the last row last.
    const writes = new Map(choice.rows.flatMap((r) => r.entries).map((e) => [where(e), e.yours] as const));
    for (const e of shown) {
      assert.equal(afterValue(choice.rows, e), writes.get(where(e)) ?? null, `${c.name}: ${where(e)}`);
    }
  }
  // With No, PG's pick and count replace this install's 3 and 12, also on
  // the crosshair list's own rows, which No leaves out; its own crosshair
  // there keeps this install's value.
  const list = preview.groups[0].rows[1].entries;
  const after = (name: string) => list.map((e) => afterValue(choices[name].rows, e));
  assert.deepEqual(after("no"), ["9", "20", null]);
  assert.deepEqual(after("yes"), ["1", "15", "MyXhair.Ring"]);
  for (const name of ["unanswered", "question unticked", "group unticked"]) {
    assert.deepEqual(after(name), [null, null, null], name);
  }
});

// The list as the search sees it, as the tab makes it: each row under its
// group's name and its own, with the keys it writes on Yes and on No.
const findable: FindGroup[] = preview.groups.map((g) => ({
  group: g.group,
  rows: g.rows.map((r) => ({
    id: r.id,
    names: [g.label, r.label],
    keys: [...r.entries, ...(r.question?.no ?? [])].map((e) => e.key),
  })),
}));
const [igplusRow, listRow, opacityRow] = rowIds;
const ids = (view: ReadonlySet<string>) => rowIds.filter((id) => view.has(id));

test("the search matches each word in a row's names or keys, without regard to case", () => {
  const all = new Set(rowIds);
  const found = (query: string) => ids(viewOf(findable, query, "all", all));
  assert.deepEqual(found("opacity"), [opacityRow], "a row's own name");
  assert.deepEqual(found("CROSSHAIRS[1]"), [listRow], "a key, in capitals");
  assert.deepEqual(found("instagib layers"), [igplusRow], "a name word and a key word");
  assert.deepEqual(found("bUseCrosshairFactory"), [igplusRow], "a key only No writes");
  assert.deepEqual(found("hud opacity"), [opacityRow], "the group's name narrows nothing on its own");
  assert.deepEqual(found("hud"), rowIds, "the group's name finds its rows");
  assert.deepEqual(found("opacity layers"), [], "every word must match");
  assert.deepEqual(searchTerms("  \t "), []);
  assert.equal(filtering("  ", "all"), false, "a blank search shows every row");
  assert.equal(filtering("", "selected"), true);
});

test("Selected and Not selected split the rows by their ticks, and the search narrows each", () => {
  const ticked = new Set([igplusRow, opacityRow]);
  assert.deepEqual(ids(viewOf(findable, "", "selected", ticked)), [igplusRow, opacityRow]);
  assert.deepEqual(ids(viewOf(findable, "", "unselected", ticked)), [listRow]);
  assert.deepEqual(ids(viewOf(findable, "opacity", "selected", ticked)), [opacityRow]);
  assert.deepEqual(ids(viewOf(findable, "opacity", "unselected", ticked)), []);
});

test("a row ticked or cleared stays in view until the view is taken again", () => {
  const ticked = new Set(rowIds);
  const view = viewOf(findable, "", "selected", ticked);
  assert.equal(viewStale(view, findable, "", "selected", ticked), false);
  // Clearing a row under Selected: it stays, and the view says it is out of date.
  ticked.delete(opacityRow);
  assert.deepEqual(ids(view), rowIds);
  assert.equal(viewStale(view, findable, "", "selected", ticked), true);
  // Taken again, the cleared row leaves; ticking it back makes that view out of date.
  const again = viewOf(findable, "", "selected", ticked);
  assert.deepEqual(ids(again), [igplusRow, listRow]);
  ticked.add(opacityRow);
  assert.equal(viewStale(again, findable, "", "selected", ticked), true);
});

test("the search and the filter never change the ticks, what Import sends or the total", () => {
  const c = caseNamed("no");
  const ticked = new Set(c.ticked);
  const answers = answersOf(c);
  const total = settingsTotal(preview.groups, answers);
  for (const show of ["all", "selected", "unselected"] as Show[]) {
    for (const query of ["", "opacity", "nothing matches this"]) {
      viewOf(findable, query, show, ticked);
      assert.deepEqual([...ticked], c.ticked, `${show} "${query}"`);
      assert.deepEqual(picksOf(preview.groups, ticked, answers), c.picks, `${show} "${query}"`);
      assert.equal(settingsTotal(preview.groups, answers), total, `${show} "${query}"`);
    }
  }
  // No writes 3 settings for the IG+ row instead of 1: the total follows the answer.
  assert.equal(total, 3 + 3 + 1);
  assert.equal(settingsTotal(preview.groups, new Map()), 1 + 3 + 1);
});

test("the group's box covers the rows the search hides, and its header counts them", () => {
  const ticked = new Set([igplusRow, opacityRow]);
  const view = viewOf(findable, "opacity", "all", ticked);
  assert.deepEqual(groupView(rowIds, view, ticked), { shown: 1, hidden: 2, hiddenTicked: 1 });
  assert.deepEqual(groupView(rowIds, null, ticked), { shown: 3, hidden: 0, hiddenTicked: 0 });
  // The box reads and sets the whole group, not only the row in view.
  assert.deepEqual(groupBox(rowIds, ticked), { state: "some", on: 2, total: 3 });
  assert.deepEqual([...setGroup(rowIds, ticked, true)].sort(), [...rowIds].sort());
  assert.deepEqual([...setGroup(rowIds, ticked, false)], []);
});

// The list as the backend sends it again, with the row `id` changed.
type ListRow = Preview["groups"][number]["rows"][number];
const listRows = (): ListRow[] => structuredClone(preview.groups[0].rows);
const sameRow = (a: ListRow, b: ListRow) => JSON.stringify(a) === JSON.stringify(b);
const changed = (id: string): ListRow[] =>
  listRows().map((r) => (r.id === id ? { ...r, entries: r.entries.map((e) => ({ ...e, old: `${e.old}x` })) } : r));

test("a list read again keeps the choices on rows that didn't change and names the others", () => {
  // The player unticked HUD opacity (ticked when the list starts) and
  // answered No; the crosshair list changed in the folder.
  const ticked = new Set([igplusRow, listRow]);
  const answers = new Map([[igplusRow, false]]);
  const c = carryChoices(listRows(), changed(listRow), ticked, answers, sameRow);
  assert.deepEqual([...c.ticked].sort(), [igplusRow, listRow].sort(), "opacity stays unticked");
  assert.deepEqual([...c.answers], [[igplusRow, false]]);
  assert.deepEqual(c.reset, [listRow], "a changed row starts as the list ticks it");
  // Nothing changed: everything stays, nothing to show.
  const same = carryChoices(listRows(), listRows(), ticked, answers, sameRow);
  assert.deepEqual([...same.ticked].sort(), [igplusRow, listRow].sort());
  assert.deepEqual(same.reset, []);
  // The unticked row itself changed: it starts ticked again, and is named so
  // the tab shows it.
  const back = carryChoices(listRows(), changed(opacityRow), ticked, answers, sameRow);
  assert.equal(back.ticked.has(opacityRow), true);
  assert.deepEqual(back.reset, [opacityRow]);
  // A changed question row loses its answer.
  const asked = carryChoices(listRows(), changed(igplusRow), ticked, answers, sameRow);
  assert.deepEqual([...asked.answers], []);
  assert.deepEqual(asked.reset, [igplusRow]);
  // A new row that starts unticked and a changed row unticked on both sides
  // don't matter.
  const quiet = carryChoices(
    listRows().filter((r) => r.id !== opacityRow),
    listRows().map((r) => ({ ...r, ticked: r.id === opacityRow ? false : r.ticked })),
    ticked,
    answers,
    sameRow,
  );
  assert.deepEqual(quiet.reset, []);
  assert.equal(quiet.ticked.has(opacityRow), false);
});
