// ---- Private access: what the game draws with, and settings from UT4 4.15 ---
//
// Text and HTML only, as in `season-download-view.ts`. The backend sends names
// from a fixed list and counts, never a key, a number or a name out of a file.
// The words for those names are here. The one thing from the player's PC is the
// folder with the copies of replaced files, and it is escaped.

import { escape } from "./ut99-format.js";

export type Renderer = "dx11" | "dx12";

// In the order they are shown. The same as in the backend.
export const CATEGORIES = ["mod", "hud", "crosshairs", "keybinds", "mouse"] as const;
export type Category = (typeof CATEGORIES)[number];

export type Reason =
  | "no_classic"
  | "missing"
  | "unreadable"
  | "size"
  | "unsupported"
  | "invalid"
  | "nothing"
  | "launch_first"
  | "target_unsupported"
  | "target_unsafe"
  | "target_read_only"
  | "same_folder";

export type Why = "not_in_season" | "reticle" | "key" | "conflict";

export interface Skipped {
  what: string;
  why: Why;
  holder: string | null;
}

export interface Look {
  category: Category;
  state: "available" | "unchanged" | "unavailable";
  reason: Reason | null;
  // A whole file that is there already.
  replaces: boolean;
  changes: string[];
  same: number;
  kept: number;
  skipped: Skipped[];
}

export type Outcome = "imported" | "unchanged" | "kept" | "changed" | "broken";

export interface ImportView {
  looks: Look[];
  done: {
    outcomes: [Category, Outcome][];
    backup: string | null;
    problem: "backup" | "write" | null;
  } | null;
}

// The `season_import_*` commands a button can ask for.
export type ImportAction = "preview" | "apply" | "close";

// ---- The renderer -----------------------------------------------------------

export function rendererHtml(renderer: Renderer | null, on: boolean): string {
  if (!renderer) return "";
  const option = (value: Renderer, label: string) =>
    `<option value="${value}"${value === renderer ? " selected" : ""}>${label}</option>`;
  return `<label class="season-renderer" title="What Season 6 draws with the next time you press Play here. Classic UT4 has a switch of its own in the launcher's settings.">Renderer
    <select id="season-renderer" data-season-renderer${on ? "" : " disabled"}>${option("dx11", "DirectX 11")}${option("dx12", "DirectX 12")}</select></label>`;
}

// ---- Settings from UT4 4.15 -------------------------------------------------

const TITLES: Record<Category, string> = {
  mod: "NetcodePlus settings",
  hud: "HUD layout",
  crosshairs: "Crosshairs",
  keybinds: "Keybinds",
  mouse: "Mouse settings",
};

const FILES = { mod: "Mod.ini", hud: "HUDLayout.json" };

const LAUNCH_FIRST =
  "Launch Season 6 once, close the game, then return here to import your player settings.";

const REASONS: Record<Reason, string> = {
  no_classic: "The launcher can't tell where UT4 4.15 keeps its settings on this PC.",
  missing: "UT4 4.15 has no such file on this PC.",
  unreadable:
    "UT4 4.15's file can't be read. Close programs that may be using it, then look again.",
  size: "UT4 4.15's file is empty or far too large.",
  unsupported:
    "UT4 4.15's player profile is damaged, or from a version this launcher doesn't know.",
  invalid: "UT4 4.15's player profile has values in it that can't be right.",
  nothing: "UT4 4.15's player profile has nothing for this that Season 6 has too.",
  launch_first: LAUNCH_FIRST,
  target_unsupported:
    "Season 6's player profile is damaged, or from a version this launcher doesn't know. It is left as it is.",
  target_unsafe:
    "Season 6's file can't be read, or it is a link to somewhere else. It is left as it is.",
  target_read_only: "Season 6's file is write-protected. It is left as it is.",
  same_folder: "Both games keep their settings in the same folder, so there is nothing to import.",
};

const WHYS: Record<Why, string> = {
  not_in_season: "Not in Season 6, so left out",
  reticle: "With a crosshair Season 6 can't show, so left as it is",
  key: "With a key Season 6 doesn't know, so left as it is",
  conflict: "With a key something else in Season 6 uses, so left as it is",
};

