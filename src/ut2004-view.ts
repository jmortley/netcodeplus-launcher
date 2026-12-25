// ---- UT2004 tab: what it says ----------------------------------------------
//
// Text and HTML only, from the backend's answers; `ut2004.ts` does the rest.
// Everything that comes from a file, a server or the bot goes through
// `escape`.

import { errorText, escape, size, when } from "./ut99-format.js";

export { errorText };

export interface Change {
  file: string;
  section: string;
  key: string;
  current: string[];
  wanted: string[];
}

export interface Preset {
  id: string;
  name: string;
  description: string;
  // The values that differ; null: the settings files can't be read.
  changes: Change[] | null;
}

export interface Mouse {
  sensitivity: number;
  fov: number;
  // Left/right and up/down; up/down is null when the binding has none.
  speed: number;
  look_speed: number | null;
}

// Mirrors the `ut2004_status` command's Ut2004Status.
export interface Ut2004Status {
  root: string | null;
  found: { root: string; source: "registry" | "steam" | "gog" | "folder" }[];
  running: boolean;
  busy: boolean;
  testing_channel: boolean;
  high_priority: boolean;
  full_screen: boolean | null;
  signed: boolean;
  manifest_error: string | null;
  offer: { tag: string; size_bytes: number; note: string | null; testing: boolean; installed: boolean } | null;
  has_testing: boolean;
  applied: { id: string; tag: string; applied_at: string } | null;
  interrupted: boolean;
  requires_admin: boolean;
  presets: Preset[];
  settings_error: string | null;
  mouse: Mouse | null;
  mouse_notes: string[];
  mouse_error: string | null;
  content_total: number;
  content_missing: number;
  content_missing_bytes: number;
  backups: { id: string; taken_at: string; reason: string }[];
  pug_configured: boolean;
  pug_linked: boolean;
  pug_modes: [string, string][];
}

export interface ServerRow {
  name: string;
  address: string;
  info: ServerInfo | null;
}

export interface ServerInfo {
  name: string;
  map: string;
  game_type: string;
  players: number;
  max_players: number;
  ping_ms: number;
  roster: { list: Player[]; red: number | null; blue: number | null };
}

export interface Player {
  name: string;
  score: number;
  team: "red" | "blue" | null;
}

// TAMPro's answer to `pug_status`.
export interface Pug {
  state: "idle" | "queued" | "readycheck" | "starting";
  players?: number;
  max_players?: number;
  mode?: string;
  ready_count?: number;
  ready_needed?: number;
  you_readied?: boolean;
  // The drafted match without a result yet, and the player's team in it.
  match?: { pug_id: number; mode: string; team: "red" | "blue" };
}

// The bot's answer as the tab uses it, or null for one it doesn't know.
export function readPug(json: string): Pug | null {
  let p: unknown;
  try {
    p = JSON.parse(json);
  } catch {
    return null;
  }
  const states = ["idle", "queued", "readycheck", "starting"];
  if (typeof p !== "object" || p === null || !states.includes((p as Pug).state)) return null;
  const pug = p as Pug;
  if (pug.match && !["red", "blue"].includes(pug.match.team)) delete pug.match;
  return pug;
}

// How long until the bot is asked again. Fast while a match may start, slow
// otherwise, slower still with nobody looking.
export function pollDelay(pug: Pug | null, visible: boolean): number {
  if (pug && pug.state !== "idle") return 10_000;
  // Teams can be reshuffled.
  if (pug?.match) return 30_000;
  return visible ? 45_000 : 300_000;
}

// Whether the change from `before` to `now` is a ready check the player has
// yet to answer.
export function newReadyCheck(before: Pug | null, now: Pug | null): boolean {
  return now?.state === "readycheck" && !now.you_readied && before?.state !== "readycheck";
}

// The team to tell the player of: teams were just made, or reshuffled.
export function newTeam(before: Pug | null, now: Pug | null): "red" | "blue" | null {
  const [old, match] = [before?.match, now?.match];
  if (!before || !match || (old?.pug_id === match.pug_id && old.team === match.team)) return null;
  return match.team;
}

