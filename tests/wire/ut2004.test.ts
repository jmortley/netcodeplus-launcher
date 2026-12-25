// The UT2004 tab: what it offers in each state, and that nothing from a
// file, a server or the bot gets into the page as HTML.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  browserActionsHtml,
  browserDetailHtml,
  browserListHtml,
  browserRows,
  discordHtml,
  homeCard,
  mouseHtml,
  newReadyCheck,
  newTeam,
  pollDelay,
  playHtml,
  pugHtml,
  readPug,
  serversHtml,
  settingsHtml,
  undoBackup,
  updatesHtml,
  type Pug,
  type ServerRow,
  type Ut2004Status,
} from "../../src/ut2004-view.js";
import { refill, typed, type MouseBoxes } from "../../src/ut2004-mouse.js";
import { topbarGame } from "../../src/ut99-home.js";

const S: Ut2004Status = {
  root: "C:\\UT2004",
  found: [],
  running: false,
  busy: false,
  testing_channel: false,
  high_priority: false,
  full_screen: false,
  signed: false,
  manifest_error: null,
  offer: null,
  has_testing: true,
  applied: null,
  interrupted: false,
  requires_admin: false,
  presets: [],
  settings_error: null,
  mouse: { sensitivity: 0.25, fov: 95, speed: 2, look_speed: 2 },
  mouse_notes: [],
  mouse_error: null,
  content_total: 0,
  content_missing: 0,
  content_missing_bytes: 0,
  backups: [],
  pug_configured: true,
  pug_linked: true,
  pug_modes: [["default", "TAM 4v4"], ["wipeout", "Wipeout"]],
};
const actions = (html: string): string[] =>
  [...html.matchAll(/data-ut2004="([^"]+)"([^>]*)/g)].map((m) => m[1] + (/ disabled/.test(m[2] ?? "") ? ":off" : ""));
const pug = (p: Pug | null, s = S): string[] => actions(pugHtml(s, p, new Map(), false));

test("a release candidate is offered only to those who ask", () => {
  assert.deepEqual(actions(updatesHtml(S, false)), []);
  assert.equal(/testing builds/.test(updatesHtml(S, false)), true);
  const offer = { tag: "3374-rc3", size_bytes: 47e6, note: null, testing: true, installed: false };
  assert.deepEqual(actions(updatesHtml({ ...S, offer }, false)), ["patch"]);
  assert.deepEqual(actions(updatesHtml({ ...S, offer, running: true }, false)), ["patch:off"]);
  assert.deepEqual(actions(updatesHtml({ ...S, offer: { ...offer, installed: true } }, false)), []);
});

test("PUG buttons follow the player's state", () => {
  assert.deepEqual(pug({ state: "idle" }), ["unlink", "join", "join"]);
  assert.deepEqual(pug({ state: "queued", mode: "wipeout" }), ["unlink", "join", "leave"]);
  assert.deepEqual(pug({ state: "readycheck" }), ["unlink", "ready"]);
  assert.deepEqual(pug({ state: "readycheck", you_readied: true }), ["unlink"]);
  assert.deepEqual(pug({ state: "starting" }), ["unlink"]);
  assert.equal(/\.launchertoken/.test(pugHtml({ ...S, pug_linked: false }, null, new Map(), false)), true);
  assert.equal(pugHtml({ ...S, pug_configured: false }, null, new Map(), false), "");
});

test("an answer the tab doesn't know is not used", () => {
  assert.equal(readPug("nonsense"), null);
  assert.equal(readPug('{"state":"exploded"}'), null);
  assert.equal(readPug('{"state":"queued"}')?.state, "queued");
});

test("a ready check alerts once, and not after readying up", () => {
  assert.equal(newReadyCheck({ state: "queued" }, { state: "readycheck" }), true);
  assert.equal(newReadyCheck({ state: "readycheck" }, { state: "readycheck" }), false);
  assert.equal(newReadyCheck(null, { state: "readycheck", you_readied: true }), false);
  assert.equal(pollDelay({ state: "queued" }, false) < pollDelay({ state: "idle" }, true), true);
});

