// What the private game draws with, and taking settings over from UT4 4.15:
// what the page says and offers. The views are the real backend's
// (`season-download-views.json`), and so are the names it can send
// (`season-import-names.json`, from crates/host/src/season/merge.rs).

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { downloadHtml, type DownloadView } from "../../src/season-download-view.js";
import {
  CATEGORIES,
  importHtml,
  nameOf,
  type Category,
  type Look,
  type Reason,
} from "../../src/season-settings-view.js";

const VIEWS = JSON.parse(readFileSync("tests/wire/season-download-views.json", "utf8")) as Record<
  string,
  DownloadView
>;

function view(name: string, changes: Partial<DownloadView> = {}): DownloadView {
  const found = VIEWS[name];
  if (!found) throw new Error(`no view ${name}`);
  return { ...found, ...changes };
}

const text = (html: string) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();

const buttons = (html: string) =>
  [...html.matchAll(/data-season-import="(\w+)"( disabled)?/g)].map(
    (m) => m[1] + (m[2] ? " (off)" : ""),
  );

// Each box as "mod", "mod (on)" or "mod (off)".
const boxes = (html: string) =>
  [...html.matchAll(/data-season-pick="(\w+)"( checked)?( disabled)?/g)].map(
    (m) => m[1] + (m[2] ? " (on)" : "") + (m[3] ? " (off)" : ""),
  );

const all = new Set<Category>(CATEGORIES);

function source(file: string): string {
  return readFileSync(file, "utf8").replace(/\r\n/g, "\n");
}

// The names of an enum in the backend, as it writes them for the page.
function words(file: string, name: string): string[] {
  const body = new RegExp(`pub enum ${name} \\{([\\s\\S]*?)\\n\\}`).exec(source(file))?.[1] ?? "";
  return [...body.matchAll(/^ {4}([A-Z]\w+),$/gm)].map((m) =>
    m[1].replace(/(?!^)([A-Z])/g, "_$1").toLowerCase(),
  );
}

// ---- The renderer -----------------------------------------------------------

test("the renderer is chosen next to Play, on Windows only", () => {
  const html = downloadHtml(view("dx12"));
  const at = (part: string) => html.indexOf(part);
  assert.equal(at('data-season-download="play"') < at("data-season-renderer"), true);
  assert.equal(at("data-season-renderer") < at('data-season-download="repair"'), true);
  assert.equal(html.includes('<option value="dx12" selected>DirectX 12</option>'), true);
  assert.equal(html.includes('<option value="dx11">DirectX 11</option>'), true);
  assert.equal(html.split(" selected").length, 2);
  for (const name of Object.keys(VIEWS)) {
    const shown = downloadHtml(view(name));
    if (!shown.includes("data-season-renderer")) continue;
    assert.equal(VIEWS[name].platform, "windows-x86_64", name);
    assert.equal(shown.includes('data-season-download="play"'), true, name);
  }
  // Linux has one renderer, so there is nothing to choose.
  assert.equal(downloadHtml(view("installed")).includes("Renderer"), false);
  const busy = downloadHtml(view("dx12", { can_set_renderer: false }));
  assert.equal(/data-season-renderer disabled/.test(busy), true);
});

test("a choice that wasn't saved is said so, and the old one is shown", () => {
  const shown = view("renderer_unsaved");
  const html = downloadHtml(shown);
  assert.equal(shown.renderer, "dx12");
  assert.equal(html.includes('<option value="dx12" selected>'), true);
  assert.equal(text(html).includes("couldn't save this choice"), true);
  assert.equal(html.includes('class="warn"'), true);
});

