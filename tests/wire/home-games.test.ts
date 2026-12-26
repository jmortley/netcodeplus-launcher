// Home, games first: UT4's card, the top-bar pins and the "Needs attention" list.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  gamePin,
  homeAttention,
  topbarChoices,
  ut4HomeCard,
  ut99Attention,
  type AttentionFacts,
  type Ut4HomeFacts,
} from "../../src/home-games.js";
import { topbarGame, type Ut99HomeFacts } from "../../src/ut99-home.js";
import { UFC_DISCORD } from "../../src/ut2004-view.js";

const UT4: Ut4HomeFacts = { known: true, installs: 1, pluginOutdated: false, build: 329, offered: 329, paksBehind: 0 };
const card = (f: Partial<Ut4HomeFacts>) => ut4HomeCard({ ...UT4, ...f });
const buttons = (f: Partial<Ut4HomeFacts>): string[] => (card(f)?.buttons ?? []).map((b) => `${b.action}:${b.label}`);

test("UT4's card says nothing until the installs were looked for", () => {
  assert.equal(card({ known: false, installs: 0 }), null);
});

test("with no install the card leads to UT4's page, and never offers Play", () => {
  assert.equal(card({ installs: 0 })?.title, "Not set up yet");
  assert.deepEqual(buttons({ installs: 0 }), ["open:Set up"]);
  // No install wins over anything a stale status says.
  assert.deepEqual(buttons({ installs: 0, pluginOutdated: true }), ["open:Set up"]);
});

test("a NetcodePlus that is behind turns Play into Update", () => {
  assert.deepEqual(buttons({ pluginOutdated: true, build: 328 }), ["play:Update"]);
  assert.equal(card({ pluginOutdated: true, build: 328 })?.line, "NetcodePlus build 329");
  assert.equal(card({ pluginOutdated: true, offered: null })?.line, "NetcodePlus has a new build");
});

test("a current install is ready, and says how many paks are behind", () => {
  assert.deepEqual(buttons({}), ["play:Play"]);
  assert.equal(card({})?.line, "NetcodePlus 329");
  assert.equal(card({ paksBehind: 1 })?.line, "NetcodePlus 329 · 1 content pak behind");
  assert.equal(card({ paksBehind: 3 })?.line, "NetcodePlus 329 · 3 content paks behind");
  assert.equal(card({ build: null })?.line, "NetcodePlus");
});

test("the pins and the menu offer only installed games, and nothing with one game", () => {
  assert.deepEqual(topbarChoices(false, false), ["ut4"]);
  assert.deepEqual(topbarChoices(true, false), ["ut4", "ut99"]);
  assert.deepEqual(topbarChoices(true, true), ["ut4", "ut99", "ut2004"]);
  assert.equal(gamePin("ut4", "ut4", topbarChoices(false, false)), null);
  const two = topbarChoices(false, true);
  assert.deepEqual(gamePin("ut4", "ut4", two), { on: true, label: "Top bar plays this" });
  assert.deepEqual(gamePin("ut2004", "ut4", two), { on: false, label: "Make top bar game" });
  assert.equal(gamePin("ut99", "ut4", two), null);
});

test("exactly one pin is on, and it is the game the top bar starts", () => {
  for (const saved of [null, "ut4", "ut99", "ut2004", "nonsense"]) {
    for (const [has99, has04] of [[true, true], [true, false], [false, true]] as const) {
      const chosen = topbarGame(has99, saved, has04);
      const choices = topbarChoices(has99, has04);
      const on = choices.filter((g) => gamePin(g, chosen, choices)?.on);
      assert.deepEqual(on, [chosen], `${saved} ${has99} ${has04}`);
    }
  }
});

const QUIET: AttentionFacts = {
  ut4Installs: 1,
  pluginOutdated: false,
  offered: 329,
  paksBehind: 0,
  paksMissing: false,
  paksMb: 0,
  anticheat: null,
  ut99: null,
};
const rows = (f: Partial<AttentionFacts>): string[] =>
  homeAttention({ ...QUIET, ...f }).map((r) => `${r.game}|${r.text}|${r.label}|${r.nav}|${r.run ?? "-"}`);