function teamHtml(s: Ut2004Status, pug: Pug | null): string {
  const match = pug?.match;
  if (!match) return "";
  return `<div class="ut2004-team ut2004-team-${match.team}" role="status">
    <strong>You're on the ${match.team.toUpperCase()} team</strong>
    <span>PUG #${escape(String(match.pug_id))}, ${escape(modeLabel(s, match.mode))}. UT2004 can put you on either side when you join, so check your color and switch if it's wrong.</span>
  </div>`;
}

const button = (action: string, label: string, opts: { primary?: boolean; off?: boolean; id?: string } = {}): string =>
  `<button type="button" class="${opts.primary ? "ut99-primary" : "ut99-secondary"}" data-ut2004="${action}"${
    opts.id === undefined ? "" : ` data-id="${escape(opts.id)}"`}${opts.off ? " disabled" : ""}>${escape(label)}</button>`;

const plural = (n: number, one: string): string => `${n} ${one}${n === 1 ? "" : "s"}`;

// ---- setup and play ----------------------------------------------------------

const SOURCES = { registry: "installed on this PC", steam: "Steam", gog: "GOG", folder: "found on this PC" } as const;

// OldUnreal's official installer: it fetches the full game.
const INSTALLER = "https://github.com/OldUnreal/FullGameInstallers/releases/download/windows-game-installers/UT2004.exe";

export function setupHtml(): string {
  return `<div class="ut99-card">
    <h3>UT2004 wasn't found on this PC</h3>
    <p>The launcher works with the copy of Unreal Tournament 2004 you already have: Steam, GOG or disc. Pick the folder that has <code>System\\UT2004.exe</code> in it.</p>
    <p>Don't have it? OldUnreal's free installer sets up the full game. Install it, then come back here and pick its folder.</p>
    <div class="ut99-row">
      ${button("choose", "Choose folder…", { primary: true })}
      <button type="button" class="ut99-secondary" data-extlink="${INSTALLER}">Download UT2004</button>
    </div>
  </div>`;
}

// The invite to the UFC Discord. Without one the button isn't shown.
export const UFC_DISCORD = "https://discord.gg/fXVNs7YHrN";

// Opened by the launcher's own [data-extlink] click handler, https only.
export function discordHtml(invite: string): string {
  return invite
    ? `<span class="src">The home of competitive TAM</span><button type="button" class="primary" data-extlink="${escape(invite)}">Join the UFC Discord</button>`
    : "";
}

// Applies the first preset: the publisher's main one.
function optimizeButton(s: Ut2004Status, locked: boolean): string {
  const p = s.presets[0];
  if (!p) return "";
  const done = p.changes?.length === 0;
  return button("optimize", done ? "Game optimized" : "Optimize game", { off: done || p.changes === null || locked || s.running, id: p.id });
}

