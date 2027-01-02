// The private downloads: what they say and offer in each state the backend can
// be in. `season-download-views.json` is what the real states send
// (src-tauri/src/season/download).

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { seasonBridge } from "../../src/season-bridge.js";
import {
  downloadHtml,
  liveParts,
  runsOn,
  type DownloadAction,
  type DownloadNotice,
  type DownloadView,
} from "../../src/season-download-view.js";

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

// The buttons offered, as "action" or "action (off)".
const offered = (html: string) =>
  [...html.matchAll(/data-season-download="(\w+)"( disabled)?/g)].map(
    (m) => (m[1] as DownloadAction) + (m[2] ? " (off)" : ""),
  );

// Everything a player reads: the page with the live parts in their places.
function said(shown: DownloadView): string {
  const parts = liveParts(shown);
  const html = downloadHtml(shown).replace(
    /data-live="(\w+)">/g,
    (found, part: string) =>
      found + (part === "bar" ? "" : String(parts[part as keyof typeof parts])),
  );
  return text(html);
}

test("each state offers what can be done in it", () => {
  const all = Object.fromEntries(
    Object.keys(VIEWS).map((name) => [name, offered(downloadHtml(view(name)))]),
  );
  const running = ["pause", "cancel"];
  assert.deepEqual(all, {
    locked: [],
    idle: ["check"],
    no_keys: ["check (off)"],
    checking: ["cancel"],
    ready: ["start", "check"],
    ready_here: ["start", "check"],
    ready_update: ["start", "check"],
    ready_started: ["start", "check", "cancel"],
    cancelled: ["start", "check"],
    starting: running,
    scanning: running,
    downloading: running,
    waiting: running,
    verifying: running,
    finishing: running,
    paused: ["start", "cancel", "check"],
    no_space: ["start", "cancel", "check"],
    held: ["start (off)", "cancel", "check (off)"],
    clearing: [],
    verified: ["check"],
    // With a game in the build.
    unsupported: ["check"],
    no_target: ["check"],
    game_ready: ["start", "choose", "check"],
    two_drives: ["start", "choose", "check"],
    folder_taken: ["start", "choose", "check"],
    folder_missing: ["start", "choose", "check"],
    game_no_space: ["start", "choose", "cancel", "check"],
    game_verified: ["start", "choose", "check"],
    game_update: ["start", "check"],
    outdated: ["start", "check"],
    choosing: ["cancel"],
    unpacking: ["cancel"],
    proving: ["cancel"],
    activating: ["cancel"],
    asking: ["cancel"],
    examining: ["cancel"],
    launching: [],
    installed: ["play", "repair", "check"],
    intact: ["play", "repair", "check"],
    leftover: ["play", "repair", "check"],
    libraries: ["play", "repair", "check"],
    extra_paks: ["play", "repair", "check"],
    installed_unproven: ["repair", "check"],
    idle_installed: ["play", "repair", "check"],
    idle_unproven: ["repair", "check"],
    // A few small files for an installed game.
    patch_ready: ["start", "check"],
    in_the_way: ["start", "check"],
    close_to_update: ["start", "check"],
    patch_examining: ["cancel"],
    patch_activating: ["cancel"],
    roster: ["play", "repair", "check"],
    roster_later: ["play", "repair", "check"],
    two_notices: ["play", "repair", "check"],
    set_aside: ["play", "repair", "check"],
    patch_back: ["start", "check"],
    base_damaged: ["start", "check"],
    archive_lost: ["start", "choose", "check"],
    damaged_ready: ["start", "check"],
    idle_damaged: ["repair (off)", "check"],
    // Settings (season-settings.test.ts).
    dx12: ["play", "repair", "check"],
    renderer_unsaved: ["play", "repair", "check"],
    comparing: ["cancel"],
    import: [],
    import_asking: ["cancel"],
    importing: [],
    import_done: [],
    import_unchanged: [],
    import_running: [],
    import_changed: [],
    import_missing: [],
    import_no_backup: [],
    import_broken: [],
  });
});