// By the names both games use, in the words of the game's own menus.
const NAMES: Record<string, string> = {
  custom_crosshairs: "custom crosshairs on or off",
  single_crosshair: "one crosshair for all weapons on or off",
  shared_crosshair: "the crosshair for all weapons",
  BioRifle_Settings: "Bio Rifle",
  ImpactHammer_Settings: "Impact Hammer",
  Enforcer_Settings: "Enforcer",
  LinkGun_Settings: "Link Gun",
  Minigun_Settings: "Minigun",
  Translocator_Settings: "Translocator",
  FlakCannon_Settings: "Flak Cannon",
  Redeemer_Settings: "Redeemer",
  RocketLauncher_Settings: "Rocket Launcher",
  ShockRifle_Settings: "Shock Rifle",
  IGShockRifle_Settings: "Instagib Rifle",
  Sniper_Settings: "Sniper Rifle",
  GrenadeLauncher_Settings: "Grenade Launcher",
  LightningRifle_Settings: "Lightning Rifle",
  MoveForward: "Move Forward",
  MoveBackward: "Move Backward",
  MoveLeft: "Move Left",
  MoveRight: "Move Right",
  Jump: "Jump",
  Crouch: "Crouch",
  Slide: "Slide",
  SingleTapDodge: "One Tap Dodge",
  Fire: "Fire",
  AltFire: "Alt Fire",
  NextWeapon: "Next Weapon",
  PrevWeapon: "Previous Weapon",
  BestWeapon: "Best Weapon",
  ThrowWeapon: "Throw Weapon",
  ActivateSpecial: "Activate Powerup / Toggle Translocator",
  // The game's own spelling.
  ToggleWepaonWheel: "Show Weapon Wheel",
  ...Object.fromEntries(
    [1, 2, 3, 4, 5, 6, 7, 8, 9, 0].map((n) => [
      `SwitchWeapon${n}`,
      `Select Weapon Group ${n || 10}`,
    ]),
  ),
  Taunt1: "Taunt #1",
  Taunt2: "Taunt #2",
  GroupTaunt: "Group Taunt",
  ShowMenu: "Show Menu",
  ShowScores: "Show Scores",
  ShowConsole: "Show Console",
  Talk: "Talk",
  TeamTalk: "Team Talk",
  ComsMenu: "Show Coms Menu",
  FeignDeath: "Feign Death",
  DropCarriedObject: "Drop Carried Object",
  RequestRally: "Request Rally",
  PushToTalk: "Push to Talk",
  TurnLeft: "Turn Left",
  TurnRight: "Turn Right",
  SelectTrans: "Select Translocator",
  BuyMenu: "Buy Menu",
  sensitivity: "sensitivity",
  inversion: "inversion",
  smoothing: "smoothing",
  acceleration: "acceleration",
  acceleration_power: "acceleration power",
  acceleration_max: "acceleration maximum",
};

// Anything that isn't in the list is called "other" by the backend.
export const nameOf = (name: string): string | null =>
  Object.prototype.hasOwnProperty.call(NAMES, name) ? NAMES[name] : null;

// "Jump, Fire and 3 others"
function list(names: string[]): string {
  const known = names.map(nameOf).filter((name) => name !== null);
  const others = names.length - known.length;
  const more = others === 0 ? "" : others === 1 ? "one other" : `${others} others`;
  if (!more) return known.join(", ");
  return known.length > 0 ? `${known.join(", ")} and ${more}` : more;
}

const count = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

const isFile = (category: Category): category is keyof typeof FILES => category in FILES;

// What a category that can be imported does, in one line.
function effect(look: Look): string {
  if (isFile(look.category)) {
    const file = FILES[look.category];
    return look.replaces
      ? `Replaces Season 6's whole ${file} with the one from UT4 4.15.`
      : `Copies UT4 4.15's whole ${file}. Season 6 has none yet.`;
  }
  return `${count(look.changes.length, "change", "changes")}: ${list(look.changes)}.`;
}

// What stays as it is although it could be expected to change.
function left(look: Look): string[] {
  const lines = (Object.keys(WHYS) as Why[]).flatMap((why) => {
    const those = look.skipped.filter((one) => one.why === why);
    if (those.length === 0) return [];
    if (why !== "conflict") return [`${WHYS[why]}: ${list(those.map((one) => one.what))}.`];
    const pairs = those.map(
      (one) =>
        `${nameOf(one.what) ?? "another action"} (used by ${nameOf(one.holder ?? "") ?? "another action"})`,
    );
    return [`${WHYS[why]}: ${pairs.join(", ")}.`];
  });
  if (look.kept > 0) {
    const what = look.category === "crosshairs" ? ["weapon", "weapons"] : ["action", "actions"];
    lines.push(`${count(look.kept, what[0], what[1])} only Season 6 has: not touched.`);
  }
  return lines;
}