export function playHtml(s: Ut2004Status, locked: boolean): string {
  const others = s.found.filter((f) => f.root !== s.root);
  const patch = s.applied ? `OldUnreal ${s.applied.tag}` : "Your existing install";
  const label = s.running ? "Playing" : "Play";
  return `<div class="ut99-card">
    <div class="ut99-row">
      <div class="ut2004-grow">
        <h3>${s.running ? "Game running" : "Ready to play"}</h3>
        <div class="src">${escape(patch)} · <span class="ut2004-path">${escape(s.root ?? "")}</span></div>
      </div>
      ${button("play", label, { primary: true, off: locked || s.running })}
    </div>
    <div class="ut99-row ut2004-options">
      ${optimizeButton(s, locked)}
      <button type="button" class="ut99-secondary" data-extlink="${INSTALLER}" title="OldUnreal's free installer for the full game">Download UT2004</button>
    </div>
    <div class="ut99-row ut2004-options">
      ${s.full_screen === null ? "" : `<label><input type="checkbox" data-ut2004-option="full_screen"${s.full_screen ? " checked" : ""}${s.running || s.busy ? " disabled" : ""}> Full screen</label>`}
      <label><input type="checkbox" data-ut2004-option="high_priority"${s.high_priority ? " checked" : ""}> High process priority</label>
      <button type="button" class="link-btn" data-ut2004="folder">Open folder</button>
      <button type="button" class="link-btn" data-ut2004="choose">Use another folder…</button>
      ${others.map((f) => `<button type="button" class="link-btn" data-ut2004="use" data-id="${escape(f.root)}">Use ${escape(f.root)} (${SOURCES[f.source]})</button>`).join("")}
    </div>
    ${s.interrupted ? `<div class="warn">A patch was interrupted. Your old files are put back before the next step or launch.</div>` : ""}
    ${s.requires_admin ? `<div class="warn">Your UT2004 is set to "Run as administrator". Windows asks for permission each time it starts, and High process priority doesn't reach it. ${button("clear-admin", "Remove that setting", { off: locked || s.running })}</div>` : ""}
  </div>`;
}

// ---- PUGs --------------------------------------------------------------------

export function modeLabel(s: Ut2004Status, mode: string | undefined): string {
  return s.pug_modes.find(([id]) => id === mode)?.[1] ?? mode ?? "PUG";
}

export function pugLine(s: Ut2004Status, pug: Pug | null): string {
  if (!pug) return "Checking with TAMPro…";
  const mode = modeLabel(s, pug.mode);
  const count = pug.max_players ? ` ${pug.players ?? 0}/${pug.max_players}` : "";
  switch (pug.state) {
    case "idle":
      return "You aren't in a queue.";
    case "queued":
      return `Queued for ${mode}${count}.`;
    case "readycheck":
      return `${mode}: ${pug.you_readied ? "you're ready" : "ready up now"} (${pug.ready_count ?? 0}/${pug.ready_needed ?? 0} ready).`;
    case "starting":
      return pug.match ? `${mode}: teams are set.` : `${mode}: teams are being picked in Discord.`;
  }
}

export function pugHtml(s: Ut2004Status, pug: Pug | null, queues: Map<string, string>, busy: boolean): string {
  if (!s.pug_configured) return "";
  if (!s.pug_linked)
    return `<div class="ut99-card">
      <h3>TAMPro PUGs <span class="src">optional</span></h3>
      <p>Queue and ready up from here as well as in Discord. Type <code>.launchertoken</code> in the UT2004 Discord and TAMPro sends you a token by direct message. Without it, nothing changes: queue in Discord and join the server as always.</p>
      <form class="ut99-row" data-ut2004-form="token">
        <input type="password" name="token" autocomplete="off" spellcheck="false" aria-label="TAMPro launcher token" placeholder="Paste your launcher token">
        <button type="submit" class="ut99-secondary">Link</button>
      </form>
    </div>`;
  // Teams are being made: joining and leaving are Discord's to decide now.
  const bound = pug?.state === "starting" || pug?.state === "readycheck";
  const ready = pug?.state === "readycheck" && !pug.you_readied;
  const cards = s.pug_modes
    .map(([id, label]) => {
      const mine = pug !== null && pug.state !== "idle" && pug.mode === id;
      const step = bound
        ? ""
        : mine
          ? button("leave", "Leave", { off: busy, id })
          : button("join", "Join", { primary: true, off: busy, id });
      const count = escape(queues.get(id) ?? "–");
      return `<div class="ut2004-mode${mine ? " mine" : ""}" role="group" aria-label="${escape(label)}, ${count} players${mine ? ", you're in" : ""}">
        <strong>${escape(label)}</strong>
        <span class="ut2004-mode-count" title="Players queued">${count}</span>
        ${step}
      </div>`;
    })
    .join("");
  return `<div class="ut99-card${ready ? " ut2004-ready" : ""}">
    ${teamHtml(s, pug)}
    <div class="ut99-row"><h3 class="ut2004-grow">TAMPro PUGs</h3>
      <button type="button" class="link-btn" data-ut2004="unlink">Unlink</button></div>
    <div class="ut99-row"><p class="ut2004-grow" aria-live="polite">${escape(pugLine(s, pug))}</p>
      ${ready ? button("ready", "Ready up", { primary: true, off: busy }) : ""}</div>
    <div class="ut2004-modes">${cards}</div>
  </div>`;
}

// ---- updates and content -------------------------------------------------------

export function updatesHtml(s: Ut2004Status, locked: boolean): string {
  const rows: string[] = [];
  const o = s.offer;
  if (o?.installed) rows.push(`<div class="ok">Patch ${escape(o.tag)} is installed.</div>`);
  else if (o)
    rows.push(`<div class="ut99-row">
      <div class="ut2004-grow"><strong>OldUnreal patch ${escape(o.tag)}</strong>${o.testing ? " (testing)" : ""}
        <div class="src">${o.note ? `${escape(o.note)} ` : ""}${size(o.size_bytes)}. The files it replaces are kept, so you can undo it.</div></div>
      ${button("patch", "Install patch", { off: locked || s.running, id: o.tag })}
    </div>`);
  else if (s.has_testing)
    rows.push(`<div class="src">No stable patch yet. OldUnreal's release candidate is offered when testing builds are on.</div>`);
  else rows.push(`<div class="src">No patch is offered right now.</div>`);
  if (s.applied)
    rows.push(`<div class="ut99-row"><span class="src ut2004-grow">Patch ${escape(s.applied.tag)} installed ${escape(when(s.applied.applied_at))}</span>
      ${button("undo", "Undo patch", { off: locked || s.running, id: s.applied.id })}</div>`);
  if (s.content_total > 0)
    rows.push(
      s.content_missing > 0
        ? `<div class="ut99-row"><div class="ut2004-grow"><strong>Competitive maps and files</strong>
          <div class="src">${s.content_missing} of ${s.content_total} missing or out of date, ${size(s.content_missing_bytes)}.</div></div>
          ${button("content", "Download", { off: locked || s.running })}</div>`
        : `<div class="ok">Competitive maps and files are in place (${s.content_total}).</div>`,
    );
  const source = s.manifest_error
    ? `<div class="warn">Couldn't check for updates: ${escape(s.manifest_error)} Showing what the launcher already knew.</div>`
    : "";
  return `<div class="ut99-card">
    <h3>Updates</h3>
    <div class="ut2004-rows">${rows.join("")}</div>
    <div class="ut99-row ut2004-options">
      <label><input type="checkbox" data-ut2004-option="testing_channel"${s.testing_channel ? " checked" : ""}> Offer testing builds</label>
      ${s.signed || s.manifest_error ? `<button type="button" class="link-btn" data-ut2004="refresh">Check again</button>` : ""}
    </div>${source}
  </div>`;
}