test("without a session there is nothing at all", () => {
  assert.equal(downloadHtml(view("locked")), "");
  assert.equal(said(view("locked")), "");
});

test("the names on the page come from the signed list only", () => {
  for (const name of Object.keys(VIEWS)) {
    const shown = view(name);
    const words = said(shown);
    assert.equal(words.includes("s6-test-"), (shown.build ?? shown.installed) !== null, name);
    assert.equal(/undefined|null|NaN|Infinity/.test(words), false, words);
  }
  for (const file of ["src/season-download-view.ts", "src/season-download.ts"]) {
    assert.equal(/elim|season 6|s6/i.test(readFileSync(file, "utf8")), false, file);
  }
  const bad = `<img src=x onerror="alert(1)">'`;
  const html = downloadHtml(view("ready", { build: bad, maps: bad }));
  assert.equal(html.includes("<img"), false);
  assert.equal(html.split("&lt;img src=x onerror=&quot;alert(1)&quot;&gt;&#39;").length, 3);
  // Names of folders and files are the player's, and can be anything.
  const installed = { build: bad, current: true, proven: true, damaged: false };
  for (const name of Object.keys(VIEWS)) {
    const changes = { build: bad, maps: bad, folder: bad, details: [bad, bad], installed };
    assert.equal(downloadHtml(view(name, changes)).includes("<img"), false, name);
  }
});

test("before a download: what is still to come, and what is already here", () => {
  assert.equal(said(view("ready")).includes("7.6 MB to download."), true);
  assert.equal(said(view("ready")).includes("already on this PC"), false);
  const update = said(view("ready_update"));
  assert.equal(update.includes("2.1 MB to download. 5.6 MB is already on this PC."), true);
  const started = said(view("ready_started"));
  assert.equal(started.includes("1.0 MB left to download."), true);
  assert.equal(started.includes("Resume download"), true);
  const here = said(view("ready_here"));
  assert.equal(here.includes("The files still have to be checked."), true);
  assert.equal(here.includes("Check the files"), true);
  assert.equal(/verified/i.test(here), false);
});

test("only a finished check says verified, and never installed or playable", () => {
  for (const name of Object.keys(VIEWS)) {
    const words = said(view(name));
    // While a game is unpacked, that was the step before.
    const verified = ["verified", "game_verified", "unpacking"].includes(name);
    assert.equal(words.includes("Download verified"), verified, name);
    if (view(name).installable || view(name).installed) continue;
    assert.equal(/\bplay\b|launch it|ready to start/i.test(words), false, name);
    assert.equal(/\binstalled/i.test(words.replace("Nothing is installed", "")), false, name);
  }
  const words = said(view("verified"));
  assert.equal(words.includes("Nothing is installed"), true);
  assert.equal(words.includes("can't start the build yet"), true);
});

test("a running download: the bar, the bytes, the speed and the time left", () => {
  const going = liveParts(view("downloading"));
  assert.equal(going.detail, "1.9 MB of 7.6 MB · 7.5 MB/s · less than a minute left");
  assert.equal(Math.round((going.bar ?? 0) * 100), 25);
  const slow = (speed: number) => liveParts(view("downloading", { speed })).detail;
  assert.equal(slow(20_000).endsWith("about 5 min left"), true);
  assert.equal(slow(1_000).endsWith("about 1 h 35 min left"), true);
  assert.equal(liveParts(view("downloading", { speed: null })).detail, "1.9 MB of 7.6 MB");

  const checking = liveParts(view("verifying", { checked_bytes: 100_000 }));
  assert.equal(checking.detail.endsWith("checking a file: 100.0 KB of 307.2 KB"), true);
  const scan = liveParts(view("scanning", { checked_bytes: 1e6, check_bytes: 4e6 }));
  assert.deepEqual([scan.detail, scan.bar], ["1.0 MB of 4.0 MB", 0.25]);
  // Nothing to measure yet: a bar that only moves, not one that is full.
  for (const name of ["starting", "scanning", "finishing"]) {
    assert.equal(liveParts(view(name)).bar, null, name);
  }
  assert.equal(liveParts(view("paused")).detail, "3.5 MB of 7.6 MB downloaded");
});

