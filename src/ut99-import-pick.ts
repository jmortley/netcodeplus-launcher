// ---- UT99 tab: which rows of the import list are sent and shown ------------
//
// The parts of "Settings from another UT99" that decide what a group's box
// shows, what Import sends and which rows the search and the Show filter
// leave in view. A group's box shows three states: every row ticked, none,
// or some. A group with some rows ticked still sends those rows, so its box
// must not look empty. What is shown never changes what is sent: the
// search and the filter only take rows out of view.

export interface PickRow<E> {
  id: string;
  entries: E[];
  // Asked before the row is imported; No writes `no` instead of `entries`.
  // `key` names the question as shown and goes back with the answer.
  question: { key: string; no: E[] } | null;
}

export interface PickGroup<E> {
  group: string;
  rows: PickRow<E>[];
}

// A row as Import sends it: with its question's key as shown and the
// answer, null while unanswered.
export interface Pick<E> {
  id: string;
  entries: E[];
  answer?: { question: string; yes: boolean | null };
}

export type BoxState = "all" | "some" | "none";

export interface GroupBox {
  state: BoxState;
  // How many of the group's rows are ticked, and how many it has.
  on: number;
  total: number;
}

// What the box of a group with these row ids shows.
export function groupBox(ids: string[], ticked: ReadonlySet<string>): GroupBox {
  const on = ids.filter((id) => ticked.has(id)).length;
  const state: BoxState = on === 0 ? "none" : on === ids.length ? "all" : "some";
  return { state, on, total: ids.length };
}

// The ticked rows after the group's box was clicked: every row of it on, or
// every row of it off. Rows of other groups stay as they are.
export function setGroup(ids: string[], ticked: ReadonlySet<string>, on: boolean): Set<string> {
  const next = new Set(ticked);
  for (const id of ids) {
    if (on) next.add(id);
    else next.delete(id);
  }
  return next;
}

// The answers that still count: a ticked row's only. Unticking a row with a
// question takes its answer back, as if it was never given, so ticking the
// row again asks again.
export function answersFor(ticked: ReadonlySet<string>, answers: ReadonlyMap<string, boolean>): Map<string, boolean> {
  return new Map([...answers].filter(([id]) => ticked.has(id)));
}

// The answers after the question of row `id` was answered (`yes` null: the
// answer taken back). A row that isn't ticked takes no answer: its choices
// are off.
export function answer(
  id: string,
  yes: boolean | null,
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
): Map<string, boolean> {
  const next = new Map(answers);
  if (!ticked.has(id)) return next;
  if (yes === null) next.delete(id);
  else next.set(id, yes);
  return next;
}

// A setting a row writes: where, and the value written.
export interface Written {
  file: string;
  section: string;
  key: string;
  yours: string;
}

// What Import writes at the setting of `e` (its file, section and key,
// without regard to case), with the rows `rows` written: the value of the
// last of them that writes it, as Import writes the rows in order; null when
// none does, and the setting keeps this install's value.
export function afterValue(
  rows: readonly { entries: readonly Written[] }[] | null,
  e: { file: string; section: string; key: string },
): string | null {
  const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  return (rows ?? [])
    .flatMap((r) => r.entries)
    .filter((w) => same(w.file, e.file) && same(w.section, e.section) && same(w.key, e.key))
    .reduce<string | null>((_, w) => w.yours, null);
}

// What a row writes with the answer given to its question (`answers`, by
// row id): No writes the question's own settings.
export function rowEntries<E>(r: PickRow<E>, answers: ReadonlyMap<string, boolean>): E[] {
  return r.question && answers.get(r.id) === false ? r.question.no : r.entries;
}

// The rows Import sends: every ticked row of every group, in list order,
// whether its group is shown or hidden, each with its answer.
export function picksOf<E>(
  groups: PickGroup<E>[],
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
): Pick<E>[] {
  return groups
    .flatMap((g) => g.rows)
    .filter((r) => ticked.has(r.id))
    .map((r) =>
      r.question
        ? {
            id: r.id,
            entries: rowEntries(r, answers),
            answer: { question: r.question.key, yes: answers.get(r.id) ?? null },
          }
        : { id: r.id, entries: r.entries },
    );
}

// The rows with a question that Import doesn't send, as it says so: each
// with its question's key as shown. An unticked question row holds back
// the rows that go with its question; the backend checks that it is still
// the question shown.
export function untickedOf<E>(groups: PickGroup<E>[], ticked: ReadonlySet<string>): Unticked[] {
  return groups
    .flatMap((g) => g.rows)
    .filter((r) => !ticked.has(r.id))
    .flatMap((r) => (r.question ? [{ id: r.id, question: r.question.key }] : []));
}

// A question row Import doesn't send: its id and its question's key.
export interface Unticked {
  id: string;
  question: string;
}

// What the count before Import asks for (ut99_import_choose): the rows of
// the list `list` as Import would send them.
export function chooseRequest<E>(
  list: number,
  groups: PickGroup<E>[],
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
): { list: number; rows: Pick<E>[]; unticked: Unticked[] } {
  return { list, rows: picksOf(groups, ticked, answers), unticked: untickedOf(groups, ticked) };
}