// ---- settings ------------------------------------------------------------------

const values = (all: string[]): string => (all.length === 0 ? "not set" : all.join(", "));

export function changesHtml(changes: Change[]): string {
  return `<table class="ut2004-changes"><thead><tr><th>Setting</th><th>Now</th><th>New</th></tr></thead><tbody>${changes
    .map(
      (c) => `<tr><td title="${escape(`${c.file} [${c.section}]`)}">${escape(c.key)}</td>
      <td>${escape(values(c.current))}</td><td>${escape(values(c.wanted))}</td></tr>`,
    )
    .join("")}</tbody></table>`;
}

export interface ImportPreview {
  folder: string;
  personal: boolean;
  changes: Change[];
}

function importHtml(preview: ImportPreview | null, off: boolean): string {
  if (!preview)
    return `<div class="ut99-row">
      <div class="ut2004-grow"><strong>Import someone's ini files</strong>
        <div class="src">Pick a folder with a <code>UT2004.ini</code> or <code>User.ini</code>. You see every change before it is made.</div></div>
      ${button("import", "Choose folder…", { off })}
    </div>`;
  return `<div>
    <strong>Import from</strong> <span class="ut2004-path">${escape(preview.folder)}</span>
    <div class="ut2004-options"><label><input type="checkbox" data-ut2004-personal${preview.personal ? " checked" : ""}> Also take mouse sensitivity, FOV, resolution, brightness and volumes</label></div>
    ${preview.changes.length === 0 ? `<div class="ok">Your settings already match.</div>` : changesHtml(preview.changes)}
    <div class="ut99-row">
      ${button("import-apply", `Import ${plural(preview.changes.length, "setting")}`, { off: off || preview.changes.length === 0 })}
      ${button("import-cancel", "Cancel")}
    </div>
  </div>`;
}

/** What undoing preset `name` restores: the backup from when it was last
 * applied. None once a restore has been made since. */
export function undoBackup(s: Ut2004Status, name: string): Ut2004Status["backups"][number] | undefined {
  const last = s.backups.find((b) => b.reason === `Before ${name}` || b.reason === "Before restoring a backup");
  return last?.reason === `Before ${name}` ? last : undefined;
}