// The page is only rebuilt when this HTML changes, so a click lands and the
// focus stays however fast the numbers move.
test("progress changes nothing but the live parts", () => {
  const shapes = ["starting", "scanning", "downloading", "waiting", "verifying", "finishing"].map(
    (name) => downloadHtml(view(name)),
  );
  assert.equal(new Set(shapes).size, 1);
  for (const part of ["bar", "status", "detail", "trouble"]) {
    assert.equal(shapes[0].includes(`data-live="${part}"`), true, part);
  }
  // Small files go back and forth between these two: that is one step to a
  // screen reader, and the numbers are outside of what it is told.
  assert.equal(liveParts(view("downloading")).status, liveParts(view("verifying")).status);
  const told = /<div aria-live="polite">(.*?)<\/div>/s.exec(shapes[0])?.[1] ?? "";
  assert.equal(told.includes('data-live="status"'), true);
  assert.equal(/detail|trouble|bar/.test(told), false);
});

test("waiting says so and counts down", () => {
  const waiting = liveParts(view("waiting"));
  assert.equal(waiting.trouble, "The server isn't answering as it should. Trying again… Going on in 0:09.");
  // Keeping to the server's pace is not a problem.
  assert.equal(liveParts(view("waiting", { trouble: false })).trouble, "Going on in 0:09.");
  assert.equal(liveParts(view("held")).hold, "You can try again in 10:00.");
  const asks = Object.keys(VIEWS).filter((name) => runsOn(view(name)));
  assert.deepEqual(asks.sort(), ["downloading", "held", "waiting"]);
});

test("every reason has its own words", () => {
  const notices: DownloadNotice[] = [
    "no_keys",
    "unpublished",
    "incomplete",
    "unverified",
    "launcher_too_old",
    "expired",
    "rolled_back",
    "changed",
    "rate_limited",
    "unavailable",
    "bad_reply",
    "refused",
    "missing",
    "corrupt",
    "no_space",
    "disk",
    "in_use",
    "record",
    "linked",
    "cancelled",
    "unsupported",
    "no_target",
    "bad_package",
    "folder_taken",
    "folder_unsuitable",
    "folder_too_long",
    "folder_missing",
    "folder_no_access",
    "folder_disk",
    "folder_in_use",
    "folder_linked",
    "folder_no_programs",
    "intact",
    "leftover",
    "gone",
    "outdated",
    "unproven",
    "damaged",
    "extra_paks",
    "base_damaged",
    "archive_lost",
    "in_the_way",
    "close_to_update",
    "set_aside",
    "roster",
    "roster_later",
    "profile",
    "running",
    "no_vulkan",
    "libraries",
    "game_forbidden",
    "game_ended",
    "game_failed",
    "renderer_unsaved",
    "games_running",
    "import_changed",
  ];
  // The same list as the backend's.
  const wire = readFileSync("src-tauri/src/season/download/wire.rs", "utf8");
  const body = /pub enum Notice \{([\s\S]*?)\n\}/.exec(wire.replace(/\r\n/g, "\n"))?.[1] ?? "";
  const names = [...body.matchAll(/^ {4}([A-Z]\w+),$/gm)].map((m) =>
    m[1].replace(/(?!^)([A-Z])/g, "_$1").toLowerCase(),
  );
  assert.deepEqual(names.sort(), [...notices].sort());

  const words = notices.map((notice) => said(view("paused", { notice })));
  assert.equal(new Set(words).size, notices.length);
  for (const one of words) assert.equal(/undefined|null/.test(one), false, one);
  // Nobody is told to look for an account problem when the storage says no.
  assert.equal(/sign in|account|access/i.test(words[notices.indexOf("refused")]), false);
});