test("full screen can be chosen while the game is closed", () => {
  const box = (more: Partial<Ut2004Status>): string =>
    /data-ut2004-option="full_screen"([^>]*)/.exec(playHtml({ ...S, ...more }, false))?.[1] ?? "none";
  assert.equal(box({}), "");
  assert.equal(box({ full_screen: true }), " checked");
  assert.equal(box({ full_screen: true, running: true }), " checked disabled");
  assert.equal(box({ full_screen: null }), "none");
});

test("a game set to run as administrator says so, and offers to undo it", () => {
  assert.equal(playHtml(S, false).includes("Run as administrator"), false);
  const html = playHtml({ ...S, requires_admin: true }, false);
  assert.equal(html.includes("Windows asks for permission each time it starts"), true);
  const clear = (more: Partial<Ut2004Status>, locked = false): string =>
    /data-ut2004="clear-admin"([^>]*)/.exec(playHtml({ ...S, requires_admin: true, ...more }, locked))?.[1] ?? "none";
  assert.equal(clear({}), "");
  assert.equal(clear({ running: true }), " disabled");
  assert.equal(clear({}, true), " disabled");
});

test("the player is told their team once, and again when it changes", () => {
  const on = (team: "red" | "blue", pug_id = 7): Pug => ({ state: "idle", match: { pug_id, mode: "wipeout", team } });
  assert.equal(newTeam({ state: "starting" }, on("red")), "red");
  assert.equal(newTeam(on("red"), on("red")), null);
  assert.equal(newTeam(on("red"), on("blue")), "blue");
  assert.equal(newTeam(on("red"), on("red", 8)), "red");
  assert.equal(newTeam(on("red"), { state: "idle" }), null);
  // The launcher was only just opened: the banner is enough.
  assert.equal(newTeam(null, on("red")), null);
  assert.equal(/ut2004-team-blue[^]*BLUE team[^]*PUG #7, Wipeout/.test(pugHtml(S, on("blue"), new Map(), false)), true);
  assert.equal(pugHtml(S, { state: "idle" }, new Map(), false).includes("ut2004-team"), false);
  assert.equal(readPug('{"state":"idle","match":{"pug_id":1,"mode":"1v1","team":"\\"><img>"}}')?.match, undefined);
});

test("text from outside is escaped", () => {
  const bad = '"><img src=x onerror=alert(1)>';
  const change = { file: "User.ini", section: bad, key: bad, current: [bad], wanted: [bad] };
  const all = [
    settingsHtml({ ...S, presets: [{ id: bad, name: bad, description: bad, changes: [change] }],
      backups: [{ id: bad, taken_at: bad, reason: bad }], settings_error: bad }, { folder: bad, personal: false, changes: [change] }, false),
    serversHtml([{ name: bad, address: bad, info: { name: bad, map: bad, game_type: bad, players: 1, max_players: 8, ping_ms: 5,
      roster: { list: [{ name: bad, score: 1, team: "red" }], red: 1, blue: 0 } } }], false, false),
    pugHtml(S, { state: "queued", mode: bad }, new Map([["default", bad]]), false),
    updatesHtml({ ...S, manifest_error: bad, offer: { tag: bad, size_bytes: 1, note: bad, testing: true, installed: false } }, false),
  ].join("");
  assert.equal(!all.includes("<img"), true);
});

test("a preset can be undone once it has been applied, until something is restored", () => {
  const presets = [{ id: "tam", name: "TAM", description: "", changes: [] }];
  const b = (id: string, reason: string) => ({ id, taken_at: "2026-01-01T00:00:00Z", reason });
  const undo = (backups: Ut2004Status["backups"], more = {}): string[] =>
    actions(settingsHtml({ ...S, presets, backups, ...more }, null, false)).filter((a) => a.startsWith("undo-preset"));
  assert.deepEqual(undo([]), ["undo-preset:off"]);
  const applied = [b("3", "Before a mouse change"), b("2", "Before TAM"), b("1", "Before TAM")];
  assert.deepEqual(undo(applied), ["undo-preset"]);
  assert.equal(undoBackup({ ...S, backups: applied }, "TAM")?.id, "2");
  assert.deepEqual(undo(applied, { running: true }), ["undo-preset:off"]);
  assert.deepEqual(undo([b("4", "Before restoring a backup"), ...applied]), ["undo-preset:off"]);
  assert.deepEqual(undo([b("5", "Before TAM"), b("4", "Before restoring a backup"), ...applied]), ["undo-preset"]);
});

test("live games come first and can be watched; empty servers can only be joined", () => {
  const info = { name: "x", map: "DM-Rankin", game_type: "TAM", players: 0, max_players: 8, ping_ms: 40,
    roster: { list: [], red: null, blue: null } };
  const html = serversHtml([
    { name: "Empty", address: "1.1.1.1:1", info },
    { name: "Down", address: "1.1.1.1:2", info: null },
    { name: "Busy", address: "1.1.1.1:3", info: { ...info, players: 2,
      roster: { list: [{ name: "low", score: 1, team: "red" }, { name: "high", score: 9, team: "red" }], red: 3, blue: 5 } } },
  ], false, false);
  assert.deepEqual(actions(html), ["servers", "spectate", "join-server", "join-server", "join-server"]);
  assert.equal(html.indexOf("Busy") < html.indexOf("Empty"), true);
  assert.equal(html.indexOf("high") < html.indexOf("low<"), true);
  assert.equal(serversHtml([], false, false).includes("Nobody is playing"), true);
});

test("Home shows a card only with the game there, and the PUG first", () => {
  assert.equal(homeCard(null, null, false), null);
  assert.equal(homeCard({ ...S, root: null }, null, false), null);
  assert.equal(homeCard(S, null, false)?.action, "play");
  assert.equal(homeCard({ ...S, running: true }, null, false)?.off, true);
  assert.equal(homeCard({ ...S, running: true }, { state: "readycheck" }, false)?.action, "ready");
});

test("the top bar starts UT2004 only when chosen and installed", () => {
  assert.equal(topbarGame(false, "ut2004", true), "ut2004");
  assert.equal(topbarGame(true, "ut2004", false), "ut4");
  assert.equal(topbarGame(true, "ut99", true), "ut99");
});

test("the Servers page lists the TAM servers, busiest first, then the community ones", () => {
  const row = (address: string, players: number | null, text = "x"): ServerRow => ({
    address, name: text, info: players === null ? null : { name: text, map: text, game_type: text, players, max_players: 8, ping_ms: 5,
      roster: { list: [{ name: text, score: 1, team: null }], red: null, blue: null } },
  });
  const rows = browserRows([row("down", null), row("empty", 0), row("busy", 8)]);
  assert.deepEqual(rows.map((r) => r.address), ["busy", "empty", "down"]);
  assert.deepEqual(actions(browserListHtml(rows, [row("other", 2)], null, "busy")), ["select", "select", "select", "select"]);
  assert.deepEqual(actions(browserActionsHtml(rows[0], true, false)), ["join-server", "spectate"]);
  assert.deepEqual(actions(browserActionsHtml(rows[0], false, false)), ["join-server:off", "spectate:off"]);
  assert.deepEqual(actions(browserActionsHtml(null, true, false)), ["join-server:off", "spectate:off"]);
  assert.equal(browserDetailHtml(rows[2]).includes("didn't answer"), true);

  const typed = (game_type: string): ServerRow => ({ ...rows[0], info: { ...rows[0].info!, game_type, map: "DM-A" } });
  assert.equal(browserListHtml([typed("xDeathMatch")], [], null, null).includes(">DM-A<"), true);
  assert.equal(browserListHtml([typed("TeamArenaMaster")], [], null, null).includes(">TAM in DM-A<"), true);
  assert.equal(browserListHtml(rows, null, null, null).includes("Looking for community servers"), true);
  assert.equal(browserListHtml(rows, [], null, null).includes("No community servers with players"), true);

  const bad = '"><img src=x onerror=alert(1)>';
  const evil = row(bad, 1, bad);
  const html = browserListHtml([evil], [evil], bad, bad) + browserDetailHtml(evil) + browserActionsHtml(evil, true, false);
  assert.equal(html.includes("<img"), false);
});

test("the Discord button needs an invite", () => {
  assert.equal(discordHtml(""), "");
  assert.equal(discordHtml("https://discord.gg/x").includes('data-extlink="https://discord.gg/x"'), true);
});

test("the play card optimizes once, and always offers the game's installer", () => {
  const change = { file: "UT2004.ini", section: "a", key: "b", current: [], wanted: ["c"] };
  const at = (changes: Ut2004Status["presets"][number]["changes"]): Ut2004Status => ({
    ...S, root: "C:/UT2004", presets: [{ id: "tam", name: "TAM", description: "", changes }],
  });
  assert.equal(actions(playHtml(at([change]), false)).includes("optimize"), true);
  assert.equal(actions(playHtml(at([]), false)).includes("optimize:off"), true);
  assert.equal(actions(playHtml(at(null), false)).includes("optimize:off"), true);
  assert.equal(actions(playHtml({ ...at([change]), running: true }, false)).includes("optimize:off"), true);
  assert.equal(playHtml(at([]), false).includes("Download UT2004"), true);
});

test("mouse sensitivity matches sens.alde.dev", () => {
  const b: MouseBoxes = { dpi: "800", cm: "", sensitivity: "", fov: "90", speed: "2", ut4: "", ut4fov: "" };
  // The site's own `Te(dpi, fov, speed, cm)`, run under Node.
  for (const [dpi, fov, speed, cm, sens] of [["800","90","2","37","0.439653"],["1600","100","2","30","0.244007"],["400","95","1.5","45","0.913244"]] as [string, string, string, string, string][]) {
    const got = refill({ ...b, dpi, fov, speed, cm }, "cm", "cm");
    assert.equal(got.sensitivity, sens);
    assert.equal(refill({ ...got, cm: "" }, "sensitivity", "sensitivity").cm, cm);
  }
  // A new field of view keeps the distance shown, or the sensitivity typed.
  const now = refill({ ...b, sensitivity: "1" }, "dpi", null);
  assert.equal(refill({ ...now, fov: "180" }, "fov", null).sensitivity, "0.499912");
  const typedSens = refill({ ...now, fov: "180" }, "fov", "sensitivity");
  assert.deepEqual([typedSens.sensitivity, typedSens.cm], ["1", String(Number((Number(now.cm) / 2).toFixed(2)))]);
  // UT4 needs no DPI, and an unfinished box changes nothing.
  assert.equal(refill({ ...b, dpi: "", ut4: "1.39027416", ut4fov: "100" }, "ut4", "sensitivity").sensitivity, "0.439653");
  assert.equal(refill({ ...b, sensitivity: "1", ut4: "2" }, "ut4", "sensitivity").sensitivity, "1");
  assert.equal(typed("1,5"), 1.5);
  assert.equal(Number.isNaN(typed("-1")) && Number.isNaN(typed("")), true);
});

test("the mouse card shows the file's values, or why it can't", () => {
  assert.equal(/name="sensitivity" value="0.25"/.test(mouseHtml(S)), true);
  const broken = mouseHtml({ ...S, mouse: null, mouse_error: "<b>" });
  assert.equal(broken.includes("&lt;b&gt;") && !broken.includes("<form"), true);
});
