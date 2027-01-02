// Private access: what it says in each state the backend can be in, and that
// nothing about the season shows before the server has confirmed the player.
// `season-views.json` is what the real states send (src-tauri/src/season).

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { seasonBridge } from "../../src/season-bridge.js";
import {
  clock,
  countdown,
  seasonHtml,
  sessionLeft,
  SIGN_IN_PAGE,
  type Action,
  type Notice,
  type SeasonView,
} from "../../src/season-view.js";

const VIEWS = JSON.parse(readFileSync("tests/wire/season-views.json", "utf8")) as Record<
  string,
  SeasonView
>;

function view(name: string, changes: Partial<SeasonView> = {}): SeasonView {
  const found = VIEWS[name];
  if (!found) throw new Error(`no view ${name}`);
  return { ...found, ...changes };
}

const text = (html: string) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();

// The buttons offered, as "action" or "action (off)".
const offered = (html: string) =>
  [...html.matchAll(/data-season="(\w+)"( disabled)?/g)].map(
    (m) => (m[1] as Action) + (m[2] ? " (off)" : ""),
  );

test("each state offers what can be done in it", () => {
  const all = Object.fromEntries(
    Object.keys(VIEWS).map((name) => [name, offered(seasonHtml(view(name)))]),
  );
  assert.deepEqual(all, {
    loading: [],
    idle: ["sign_in"],
    starting: ["cancel"],
    pairing: ["open_browser", "cancel"],
    browser_failed: ["open_browser", "cancel"],
    trouble: ["open_browser", "cancel"],
    checking: ["cancel"],
    signed_in: ["sign_out"],
    signing_out: [],
    signed_out_unfinished: ["sign_in", "sign_out"],
    rate_limited: ["sign_in (off)"],
    not_checked: ["retry", "sign_out"],
  });
  assert.deepEqual(offered(seasonHtml(view("checking", { can_cancel: false }))), ["sign_out"]);
  assert.equal(text(seasonHtml(view("not_checked"))).includes("sign out before switching accounts"), true);
});

test("a listener failure can be retried without starting an unobservable restore", async () => {
  let subscriptions = 0;
  const steps: string[] = [];
  const bridge = seasonBridge(
    async (command) => {
      steps.push(command);
      return view("idle");
    },
    async () => {
      if (++subscriptions === 1) throw new Error("listener unavailable");
    },
    (next) => steps.push(next.phase),
    () => steps.push("unavailable"),
  );
  await bridge.connect();
  await bridge.ask("status");
  assert.deepEqual(steps, ["unavailable"]);
  await bridge.connect();
  assert.deepEqual(steps, ["unavailable", "restore", "idle"]);
});

test("a change during reconnect is read even when it beats the restore reply", async () => {
  let changed!: () => void;
  let first = true;
  const painted: string[] = [];
  const bridge = seasonBridge(
    async (command) => {
      if (first) {
        first = false;
        throw new Error("no initial reply");
      }
      if (command === "status") return view("idle", { revision: 2 });
      changed();
      return view("checking", { can_cancel: false });
    },
    async (listener) => { changed = listener; },
    (next) => painted.push(next.phase),
    () => painted.push("unavailable"),
  );
  await bridge.connect();
  await bridge.connect();
  assert.deepEqual(painted, ["unavailable", "checking", "idle"]);
});

test("a lost command reply recovers the controls without repeating the action", async () => {
  const commands: string[] = [];
  const painted: string[] = [];
  let subscriptions = 0;
  const bridge = seasonBridge(
    async (command) => {
      commands.push(command);
      if (command === "sign_in") throw new Error("lost reply");
      return view("idle");
    },
    async () => ++subscriptions,
    (next, force) => painted.push(`${next.phase} ${force}`),
    () => painted.push("unavailable"),
  );
  await bridge.connect();
  await bridge.ask("sign_in", true);
  await bridge.ask("status");
  await bridge.connect();
  assert.equal(subscriptions, 1);
  assert.deepEqual(commands, ["restore", "sign_in", "restore"]);
  assert.deepEqual(painted, ["idle true", "unavailable", "idle true"]);
});

test("a focus refresh at the same revision cannot hide a failed click", async () => {
  let rejectClick!: () => void;
  const delayed = new Promise<SeasonView>((_, reject) => {
    rejectClick = () => reject(new Error("lost click"));
  });
  const painted: string[] = [];
  const bridge = seasonBridge(
    async (command) => command === "sign_in" ? delayed : view("idle"),
    async () => {},
    (next, force) => { if (force) painted.push(next.phase); },
    () => painted.push("unavailable"),
  );
  await bridge.connect();
  const click = bridge.ask("sign_in", true);
  await bridge.ask("status");
  rejectClick();
  await click;
  await bridge.connect();
  assert.deepEqual(painted, ["idle", "unavailable", "idle"]);
});