test("a full drive says how much is missing, if that is known", () => {
  assert.equal(said(view("no_space")).includes("Free up about 73.4 MB more"), true);
  assert.equal(said(view("no_space", { short_bytes: 0 })).includes("The drive is full."), true);
});

test("a problem offers another try, a pause does not call it one", () => {
  assert.equal(said(view("no_space")).includes("Try again"), true);
  const paused = said(view("paused"));
  assert.equal(paused.includes("The download is paused."), true);
  assert.equal(paused.includes("Resume download"), true);
  assert.equal(paused.includes("Try again"), false);
});

test("every command the page asks for is there, and only with the feature", () => {
  const lib = readFileSync("src-tauri/src/lib.rs", "utf8").replace(/\r\n/g, "\n");
  const there = [
    ...lib.matchAll(/#\[cfg\(feature = "season"\)\]\n +season::download::season_download_(\w+),/g),
  ].map((m) => m[1]);
  const buttons: DownloadAction[] = [
    "check",
    "start",
    "pause",
    "cancel",
    "choose",
    "repair",
    "play",
  ];
  // The choice of a renderer is no button (season-settings.test.ts).
  assert.deepEqual(there.sort(), ["status", "renderer", ...buttons].sort());
  assert.equal(lib.split("season_download_").length - 1, there.length);
});

// A command with an argument would be a way to tell the backend what to
// download, or where to. Two take something, each of a type with a few words.
test("the page can only press buttons", () => {
  const page = readFileSync("src/season-download.ts", "utf8");
  const asked = [...page.matchAll(/\binvoke\(([^\n]*)\);/g)].map((m) => m[1]).sort();
  assert.deepEqual(asked, [
    '"season_download_renderer", { renderer: command }',
    '"season_download_status"',
    '"season_import_apply", { categories: [...picked] }',
    "`season_download_${command}`",
    "`season_import_${command}`",
  ]);
  assert.equal(page.split("invoke(").length - 1, asked.length);

  const commands = readFileSync("src-tauri/src/season/download/mod.rs", "utf8");
  const taken = [...commands.matchAll(/#\[tauri::command[^\]]*\]\s+pub fn (\w+)\(([^)]*)\)/g)];
  const more = Object.fromEntries(
    taken.map(([, name, text]) => {
      const [state, ...rest] = text.split(",").map((one) => one.trim());
      // The generic in `State<'_, SharedDownloads>` has a comma, too.
      assert.equal(`${state}, ${rest.shift()}`, "downloads: State<'_, SharedDownloads>", name);
      return [name, rest.filter(Boolean)];
    }),
  );
  assert.equal(taken.length, 12);
  assert.equal(commands.split("#[tauri::command").length - 1, taken.length);
  for (const [name, rest] of Object.entries(more)) {
    const expected = {
      season_download_renderer: ["renderer: Renderer"],
      season_import_apply: ["categories: Vec<Category>"],
    }[name];
    assert.deepEqual(rest, expected ?? [], name);
  }
});

// ---- A build with a game ------------------------------------------------------

// In front of the Install button: which build, for what, how much, and where.
test("before an installation the player sees what it takes", () => {
  const words = said(view("game_ready", { free_bytes: 5e11, room_bytes: 3.15e10 }));
  for (const part of [
    "Build s6-test-1",
    "For Windows 64-bit",
    "400.4 KB to download.",
    "Goes to /games/UT4-Season6",
    "Needs 31.50 GB on that drive, 500.00 GB is free.",
    " Install ",
  ]) {
    assert.equal(`${words} `.includes(part), true, `${part}: ${words}`);
  }
  assert.equal(said(view("game_no_space")).includes("Free up about"), true);
  const linux = said(view("two_drives"));
  assert.equal(linux.includes("For Linux 64-bit · Native"), true);
  assert.equal(linux.includes("on the drive with the launcher's own files"), true);
  // Too little of it stands out before anything is started.
  const low = /<p class="(\w+)">Needs/.exec(downloadHtml(view("two_drives")))?.[1];
  assert.equal(low, "warn");
  assert.equal(/<p class="(\w+)">Needs/.exec(downloadHtml(view("game_ready")))?.[1], "src");
  const unknown = said(view("game_ready", { free_bytes: null }));
  assert.equal(unknown.includes("on that drive."), true);
});

test("downloaded, verified and installed are three things", () => {
  const verified = said(view("game_verified"));
  assert.equal(verified.includes("Download verified"), true);
  assert.equal(verified.includes("The game isn't installed yet."), true);
  assert.equal(/\bPlay\b/.test(verified), false);
  const installed = said(view("installed"));
  assert.equal(installed.includes("Installed"), true);
  assert.equal(installed.includes("Download verified"), false);
  // Only what was checked is called that, and can be played.
  for (const name of Object.keys(VIEWS)) {
    const shown = view(name);
    const plays = offered(downloadHtml(shown)).some((button) => button.startsWith("play"));
    const good = shown.installed?.proven === true && shown.installed.current !== false;
    if (plays) assert.equal(good, true, name);
    if (shown.phase === "installed") {
      assert.equal(downloadHtml(shown).includes('<p class="ok">Installed</p>'), good, name);
    }
  }
  assert.equal(said(view("installed_unproven")).includes("Verify it before you play."), true);
});

test("an update says what stays until it is done", () => {
  const words = said(view("game_update"));
  assert.equal(words.includes("Build s6-test-2"), true);
  assert.equal(words.includes("Installed: build s6-test-1"), true);
  assert.equal(words.includes("The installed build stays until the new one is ready."), true);
  assert.equal(/ Update( |$)/.test(words), true);
  assert.equal(/ Install( |$)/.test(words), false);
  assert.equal(said(view("outdated")).includes("Install the update to play."), true);
});

// The installed game stays where it is and gets a few small files.
test("a small update says that the game isn't downloaded again", () => {
  const words = said(view("patch_ready"));
  assert.equal(words.includes("62.7 KB to download."), true, words);
  assert.equal(words.includes("the game itself isn't downloaded again"), true);
  assert.equal(/ Update( |$)/.test(words), true);
  // There is no new one to be ready some time.
  assert.equal(words.includes("until the new one is ready"), false);
  assert.equal(said(view("patch_back")).includes("Nothing to download."), true);
  const big = said(view("game_update"));
  assert.equal(big.includes("isn't downloaded again"), false);

  const installed = "Cancelling leaves the installed build as it was.";
  assert.equal(said(view("patch_activating")).includes(installed), true);
  assert.equal(said(view("activating")).includes(installed), false);
  // What a check may lead to is said before it does.
  const asks = "you can decide before all of it is downloaded again";
  assert.equal(said(view("patch_examining")).includes(asks), true);
  assert.equal(said(view("examining")).includes(asks), false);
  assert.equal(said(view("examining")).includes("installed again from the download"), true);
  const verified = said(view("game_verified", { installed: view("installed").installed }));
  assert.equal(verified.includes("The update isn't installed yet."), true);
});

test("a damaged game is called that, with the whole price, before a click", () => {
  for (const name of ["base_damaged", "damaged_ready"]) {
    const words = said(view(name));
    assert.equal(words.includes("463.0 KB to download."), true, words);
    assert.equal(/ Repair( |$)/.test(words), true, name);
    assert.equal(/ (Update|Play)( |$)/.test(words), false, name);
    assert.equal(words.match(/missing or damaged/g)?.length, 1, name);
  }
  assert.equal(said(view("base_damaged")).includes("Nothing was downloaded yet."), true);
  const lost = said(view("archive_lost"));
  assert.equal(lost.includes("more has to be downloaded than the launcher said before."), true);
  assert.equal(lost.includes("463.0 KB to download."), true, lost);
  assert.equal(/ Install( |$)/.test(lost), true);
  assert.equal(said(view("idle_damaged")).includes("Some of its files are missing or damaged."), true);
});

test("the steps of an installation: a bar, and only cancelling", () => {
  for (const name of ["unpacking", "proving", "examining"]) {
    const live = liveParts(view(name, { checked_bytes: 1e9, check_bytes: 4e9 }));
    assert.deepEqual([live.detail, live.bar], ["1.00 GB of 4.00 GB", 0.25], name);
    assert.equal(live.status.length > 0, true);
  }
  assert.equal(liveParts(view("activating")).bar, null);
  const shapes = ["unpacking", "proving", "activating"].map((name) => downloadHtml(view(name)));
  assert.equal(new Set(shapes).size, 1);
  assert.equal(said(view("unpacking")).includes("The download stays."), true);
  const update = view("unpacking", { installed: view("installed").installed });
  assert.equal(said(update).includes("and the installed build stay."), true);
});

test("everything there is to say is on the page", () => {
  const words = said(view("two_notices"));
  for (const part of ["couldn’t find the Vulkan loader", "It first takes over your old team skins"]) {
    assert.equal(words.includes(part), true, words);
  }
  const roster = view("roster");
  const both = downloadHtml(view("two_notices", { more: [["roster", roster.details]] }));
  assert.equal(both.includes("/Saved/Config/Mod.ini</li>"), true, both);
  const odd = downloadHtml(view("installed", { more: [["leftover", ["<b>"]]] }));
  assert.equal(odd.includes("&lt;b&gt;</li>") && !odd.includes("<b>"), true);
});

test("names that belong to a problem are listed", () => {
  const extra = downloadHtml(view("extra_paks"));
  assert.equal(extra.includes("Paks/a&lt;b&gt;.pak</li>"), true);
  assert.equal(said(view("libraries")).includes("libopenal.so.1"), true);
  assert.equal(said(view("libraries", { details: [] })).includes("glibc"), true);
  assert.equal(said(view("leftover")).includes("/install-1"), true);
  for (const [name, file] of [
    ["in_the_way", "/FrameCap427-WindowsNoEditor.pak"],
    ["set_aside", "/set-aside/1-MutNoESP427-WindowsNoEditor.pak"],
    ["roster", "/profiles/329/Saved/Config/Mod.ini"],
  ]) {
    assert.equal(downloadHtml(view(name)).includes(`${file}</li>`), true, name);
  }
  assert.equal(downloadHtml(view("installed")).includes("<li>"), false);
});

test("a PC that has no game is told so, without a way around it", () => {
  const words = said(view("unsupported"));
  assert.equal(words.includes("There is no game for this kind of PC."), true);
  for (const name of ["unsupported", "no_target"]) {
    assert.deepEqual(offered(downloadHtml(view(name))), ["check"]);
    assert.equal(/\bInstall\b/.test(said(view(name))), false);
  }
});

test("the downloads use the same recovery as the sign-in", async () => {
  const commands: string[] = [];
  const painted: string[] = [];
  const bridge = seasonBridge<DownloadView, DownloadAction>(
    async (command) => {
      commands.push(command);
      if (command === "start") throw new Error("lost reply");
      return view("ready");
    },
    async () => {},
    (next) => painted.push(next.phase),
    () => painted.push("unavailable"),
  );
  await bridge.connect();
  await bridge.ask("start", true);
  // Nothing starts a second time by itself.
  await bridge.ask("status");
  await bridge.connect();
  assert.deepEqual(commands, ["restore", "start", "restore"]);
  assert.deepEqual(painted, ["ready", "unavailable", "ready"]);
});