function lookHtml(look: Look, before: Look | undefined, picked: boolean): string {
  const id = `season-import-${look.category}`;
  const on = look.state === "available";
  const lines: string[] = [];
  if (look.reason) {
    // Three of them come from one file.
    const again = before?.reason === look.reason && !isFile(before.category);
    lines.push(again ? "Not available, for the same reason." : REASONS[look.reason]);
  } else if (on) {
    lines.push(effect(look));
  } else {
    lines.push("Already the same. Nothing to import.");
  }
  if (on && look.category === "mod") {
    lines.push("That includes your choice about sending match statistics.");
  }
  if (!look.reason) lines.push(...left(look));
  return `<div class="season-import-item">
    <label for="${id}"><input id="${id}" type="checkbox" data-season-pick="${look.category}"${on && picked ? " checked" : ""}${on ? "" : " disabled"} aria-describedby="${id}-what" /> ${TITLES[look.category]}</label>
    <div id="${id}-what">${lines.map((line) => `<p class="src">${line}</p>`).join("")}</div>
  </div>`;
}

function button(action: ImportAction, label: string, link = false, on = true): string {
  return `<button id="season-import-${action}" type="button"${link ? ' class="link-btn"' : ""} data-season-import="${action}"${on ? "" : " disabled"}>${label}</button>`;
}

export const importButton = (on: boolean) => button("preview", "Import 4.15 Settings", true, on);

const actions = (...buttons: string[]) =>
  `<div class="season-actions">${buttons.join("")}</div>`;

// In one sentence, what the button under it will do.
function summary(looks: Look[], picked: ReadonlySet<Category>): string {
  const chosen = looks.filter((look) => look.state === "available" && picked.has(look.category));
  if (chosen.length === 0) return "Nothing is selected.";
  const parts = chosen.map((look) =>
    isFile(look.category)
      ? `${TITLES[look.category]} (the whole ${FILES[look.category]})`
      : `${TITLES[look.category]} (${count(look.changes.length, "change", "changes")})`,
  );
  const copies = chosen.some((look) => !isFile(look.category) || look.replaces)
    ? " What it replaces is backed up first."
    : "";
  return `Will import: ${parts.join(", ")}.${copies}`;
}

const OUTCOMES: Record<Outcome, string> = {
  imported: "imported.",
  unchanged: "was the same already, nothing was written.",
  kept: "not imported. Season 6's own settings are as they were.",
  changed:
    "not imported. Another program wrote to this file during the import, so it was left as it is now.",
  broken: "not imported, and Season 6's file couldn't be put back.",
};

function doneHtml(done: NonNullable<ImportView["done"]>): string {
  const undone = !done.outcomes.some(([, outcome]) => outcome === "broken" || outcome === "changed");
  const problem = {
    backup: "The backup couldn't be made, so nothing was imported. Check your drive, then try again.",
    write: `The settings couldn't be written, so ${
      undone
        ? "the import was undone"
        : "nothing was imported, but not every file is as it was before"
    }. Close programs that may be using the files, then try again.`,
  };
  const restore = (outcome: Outcome) =>
    outcome === "broken" && done.backup ? " Restore it from the backup below." : "";
  const lines = done.outcomes.map(
    ([category, outcome]) =>
      `<li${outcome === "broken" || outcome === "changed" ? ' class="warn"' : ""}>${TITLES[category]}: ${OUTCOMES[outcome]}${restore(outcome)}</li>`,
  );
  let backup = "";
  if (done.backup) {
    // `<profile>/Backups/<time>`, with a `Saved` like the profile's in it.
    const profile = done.backup.replace(/[\\/][^\\/]*[\\/][^\\/]*$/, "");
    backup = `<p>Backup of what was there before: <span class="season-place">${escape(done.backup)}</span></p>
      <p class="src">To go back to it, close Season 6, copy the folder “Saved” from the backup into <span class="season-place">${escape(profile)}</span> and let it replace the files there.</p>`;
  }
  return `${done.problem ? `<p class="warn">${problem[done.problem]}</p>` : ""}<ul>${lines.join("")}</ul>${backup}${actions(button("close", "Done"))}`;
}

// The whole box for it, in place of the other buttons. `picked`: the ticked
// categories, which only the page knows.
export function importHtml(
  view: ImportView,
  picked: ReadonlySet<Category>,
  on: boolean,
): string {
  const title = "<h3>Import settings from UT4 4.15</h3>";
  if (view.done) return `<div class="season-import">${title}${doneHtml(view.done)}</div>`;
  const chosen = view.looks.some(
    (look) => look.state === "available" && picked.has(look.category),
  );
  return `<div class="season-import">${title}
    <p class="src">Pick what to take over. The first two replace a whole file; the others change only these settings in your Season 6 profile. UT4 4.15 itself is not changed. Both games have to be closed.</p>
    ${view.looks.map((look, at) => lookHtml(look, view.looks[at - 1], picked.has(look.category))).join("")}
    <p aria-live="polite">${summary(view.looks, picked)}</p>
    ${actions(button("apply", "Import selected", false, on && chosen), button("close", "Cancel", true))}</div>`;
}