export function settingsHtml(s: Ut2004Status, preview: ImportPreview | null, locked: boolean): string {
  const off = locked || s.running;
  const presets = s.presets.map((p) => {
    const state =
      p.changes === null
        ? ""
        : p.changes.length === 0
          ? `<span class="ok">Applied</span>`
          : button("preset", "Apply", { off, id: p.id });
    const details = p.changes?.length
      ? `<details><summary>${plural(p.changes.length, "setting")} to change</summary>${changesHtml(p.changes)}</details>`
      : "";
    return `<div><div class="ut99-row"><div class="ut2004-grow"><strong>${escape(p.name)}</strong>
      <div class="src">${escape(p.description)}</div></div>${state}
      ${button("undo-preset", "Undo", { off: off || !undoBackup(s, p.name), id: p.id })}</div>${details}</div>`;
  });
  const backups = s.backups.length
    ? `<details><summary>${plural(s.backups.length, "settings backup")}</summary>${s.backups
        .map(
          (b) => `<div class="ut99-row"><span class="ut2004-grow">${escape(when(b.taken_at))} <span class="src">${escape(b.reason)}</span></span>
          ${button("restore", "Restore", { off, id: b.id })}</div>`,
        )
        .join("")}</details>`
    : "";
  return `<div class="ut99-card">
    <h3>Optimize game</h3>
    ${s.settings_error ? `<div class="warn">Your settings files can't be read: ${escape(s.settings_error)} Start the game once, then come back.</div>` : ""}
    ${s.running ? `<div class="src">Close UT2004 to change settings: it writes its files when it exits.</div>` : ""}
    <div class="ut2004-rows">${presets.join("")}${importHtml(preview, off)}</div>
    ${backups}
  </div>`;
}

// ---- mouse ----------------------------------------------------------------------

// The boxes hold what the file does; `ut2004.ts` fills in the DPI and the
// distance, and switches Apply off, so a redraw never wipes what was typed.
export function mouseHtml(s: Ut2004Status): string {
  if (s.settings_error && !s.mouse) return "";
  const m = s.mouse;
  const box = (name: string, label: string, value: string, off = false): string =>
    `<label>${label}<input type="text" inputmode="decimal" autocomplete="off" name="${name}" value="${escape(value)}"${off ? " disabled" : ""} /></label>`;
  const editor = (now: Mouse): string => `<form data-ut2004-form="mouse">
      <div class="ut2004-mouse">
        ${box("dpi", "Mouse DPI", "")}
        ${box("cm", "Distance for a full turn (cm)", "")}
        ${box("sensitivity", "Game sensitivity", String(now.sensitivity))}
        ${box("fov", "Field of view", String(now.fov))}
        ${box("speed", "Mouse speed left/right", String(now.speed))}
        ${box("look", "Mouse speed up/down", now.look_speed === null ? "" : String(now.look_speed), now.look_speed === null)}
      </div>
      <details><summary>Match my UT4 sensitivity</summary>
        <div class="ut2004-mouse">
          ${box("ut4", "UT4 sensitivity", "")}
          ${box("ut4fov", "UT4 field of view", "")}
        </div>
        <div class="src">Type both, as UT4's settings menu shows them. The game sensitivity above then gives the same turn.</div>
      </details>
      <div class="ut99-row ut2004-options">
        <button type="submit" class="ut99-primary">Apply sensitivity</button>
        <span class="src" data-ut2004-running hidden>Close UT2004 to change this.</span>
      </div>
    </form>`;
  return `<div class="ut99-card">
    <h3>Mouse sensitivity</h3>
    <div class="src">Type your DPI, then a distance or a game sensitivity: the other one follows. Your files are backed up before anything changes.</div>
    ${s.mouse_error ? `<div class="warn">${escape(s.mouse_error)}</div>` : ""}
    ${m ? editor(m) : ""}
    ${s.mouse_notes.map((n) => `<div class="src">${escape(n)}</div>`).join("")}
  </div>`;
}

// ---- live games ----------------------------------------------------------------

// Whose game it is, in one line: the score when there are teams.
function scoreLine(info: ServerInfo): string {
  const { red, blue } = info.roster;
  return red === null || blue === null ? "" : `<span class="ut2004-red">${red}</span> : <span class="ut2004-blue">${blue}</span>`;
}

function rosterHtml(list: Player[]): string {
  const team = (which: Player["team"]): Player[] =>
    list.filter((p) => p.team === which).sort((a, b) => b.score - a.score);
  const column = (which: Player["team"], css: string): string => {
    const players = team(which);
    return players.length === 0
      ? ""
      : `<ul class="ut2004-side ${css}">${players
          .map((p) => `<li><span>${escape(p.name)}</span><span>${p.score}</span></li>`)
          .join("")}</ul>`;
  };
  const teams = column("red", "ut2004-red-team") + column("blue", "ut2004-blue-team");
  // In a team game, those without a team watch.
  const watching = team(null).map((p) => p.name).join(", ");
  if (teams)
    return `<div class="ut2004-roster">${teams}</div>${watching ? `<div class="src">Watching: ${escape(watching)}</div>` : ""}`;
  const columns = column(null, "");
  return columns ? `<div class="ut2004-roster">${columns}</div>` : "";
}

export function serversHtml(rows: ServerRow[] | null, loading: boolean, locked: boolean): string {
  const all = rows ?? [];
  const live = all.filter((r) => (r.info?.players ?? 0) > 0).sort((a, b) => b.info!.players - a.info!.players);
  const quiet = all.filter((r) => !live.includes(r));
  const games = live.map((r) => {
    const i = r.info!;
    return `<div class="ut2004-game">
      <div class="ut99-row"><div class="ut2004-grow"><strong>${escape(r.name)}</strong> ${scoreLine(i)}
        <div class="src">${escape(`${i.map} · ${i.players}/${i.max_players} players · ${i.ping_ms} ms`)}</div></div>
        ${button("spectate", "Watch", { primary: true, off: locked, id: r.address })}
        ${button("join-server", "Join", { off: locked, id: r.address })}</div>
      ${rosterHtml(i.roster.list)}</div>`;
  });
  const empty = quiet.map(
    (r) => `<div class="ut99-row"><div class="ut2004-grow">${escape(r.name)}
      <span class="src">${escape(r.info ? `Empty · ${r.info.map} · ${r.info.ping_ms} ms` : "Didn't answer")}</span></div>
      ${button("join-server", "Join", { off: locked, id: r.address })}</div>`,
  );
  const none = rows === null ? "Asking the servers…" : "Nobody is playing right now.";
  return `<div class="ut99-card">
    <div class="ut99-row"><h3 class="ut2004-grow">Live games</h3>
      <button type="button" class="link-btn" data-ut2004="servers"${loading ? " disabled" : ""}>Refresh</button></div>
    <div class="ut2004-rows">${games.join("") || `<div class="src">${none}</div>`}</div>
    ${empty.length ? `<details><summary>${plural(empty.length, "other server")}</summary><div class="ut2004-rows">${empty.join("")}</div></details>` : ""}
  </div>`;
}

// ---- the server browser ----------------------------------------------------------

// TAM, Freeze Tag and other mods often tell the plain xDeathMatch, so that one
// says nothing and isn't shown.
const MODES: Record<string, string> = {
  xdeathmatch: "",
  xteamgame: "Team Deathmatch",
  teamdeathmatch: "Team Deathmatch",
  teamarenamaster: "TAM",
  arenamaster: "Arena Master",
  freon: "Freon",
  xctfgame: "CTF",
  instagibctf: "Instagib CTF",
  xvehiclectfgame: "Vehicle CTF",
  onsonslaughtgame: "Onslaught",
  asgameinfo: "Assault",
  xbombingrun: "Bombing Run",
  xdoubledom: "Double Domination",
  invasion: "Invasion",
  xmutantgame: "Mutant",
  lastmanstandinggame: "Last Man Standing",
  xlastmanstandinggame: "Last Man Standing",
};

export function modeName(gameType: string): string {
  return MODES[gameType.toLowerCase()] ?? gameType;
}

// Busiest first; those that don't answer last.
export function browserRows(rows: ServerRow[]): ServerRow[] {
  const rank = (r: ServerRow): number => r.info?.players ?? -1;
  return [...rows].sort((a, b) => rank(b) - rank(a));
}

export function browserHeadHtml(loading: boolean): string {
  return `<strong class="ut2004-grow">Servers</strong>
    <button type="button" class="link-btn" data-ut2004="servers"${loading ? " disabled" : ""}>Refresh</button>`;
}

// The TAM servers, always all of them, then the community's with players.
export function browserListHtml(
  tam: ServerRow[],
  community: ServerRow[] | null,
  error: string | null,
  selected: string | null,
): string {
  const note = error
    ? `Couldn't load the community servers: ${escape(error)}`
    : community === null
      ? "Looking for community servers…"
      : community.length === 0
        ? "No community servers with players right now."
        : "";
  return `<h3 class="ut2004-srv-group">TAM servers</h3>${serverRowsHtml(tam, selected) || `<p class="src ut2004-srv-none">Asking the servers…</p>`}
    <h3 class="ut2004-srv-group">Community servers with players</h3>${note ? `<p class="src ut2004-srv-none">${note}</p>` : ""}${serverRowsHtml(community ?? [], selected)}`;
}

