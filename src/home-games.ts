// Home, games first: UT4's card in the games row, the pin under each card that
// chooses the top bar's game, and the "Needs attention" list. Only what the
// launcher already knows is used; nothing here contacts anything. Kept apart
// from main.ts so the rules can be tested without a page.

import type { TopbarGame, Ut99HomeCard, Ut99HomeFacts } from "./ut99-home";

export const GAME_NAMES: Record<TopbarGame, string> = { ut4: "UT4", ut99: "UT99", ut2004: "UT2004" };

export interface Ut4HomeFacts {
  // The installs were looked for (false while the launcher is still starting).
  known: boolean;
  installs: number;
  // The selected install's NetcodePlus is behind the build the update offers.
  pluginOutdated: boolean;
  // The build the selected install has; null when it has none or it isn't known.
  build: number | null;
  // The build the update offers; null when not known.
  offered: number | null;
  // Content paks that are missing or out of date.
  paksBehind: number;
}

// UT4's card, in the shape the UT99 card has so the two are drawn alike; null
// while there is nothing to say yet. "play" is the top bar's own Play for
// UT4, which updates NetcodePlus first when it is behind.
export function ut4HomeCard(f: Ut4HomeFacts): Ut99HomeCard | null {
  if (!f.known) return null;
  if (f.installs === 0)
    return {
      title: "Not set up yet",
      line: "Point the launcher at your install, or get the game.",
      buttons: [{ action: "open", label: "Set up", primary: true }],
    };
  if (f.pluginOutdated)
    return {
      title: "Update available",
      line: f.offered === null ? "NetcodePlus has a new build" : `NetcodePlus build ${f.offered}`,
      buttons: [{ action: "play", label: "Update", primary: true }],
    };
  const build = f.build === null ? "NetcodePlus" : `NetcodePlus ${f.build}`;
  const paks = f.paksBehind > 0 ? ` · ${f.paksBehind} content pak${f.paksBehind === 1 ? "" : "s"} behind` : "";
  return { title: "Ready to play", line: build + paks, buttons: [{ action: "play", label: "Play", primary: true }] };
}

// The games the top bar's Play can start: UT4 always, the others once
// installed. One entry means there is nothing to choose, so no pin or menu.
export function topbarChoices(ut99Installed: boolean, ut2004Installed: boolean): TopbarGame[] {
  const games: TopbarGame[] = ["ut4"];
  if (ut99Installed) games.push("ut99");
  if (ut2004Installed) games.push("ut2004");
  return games;
}

export interface GamePin {
  on: boolean;
  label: string;
}

// The pin under a game's card; null when it isn't shown.
export function gamePin(game: TopbarGame, chosen: TopbarGame, choices: TopbarGame[]): GamePin | null {
  if (choices.length < 2 || !choices.includes(game)) return null;
  return game === chosen
    ? { on: true, label: "Top bar plays this" }
    : { on: false, label: "Make top bar game" };
}

export interface AttentionFacts {
  ut4Installs: number;
  pluginOutdated: boolean;
  offered: number | null;
  // Content paks: how many are behind, whether none is installed at all, and
  // the download in megabytes.
  paksBehind: number;
  paksMissing: boolean;
  paksMb: number;
  // UT4AC: an update the player already agreed to, or a change to read first.
  anticheat: "update" | "review" | null;
  // What UT99 needs, in words (ut99Attention), or null.
  ut99: string | null;
}

export interface AttentionRow {
  game: string;
  text: string;
  // The button, the page it opens, and what it starts there, if anything.
  label: string;
  nav: string;
  run?: "plugin" | "paks";
}

// What is waiting on the player, most pressing first. UT4's rows need an
// install to act on, so without one the card's "Set up" is the only prompt.
export function homeAttention(f: AttentionFacts): AttentionRow[] {
  const rows: AttentionRow[] = [];
  if (f.ut4Installs > 0) {
    if (f.pluginOutdated)
      rows.push({
        game: GAME_NAMES.ut4,
        text: f.offered === null ? "NetcodePlus update available" : `NetcodePlus update available (build ${f.offered})`,
        label: "Update",
        nav: "ut4",
        run: "plugin",
      });
    if (f.paksMissing)
      rows.push({
        game: GAME_NAMES.ut4,
        text: `Content paks not installed (~${f.paksMb} MB)`,
        label: "Install paks",
        nav: "ut4",
        run: "paks",
      });
    else if (f.paksBehind > 0)
      rows.push({
        game: GAME_NAMES.ut4,
        text: `${f.paksBehind} content pak${f.paksBehind === 1 ? "" : "s"} out of date (~${f.paksMb} MB)`,
        label: "Update paks",
        nav: "ut4",
        run: "paks",
      });
    if (f.anticheat === "update")
      rows.push({ game: GAME_NAMES.ut4, text: "UT4AC update available", label: "Open UT4", nav: "ut4" });
    if (f.anticheat === "review")
      rows.push({
        game: GAME_NAMES.ut4,
        text: "UT4AC wants to monitor something new",
        label: "Review",
        nav: "addons",
      });
  }
  if (f.ut99 !== null) rows.push({ game: GAME_NAMES.ut99, text: f.ut99, label: "Open UT99", nav: "ut99" });
  return rows;
}

// What UT99 needs from the player, or null: the same facts its card is drawn
// from, so the list and the card never disagree.
export function ut99Attention(f: Ut99HomeFacts): string | null {
  if (f.failed || f.refused) return "UT99 needs a look";
  if (!f.known || f.tag === null || f.working || f.launching || f.running) return null;
  if (f.update) return "Update available";
  if (f.blocked) return "Setup isn't finished";
  return null;
}