test("an old rejected status cannot replace a newer native answer", async () => {
  let rejectOld!: () => void;
  const delayed = new Promise<SeasonView>((_, reject) => {
    rejectOld = () => reject(new Error("delayed"));
  });
  const painted: string[] = [];
  const bridge = seasonBridge(
    async (command) => command === "status" ? delayed : view("idle"),
    async () => {},
    (next) => painted.push(next.phase),
    () => painted.push("unavailable"),
  );
  await bridge.connect();
  const old = bridge.ask("status");
  await bridge.ask("sign_out", true);
  rejectOld();
  await old;
  assert.deepEqual(painted, ["idle", "idle"]);
});

test("every command the page asks for is there, and only with the feature", () => {
  const lib = readFileSync("src-tauri/src/lib.rs", "utf8").replace(/\r\n/g, "\n");
  const there = [...lib.matchAll(/#\[cfg\(feature = "season"\)\]\n +season::season_(\w+),/g)].map(
    (m) => m[1],
  );
  const buttons: Action[] = ["sign_in", "open_browser", "cancel", "retry", "sign_out"];
  assert.deepEqual(there.sort(), ["status", "restore", ...buttons].sort());
  assert.equal(lib.split("season::season_").length - 1, there.length);
});

test("the season shows only when signed in", () => {
  for (const name of Object.keys(VIEWS)) {
    const html = seasonHtml(view(name));
    assert.equal(html.includes("Private access"), true, name);
    const inside = /Elimination|Season 6|Roster|Player One|elim|UT4 name|quiet_fox/i.test(html);
    assert.equal(inside, name === "signed_in", name);
  }
});

test("the page has no word for the season of its own", () => {
  for (const file of ["src/season-view.ts", "src/season-bridge.ts", "src/season.ts", "src/season.css"]) {
    assert.equal(/elim|season 6|s6/i.test(readFileSync(file, "utf8")), false, file);
  }
});

test("signed in: the roster name, when it ends, and no claim about Discord", () => {
  const said = text(seasonHtml(view("signed_in")));
  assert.equal(said.includes("Elimination Season 6"), true);
  assert.equal(said.includes("Roster name: Player One"), true);
  assert.equal(said.includes("7 h 59 min"), true);
  assert.equal(/discord|verified/i.test(said), false);
});

test("signed in: the name for the game is shown as it came, to read only", () => {
  const html = seasonHtml(view("signed_in"));
  const said = text(html);
  assert.equal(view("signed_in").player_name, "quiet_fox_7b3f");
  assert.equal(said.includes("UT4 name: quiet_fox_7b3f"), true);
  // It is a suggestion, and no promise about what the game does with it.
  assert.equal(said.includes("Suggested to the game"), true);
  assert.equal(said.includes("change it in the game"), true);
  assert.equal(/<(input|textarea|select|a)\b|contenteditable/i.test(html), false);
  assert.deepEqual(offered(html), ["sign_out"]);
  // The label of the organizers stays what it was.
  assert.equal(said.includes("Roster name: Player One"), true);
});

test("signed in to a server that suggests no name: nothing is said about one", () => {
  for (const player_name of [null, undefined as unknown as null, ""]) {
    const html = seasonHtml(view("signed_in", { player_name }));
    assert.equal(/UT4 name|Suggested|null|undefined/i.test(text(html)), false);
    assert.equal(text(html).includes("Roster name: Player One"), true);
    assert.deepEqual(offered(html), ["sign_out"]);
  }
});

test("the page never hands a name to the backend", () => {
  // The calls there are send the command alone, and nothing from the page. But
  // for two, whose words are a renderer's and five categories' (the backend
  // takes no others: season-download.test.ts).
  const more = {
    "src/season.ts": [],
    "src/season-download.ts": ["{ renderer: command }", "{ categories: [...picked] }"],
  };
  for (const [file, expected] of Object.entries(more)) {
    const source = readFileSync(file, "utf8");
    assert.equal(/player_name|nickname/i.test(source), false, file);
    const calls = source.split(/\binvoke\b(?=[<(])/).slice(1);
    assert.equal(calls.length, file === "src/season.ts" ? 1 : 5, file);
    const sent = calls.flatMap((call) => {
      const found = /^(?:<\w+>)?\(([`"])season_[^`"]*\1(?:, (\{[^}]*\}))?\)/.exec(call);
      assert.notEqual(found, null, `${file}: ${call.slice(0, 80)}`);
      return found?.[2] ? [found[2]] : [];
    });
    assert.deepEqual(sent, expected, file);
  }
});

test("what the backend sends is never HTML", () => {
  const bad = `<img src=x onerror="alert(1)">'`;
  const signedIn = seasonHtml(view("signed_in", { name: bad, title: bad }));
  const named = seasonHtml(view("signed_in", { player_name: bad }));
  const pairing = seasonHtml(view("pairing", { code: bad }));
  for (const html of [signedIn, named, pairing]) {
    assert.equal(html.includes("<img"), false);
    assert.equal(html.includes("&lt;img src=x onerror=&quot;alert(1)&quot;&gt;&#39;"), true);
  }
});

test("the code comes with the warning, the page and the time left", () => {
  const html = seasonHtml(view("pairing"));
  const said = text(html);
  assert.equal(said.includes("ABCD-2345"), true);
  assert.equal(said.includes("Only enter the code from your own launcher."), true);
  assert.equal(said.includes("It works for 5:00 more"), true);
  // In the order the page asks for them.
  assert.equal(said.includes("Enter this code there, then sign in with Discord"), true);
  assert.equal(SIGN_IN_PAGE, "https://ut4stats.com/api/season/link/");
  assert.equal(html.includes(`data-copy="${SIGN_IN_PAGE}"`), true);
  // The code is not in an address, and there is no button that copies it.
  assert.equal(/(href|data-[a-z]+)="[^"]*ABCD/.test(html), false);
  assert.equal(said.includes("didn't open"), false);

  const failed = text(seasonHtml(view("browser_failed")));
  assert.equal(failed.includes("Your browser didn't open."), true);
  assert.equal(failed.includes(SIGN_IN_PAGE), true);
  assert.equal(failed.includes("ABCD-2345"), true);
  assert.equal(text(seasonHtml(view("trouble"))).includes("Still trying…"), true);
});

test("every reason has its own words", () => {
  const notices: Notice[] = [
    "closed",
    "code_expired",
    "not_completed",
    "rate_limited",
    "unavailable",
    "bad_reply",
    "not_saved",
    "not_read",
    "session_ended",
    "session_expired",
    "signed_out",
  ];
  const said = notices.map((notice) => text(seasonHtml(view("idle", { notice }))));
  assert.equal(new Set(said).size, notices.length);
  for (const words of said) assert.equal(/undefined|null/.test(words), false, words);
  // It may have been cancelled, or Discord may have failed.
  assert.equal(/not approved|not on the|rejected|denied/i.test(said[2]), false);
  assert.equal(said[2].includes("may have been cancelled"), true);
});

test("an unfinished sign-out says what is left where", () => {
  const left = (remote_left: boolean, local_left: boolean) => {
    const said = text(seasonHtml(view("signed_out_unfinished", { remote_left, local_left })));
    return [
      said.includes("server didn't confirm"),
      said.includes("couldn't be removed from your PC"),
      said.includes("may sign you in again"),
    ];
  };
  assert.deepEqual(left(true, true), [true, true, true]);
  assert.deepEqual(left(true, false), [true, false, false]);
  assert.deepEqual(left(false, true), [false, true, false]);
  assert.deepEqual(left(false, false), [false, false, false]);
  const stuck = seasonHtml(view("signed_out_unfinished", { can_finish: false }));
  assert.deepEqual(offered(stuck), ["sign_in"]);
});

test("the sign-out warning gives the Season 6 server deadline", () => {
  for (const remote_left of [true, false]) {
    const said = text(seasonHtml(view("signed_out_unfinished", { remote_left })));
    assert.equal(said.includes("one hour after you start signing in"), remote_left);
    assert.equal(said.includes("8 hours"), false);
  }
});

test("times", () => {
  assert.deepEqual([300, 299.2, 61, 9, 0, -3, 3723].map(clock), [
    "5:00",
    "5:00",
    "1:01",
    "0:09",
    "0:00",
    "0:00",
    "1:02:03",
  ]);
  assert.deepEqual([28786, 3600, 3599, 60, 59, 0].map(sessionLeft), [
    "7 h 59 min",
    "1 h 0 min",
    "59 min",
    "1 min",
    "59 s",
    "0 s",
  ]);
  assert.equal(countdown(view("idle")), null);
  assert.equal(countdown(view("rate_limited"))?.seconds, 60);
  assert.equal(countdown(view("pairing"))?.seconds, 300);
  assert.equal(countdown(view("signed_in"))?.seconds, 28786);
});