function serverRowsHtml(shown: ServerRow[], selected: string | null): string {
  return shown
    .map((r) => {
      const i = r.info;
      const full = i !== null && i.max_players > 0 && i.players >= i.max_players;
      return `<button type="button" class="srv-hub ut2004-srv${r.address === selected ? " sel" : ""}" data-ut2004="select" data-id="${escape(r.address)}" aria-pressed="${r.address === selected}">
        <span class="ut2004-srv-main">
          <span class="srv-hub-name">${escape(r.name || r.address)}</span>
          <span class="ut2004-srv-sub">${escape(i ? [modeName(i.game_type), i.map].filter(Boolean).join(" in ") : "Didn't answer")}</span>
        </span>
        <span class="ut2004-srv-side">
          <span class="srv-count ${full ? "srv-count-full" : "srv-count-open"}">${i ? `${i.players} / ${i.max_players}` : ""}</span>
          <span class="src">${i ? `${i.ping_ms} ms` : ""}</span>
        </span>
      </button>`;
    })
    .join("");
}

export function browserDetailHtml(r: ServerRow | null): string {
  if (!r) return `<p class="src ut2004-srv-none">Select a server.</p>`;
  const i = r.info;
  if (!i)
    return `<div class="ut2004-srv-detail"><h3>${escape(r.name)}</h3>
      <p class="src">The server didn't answer. It may be offline or changing maps.</p></div>`;
  return `<div class="ut2004-srv-detail">
    <h3>${escape(r.name || r.address)} ${i.players > 0 ? scoreLine(i) : ""}</h3>
    ${i.name === r.name ? "" : `<div class="src">${escape(i.name)}</div>`}
    <dl>
      <dt>Map</dt><dd>${escape(i.map)}</dd>
      ${modeName(i.game_type) ? `<dt>Mode</dt><dd>${escape(modeName(i.game_type))}</dd>` : ""}
      <dt>Players</dt><dd>${i.players} / ${i.max_players}</dd>
      <dt>Ping</dt><dd>${i.ping_ms} ms</dd>
      <dt>Address</dt><dd>${escape(r.address)}</dd>
    </dl>
    ${i.players === 0 ? `<p class="src">Nobody is playing right now.</p>` : rosterHtml(i.roster.list)}
  </div>`;
}