test("nothing waiting means an empty list", () => {
  assert.deepEqual(rows({}), []);
});

test("UT4's rows run their update on UT4's page", () => {
  assert.deepEqual(rows({ pluginOutdated: true }), ["UT4|NetcodePlus update available (build 329)|Update|ut4|plugin"]);
  assert.deepEqual(rows({ paksBehind: 3, paksMb: 259 }), ["UT4|3 content paks out of date (~259 MB)|Update paks|ut4|paks"]);
  assert.deepEqual(rows({ paksBehind: 1, paksMb: 2 }), ["UT4|1 content pak out of date (~2 MB)|Update paks|ut4|paks"]);
  assert.deepEqual(rows({ paksBehind: 10, paksMissing: true, paksMb: 259 }), [
    "UT4|Content paks not installed (~259 MB)|Install paks|ut4|paks",
  ]);
  assert.deepEqual(rows({ anticheat: "update" }), ["UT4|UT4AC update available|Open UT4|ut4|-"]);
  assert.deepEqual(rows({ anticheat: "review" }), ["UT4|UT4AC wants to monitor something new|Review|addons|-"]);
});

test("NetcodePlus comes before the paks, and UT99 after UT4", () => {
  const all = rows({ pluginOutdated: true, paksBehind: 2, paksMb: 9, ut99: "Update available" });
  assert.deepEqual(all.map((r) => r.split("|")[2]), ["Update", "Update paks", "Open UT99"]);
});

test("without a UT4 install its rows stay away, UT99's does not", () => {
  assert.deepEqual(rows({ ut4Installs: 0, pluginOutdated: true, paksBehind: 3, anticheat: "review", ut99: "Update available" }), [
    "UT99|Update available|Open UT99|ut99|-",
  ]);
});

const UT99: Ut99HomeFacts = {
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

test("UT99 asks for attention only for what its card would also say", () => {
  assert.equal(ut99Attention(UT99), null);
  assert.equal(ut99Attention({ ...UT99, update: true }), "Update available");
  assert.equal(ut99Attention({ ...UT99, blocked: true }), "Setup isn't finished");
  assert.equal(ut99Attention({ ...UT99, known: false, failed: true }), "UT99 needs a look");
  assert.equal(ut99Attention({ ...UT99, refused: true, tag: null }), "UT99 needs a look");
  // Not installed, not read yet, or busy: nothing to nag about.
  assert.equal(ut99Attention({ ...UT99, tag: null, update: true }), null);
  assert.equal(ut99Attention({ ...UT99, known: false }), null);
  assert.equal(ut99Attention({ ...UT99, working: true, update: true }), null);
  assert.equal(ut99Attention({ ...UT99, running: true, update: true }), null);
});

// Home's slots and the code's game ids are written in two files.
test("every game the top bar can start has a card and a pin on Home", () => {
  const html = readFileSync("index.html", "utf8");
  for (const g of topbarChoices(true, true)) {
    assert.equal(html.includes(`id="dash-${g}"`), true, g);
    assert.equal(html.includes(`data-topbar-pin="${g}"`), true, g);
  }
});

// About sits on the Launcher page. The UT2004 credit shows wherever the tab
// does, and its link is the same invite the tab's own Discord button opens.
test("About credits Fallacy for the UT2004 tab", () => {
  const html = readFileSync("index.html", "utf8");
  const about = html.slice(html.indexOf('id="view-launcher"'));
  const credit = about.slice(about.indexOf('<p class="src ut2004-only" hidden>'));
  assert.equal(credit.startsWith("<p"), true, "the UT2004 credit is in About");
  const line = credit.slice(0, credit.indexOf("</p>"));
  assert.equal(line.includes("<strong>Fallacy</strong>"), true);
  assert.equal(line.includes(`data-extlink="${UFC_DISCORD}"`), true);
});