// What Import sends (ut99_import_apply): the list shown, the digest of the
// files it was read from, and the same rows as the count before it.
export function applyRequest<E>(
  list: number,
  preview: { digest: string; groups: PickGroup<E>[] },
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
): { list: number; digest: string; rows: Pick<E>[]; unticked: Unticked[] } {
  return { ...chooseRequest(list, preview.groups, ticked, answers), digest: preview.digest };
}

// ---- the ticks when the list is read again --------------------------------

// A row as carryChoices sees it: its id, its group and whether the list
// ticks it at first.
export interface CarryRow {
  id: string;
  group: string;
  ticked: boolean;
}

export interface Carried {
  ticked: Set<string>;
  answers: Map<string, boolean>;
  // The rows that start as the new list ticks them and matter: ticked now,
  // or ticked or answered before. Each may sit where the search, the filter
  // or a closed group hides it, so the tab shows all rows and says so.
  reset: string[];
}

// The ticks and answers after the list was read again because it changed:
// a row that is the same as before (`same`) keeps the player's tick and
// answer; any other row (changed or new) starts as the new list ticks it,
// without an answer.
export function carryChoices<R extends CarryRow>(
  before: readonly R[],
  after: readonly R[],
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
  same: (a: R, b: R) => boolean,
): Carried {
  const carried = (r: R) => before.some((b) => b.id === r.id && same(b, r));
  const nowTicked = new Set(after.filter((r) => (carried(r) ? ticked.has(r.id) : r.ticked)).map((r) => r.id));
  const nowAnswers = new Map(
    after.filter((r) => carried(r) && nowTicked.has(r.id) && answers.has(r.id)).map((r) => [r.id, answers.get(r.id) as boolean] as const),
  );
  const reset = after
    .filter((r) => !carried(r) && (r.ticked || ticked.has(r.id) || answers.has(r.id)))
    .map((r) => r.id);
  return { ticked: nowTicked, answers: nowAnswers, reset };
}

// The number of settings the list offers with the answers given (the "of N
// settings" of the count above Import): every row of every group, whatever
// the search or the filter shows.
export function settingsTotal<E>(groups: PickGroup<E>[], answers: ReadonlyMap<string, boolean>): number {
  return groups.flatMap((g) => g.rows).reduce((n, r) => n + rowEntries(r, answers).length, 0);
}

// ---- what the list shows ----------------------------------------------------

// Show: every row, the ticked ones, or the ones not ticked.
export type Show = "all" | "selected" | "unselected";

// A row as the search sees it: the names it is shown under (its group's and
// its own) and the keys of the settings it writes.
export interface FindRow {
  id: string;
  names: readonly string[];
  keys: readonly string[];
}

export interface FindGroup {
  group: string;
  rows: readonly FindRow[];
}

// The words of a search, lowercased; none for a blank search.
export function searchTerms(query: string): string[] {
  return query.toLowerCase().split(/\s+/).filter((t) => t !== "");
}

// Whether a row matches every word of the search, each in one of its names
// or keys, without regard to case. Every row matches a blank search.
export function matchesSearch(row: FindRow, terms: readonly string[]): boolean {
  const hay = [...row.names, ...row.keys].map((s) => s.toLowerCase());
  return terms.every((t) => hay.some((h) => h.includes(t)));
}

// Whether the search or the filter can take a row out of view.
export function filtering(query: string, show: Show): boolean {
  return show !== "all" || searchTerms(query).length > 0;
}

// The ids of the rows in view for this search and filter, with the ticks as
// they are. Taken when the search or the filter changes and kept while boxes
// are ticked or cleared, so a row clicked under Selected or Not selected
// stays where it is (and keeps the focus) until the view is taken again.
export function viewOf(groups: readonly FindGroup[], query: string, show: Show, ticked: ReadonlySet<string>): Set<string> {
  const terms = searchTerms(query);
  return new Set(
    groups
      .flatMap((g) => g.rows)
      .filter((r) => (show === "all" || (show === "selected") === ticked.has(r.id)) && matchesSearch(r, terms))
      .map((r) => r.id),
  );
}

// Whether the rows kept in view are no longer the ones this search and
// filter would show with the ticks as they are now.
export function viewStale(
  view: ReadonlySet<string>,
  groups: readonly FindGroup[],
  query: string,
  show: Show,
  ticked: ReadonlySet<string>,
): boolean {
  const now = viewOf(groups, query, show, ticked);
  return now.size !== view.size || [...now].some((id) => !view.has(id));
}

// A group's rows against the view: how many are shown and how many of the
// hidden ones are ticked. The group's box still ticks or clears all of its
// rows, the hidden ones too; `hidden` is what its header says about that.
export interface GroupView {
  shown: number;
  hidden: number;
  hiddenTicked: number;
}

export function groupView(ids: readonly string[], view: ReadonlySet<string> | null, ticked: ReadonlySet<string>): GroupView {
  const hiddenIds = view === null ? [] : ids.filter((id) => !view.has(id));
  return {
    shown: ids.length - hiddenIds.length,
    hidden: hiddenIds.length,
    hiddenTicked: hiddenIds.filter((id) => ticked.has(id)).length,
  };
}