export function browserActionsHtml(r: ServerRow | null, installed: boolean, locked: boolean): string {
  const off = !r || !installed || locked;
  const id = r?.address ?? "";
  return `${button("join-server", "Join", { primary: true, off, id })}${button("spectate", "Spectate", { off, id })}
    <div class="row-status src">${installed ? "" : "Choose your UT2004 folder under Overview to play."}</div>`;
}

// ---- Home ----------------------------------------------------------------------

export interface HomeCard {
  title: string;
  line: string;
  // What its button does, or null for the plain "open the tab".
  action: "open" | "play" | "ready";
  label: string;
  off: boolean;
}

// The card, or null when there is nothing to show: Home isn't the place to
// ask a UT4 player to set up a game they don't have.
export function homeCard(s: Ut2004Status | null, pug: Pug | null, launching: boolean): HomeCard | null {
  if (!s?.root) return null;
  if (pug?.state === "readycheck" && !pug.you_readied)
    return { title: "Your PUG filled", line: pugLine(s, pug), action: "ready", label: "Ready up", off: false };
  const line = pug && pug.state !== "idle" ? pugLine(s, pug) : s.applied ? `OldUnreal ${s.applied.tag}` : "Your existing install";
  if (s.busy) return { title: "Working on UT2004", line, action: "open", label: "Show progress", off: false };
  if (launching || s.running)
    return { title: launching ? "Launching…" : "Game running", line, action: "play", label: launching ? "Launching…" : "Playing", off: true };
  return { title: "Ready to play", line, action: "play", label: "Play", off: false };
}