test("the switch of classic UT4 doesn't speak for the other game", () => {
  const main = source("src/main.ts");
  assert.equal(main.includes("Adds -dx12 to every classic UT4 launch from the launcher."), true);
  assert.equal(main.includes("-dx12 to every game launch"), false);
  // What it says about the private game is in the private build only.
  assert.equal(/\$\{__SEASON_BUILD__ \? " Season 6 [^"]*" : ""\}/.test(main), true);
  assert.equal(main.split("Season 6").length, 2);
});

// ---- Before an import -------------------------------------------------------

test("an import is offered with a game that can be played", () => {
  for (const name of ["dx12", "installed", "idle_installed"]) {
    const html = downloadHtml(view(name));
    assert.deepEqual(buttons(html), ["preview"], name);
    assert.equal(text(html).includes("Import 4.15 Settings"), true, name);
  }
  for (const name of ["installed_unproven", "idle_unproven", "outdated", "game_ready", "launching"]) {
    assert.deepEqual(buttons(downloadHtml(view(name))), [], name);
  }
});

test("five boxes, none of them ticked, and nothing to confirm yet", () => {
  const html = downloadHtml(view("import"));
  assert.deepEqual(boxes(html), ["mod", "hud (off)", "crosshairs", "keybinds", "mouse"]);
  assert.deepEqual(buttons(html), ["apply (off)", "close"]);
  const words = text(html);
  for (const part of [
    "NetcodePlus settings",
    "HUD layout",
    "Crosshairs",
    "Keybinds",
    "Mouse settings",
    "The first two replace a whole file; the others change only these settings in your Season 6 profile.",
    "Replaces Season 6's whole Mod.ini with the one from UT4 4.15.",
    "That includes your choice about sending match statistics.",
    "Already the same. Nothing to import.",
    "16 changes: custom crosshairs on or off,",
    "6 changes: sensitivity, inversion, smoothing, acceleration, acceleration power, acceleration maximum.",
    "Not in Season 6, so left out: Grenade Launcher.",
    "With a key something else in Season 6 uses, so left as it is: Request Rally (used by another action), Move Forward (used by Request Rally).",
    "1 action only Season 6 has: not touched.",
    "Nothing is selected.",
  ]) {
    assert.equal(words.includes(part), true, `${part}: ${words}`);
  }
  // The other buttons would put it away.
  assert.equal(html.includes("data-season-download="), false);
});

test("what is ticked is said before it is confirmed", () => {
  const shown = view("import").import;
  if (!shown) throw new Error("nothing to import");
  const pick = (...picked: Category[]) => importHtml(shown, new Set(picked), true);
  const one = pick("mouse");
  assert.deepEqual(boxes(one), ["mod", "hud (off)", "crosshairs", "keybinds", "mouse (on)"]);
  assert.deepEqual(buttons(one), ["apply", "close"]);
  assert.equal(text(one).includes("Will import: Mouse settings (6 changes). What it replaces is backed up first."), true);
  // One that can't be imported is not ticked, whatever the page believes.
  const every = importHtml(shown, all, true);
  assert.deepEqual(boxes(every), [
    "mod (on)",
    "hud (off)",
    "crosshairs (on)",
    "keybinds (on)",
    "mouse (on)",
  ]);
  const will = /Will import: ([^.]*Mod\.ini[^.]*)\./.exec(text(every))?.[1];
  assert.equal(
    will,
    "NetcodePlus settings (the whole Mod.ini), Crosshairs (16 changes), Keybinds (12 changes), Mouse settings (6 changes)",
  );
  assert.deepEqual(buttons(pick("hud")), ["apply (off)", "close"]);
  assert.deepEqual(buttons(importHtml(shown, all, false)), ["apply (off)", "close"]);
});

test("without a profile of its own the game has to be started once", () => {
  const html = downloadHtml(view("import_changed"), all);
  assert.deepEqual(boxes(html), [
    "mod (on)",
    "hud (on)",
    "crosshairs (off)",
    "keybinds (off)",
    "mouse (off)",
  ]);
  const words = text(html);
  const exact =
    "Launch Season 6 once, close the game, then return here to import your player settings.";
  // Once for the three of them.
  assert.equal(words.split(exact).length, 2);
  assert.equal(words.split("Not available, for the same reason.").length, 3);
  assert.equal(words.includes("Copies UT4 4.15's whole Mod.ini. Season 6 has none yet."), true);
  // Nothing is replaced, so nothing is backed up.
  assert.equal(words.includes("backed up"), false);
  assert.equal(words.includes("so nothing was imported"), true);
});

test("nothing to import, and why", () => {
  const same = downloadHtml(view("import_unchanged"), all);
  assert.deepEqual(boxes(same), CATEGORIES.map((one) => `${one} (off)`));
  assert.deepEqual(buttons(same), ["apply (off)", "close"]);
  assert.equal(text(same).split("Already the same. Nothing to import.").length, 6);

  const missing = text(downloadHtml(view("import_missing")));
  assert.equal(missing.split("UT4 4.15 has no such file on this PC.").length, 4);

  const running = downloadHtml(view("import_running"));
  assert.equal(text(running).includes("Close this game and UT4 4.15 first."), true);
  assert.equal(boxes(running).length, 5);
});

// ---- While it works, and afterwards ------------------------------------------

test("while it works there is nothing to tick or to press twice", () => {
  for (const name of ["comparing", "import_asking", "importing"]) {
    const html = downloadHtml(view(name), all);
    assert.deepEqual([boxes(html), buttons(html)], [[], []], name);
    assert.equal(html.includes("data-season-renderer"), false, name);
  }
});

test("afterwards each category says what became of it", () => {
  const done = downloadHtml(view("import_done"));
  assert.deepEqual(buttons(done), ["close"]);
  const words = text(done);
  for (const part of [
    "NetcodePlus settings: imported.",
    "HUD layout: was the same already, nothing was written.",
    "Mouse settings: imported.",
    "/games/profiles/4711/Backups/2027-01-04_190000Z",
    "close Season 6, copy the folder “Saved” from the backup into /games/profiles/4711 and let it replace the files there.",
  ]) {
    assert.equal(words.includes(part), true, `${part}: ${words}`);
  }
  assert.equal(done.includes('class="warn"'), false);

  const failed = text(downloadHtml(view("import_no_backup")));
  assert.equal(failed.includes("The backup couldn't be made, so nothing was imported."), true);
  assert.equal(failed.includes("NetcodePlus settings: not imported."), true);
  assert.equal(failed.includes("Backup of what was there"), false);

  const broken = text(downloadHtml(view("import_broken")));
  assert.equal(broken.includes("couldn't be put back. Restore it from the backup below."), true);
  const theirs = "HUD layout: not imported. Another program wrote to this file during the import, so it was left as it is now.";
  assert.equal(broken.includes(theirs), true, broken);
  assert.equal(broken.includes("Keybinds: not imported. Season 6's own settings are as they were."), true);
  assert.equal(broken.includes("/games/profiles/4711/Backups/"), true);

  assert.equal(broken.includes("import was undone"), false, broken);
  assert.equal(broken.includes("not every file is as it was before"), true);
  // Without a copy there is nothing to go back to.
  const lost = (outcome: "broken" | "kept") =>
    text(
      importHtml(
        { looks: [], done: { outcomes: [["hud", outcome]], backup: null, problem: "write" } },
        all,
        true,
      ),
    );
  assert.equal(/backup/i.test(lost("broken")), false, lost("broken"));
  assert.equal(lost("kept").includes("so the import was undone."), true);

  // On Windows, and with a name that could be markup.
  const html = importHtml(
    {
      looks: [],
      done: {
        outcomes: [["mod", "imported"]],
        backup: "C:\\<b>\\329\\Backups\\now",
        problem: null,
      },
    },
    all,
    true,
  );
  assert.equal(html.includes("<b>"), false);
  assert.equal(html.includes("into <span class=\"season-place\">C:\\&lt;b&gt;\\329</span>"), true);
});

// ---- The words ---------------------------------------------------------------

test("every name the backend can send has words", () => {
  const names = JSON.parse(readFileSync("tests/wire/season-import-names.json", "utf8")) as string[];
  const known = names.filter((name) => name !== "other");
  assert.equal(known.length, names.length - 1);
  for (const name of known) assert.notEqual(nameOf(name), null, name);
  assert.equal(new Set(known.map(nameOf)).size, known.length);
  for (const name of ["other", "toString", "constructor", "<img>"]) {
    assert.equal(nameOf(name), null, name);
  }
});

test("every category, state and reason of the backend is known here", () => {
  const file = "crates/host/src/season/import.rs";
  assert.deepEqual(words(file, "Category"), [...CATEGORIES]);
  assert.deepEqual(words(file, "State"), ["available", "unchanged", "unavailable"]);
  assert.deepEqual(words(file, "Outcome"), ["imported", "unchanged", "kept", "changed", "broken"]);
  assert.deepEqual(words(file, "Problem"), ["backup", "write"]);
  assert.deepEqual(words("crates/host/src/season/merge.rs", "Why"), [
    "not_in_season",
    "reticle",
    "key",
    "conflict",
  ]);
  const reasons = words(file, "Reason") as Reason[];
  assert.equal(reasons.length, 12);
  const base = view("import").import?.looks[0] as Look;
  const said = reasons.map((reason) => {
    const look: Look = { ...base, state: "unavailable", reason };
    return text(importHtml({ looks: [look], done: null }, all, true));
  });
  assert.equal(new Set(said).size, reasons.length);
  for (const one of said) assert.equal(/undefined|null|NaN/.test(one), false, one);
});

test("skipped ones are grouped by their reason", () => {
  const base = view("import").import?.looks[2] as Look;
  const skipped: Look["skipped"] = [
    { what: "Sniper_Settings", why: "reticle", holder: null },
    { what: "other", why: "not_in_season", holder: null },
    { what: "other", why: "not_in_season", holder: null },
    { what: "Jump", why: "key", holder: null },
    { what: "other", why: "conflict", holder: null },
  ];
  const look: Look = { ...base, changes: ["other"], kept: 2, skipped };
  const said = text(importHtml({ looks: [look], done: null }, new Set(), true));
  for (const part of [
    "1 change: one other.",
    "With a crosshair Season 6 can't show, so left as it is: Sniper Rifle.",
    "Not in Season 6, so left out: 2 others.",
    "With a key Season 6 doesn't know, so left as it is: Jump.",
    "another action (used by another action).",
    "2 weapons only Season 6 has: not touched.",
  ]) {
    assert.equal(said.includes(part), true, `${part}: ${said}`);
  }
});

test("every command of an import is there, and only with the feature", () => {
  const lib = source("src-tauri/src/lib.rs");
  const there = [
    ...lib.matchAll(/#\[cfg\(feature = "season"\)\]\n +season::download::season_import_(\w+),/g),
  ].map((m) => m[1]);
  assert.deepEqual(there, ["preview", "apply", "close"]);
  assert.equal(lib.split("season_import_").length - 1, there.length);
});
