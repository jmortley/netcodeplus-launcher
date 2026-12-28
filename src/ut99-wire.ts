// ---- UT99 tab: what Install, Update, Clean reinstall and Repair send --------
//
// The requests of ut99.ts whose values the backend compares with its own,
// built here without the page so tests/wire can check them.

import { escape } from "./ut99-format.js";

// Mirrors ncp_manifest::ut99::Arch (kebab-case).
export type Ut99Arch = "windows-amd64" | "windows-x86";

// Mirrors ncp_host::ut99::switch::PreviousBuild: the previous build as the
// player agrees to replace it, sent back exactly as received.
export interface Ut99PreviousBuild {
  tag: string;
  arch: Ut99Arch;
  sha256: string;
  // Seconds since 1970 (UTC); null when it was not noted.
  set_aside_at: number | null;
  note: string | null;
  // The folder's own identity; a folder put in its place has another.
  tree: string | null;
}

// Mirrors src-tauri ut99::install::Ut99Offer.
export type Ut99Offer = { kind: "files" } | { kind: "build"; tag: string; arch: Ut99Arch; sha256: string };

// The part of the check's answer (src-tauri ut99::Ut99ManifestStatus) an
// offer is made from.
export interface OfferSource {
  selected: { tag: string; arch: Ut99Arch; sha256: string } | null;
  up_to_date: boolean;
}

// What an Install, Update or Clean reinstall click sends: the build the
// check (`m`, or `error` when it failed) selected, or files only when the
// build is current (`filesOnly`). null when the tab can't tell which: then
// there is no button to click, only Check for updates, because the backend
// takes no click without an offer.
export function offerOf(m: OfferSource | null, error: string | null, filesOnly: boolean): Ut99Offer | null {
  if (!m || error !== null) return null;
  if (filesOnly) return m.up_to_date ? { kind: "files" } : null;
  return m.selected ? { kind: "build", tag: m.selected.tag, arch: m.selected.arch, sha256: m.selected.sha256 } : null;
}

// The command and arguments of an Install or Update (`path`: the folder
// picked for a fresh install, null for the recorded one) or a Clean
// reinstall, with `offer` and `backup` (whether to back the settings up
// before a step that swaps the game folder).
export function installRequest(
  reinstall: boolean,
  path: string | null,
  offer: Ut99Offer,
  backup: boolean,
):
  | { command: "ut99_reinstall"; args: { offer: Ut99Offer; backup: boolean } }
  | { command: "ut99_install"; args: { path: string | null; offer: Ut99Offer; backup: boolean } } {
  return reinstall
    ? { command: "ut99_reinstall", args: { offer, backup } }
    : { command: "ut99_install", args: { path, offer, backup } };
}

// What Restore previous build sends.
export function revertCall(backup: boolean): { command: "ut99_revert"; args: { backup: boolean } } {
  return { command: "ut99_revert", args: { backup } };
}

// What a Repair sends: the previous build the player agreed to replace, as
// the backend sent it, the yes to installing the runtime first, and whether
// to back the settings up before the game's files are made again.
export interface RepairArgs {
  consent: Ut99PreviousBuild | null;
  runtimeConsent: boolean;
  backup: boolean;
}

// What a Repair that did nothing asks before it can go on.
export interface RepairAsk {
  previous: Ut99PreviousBuild | null;
  runtime: boolean;
}

// The first Repair request: nothing agreed to yet, the backup answer given.
export function firstRepair(backup: boolean): RepairArgs {
  return { consent: null, runtimeConsent: false, backup };
}

// The next Repair request after the player said yes to what `ask` asked;
// earlier answers stay.
export function repairAgain(sent: RepairArgs, ask: RepairAsk): RepairArgs {
  return { consent: ask.previous ?? sent.consent, runtimeConsent: sent.runtimeConsent || ask.runtime, backup: sent.backup };
}

// A settings backup one Repair already made before it had to ask again
// (`taken`, its id; null for none), and the old backups it removed making
// it.
export interface RepairBackup {
  taken: string | null;
  pruned: string[];
}

export const NO_REPAIR_BACKUP: RepairBackup = { taken: null, pruned: [] };

// What a Repair answer that asks again (`answer`, ut99::verify::Ut99Repair,
// whose `backup_taken` and `pruned` are left out unless set) adds to what
// the same Repair's earlier answers said (`before`).
export function repairBackupOf(answer: { backup_taken?: string | null; pruned?: string[] | null }, before: RepairBackup): RepairBackup {
  const pruned = (answer.pruned ?? []).filter((id) => !before.pruned.includes(id));
  return { taken: answer.backup_taken ?? before.taken, pruned: [...before.pruned, ...pruned] };
}

// What the tab says about the old backups the launcher deleted (`pruned`,
// their ids) to keep the number of backups kept; null for none.
export function prunedText(pruned: readonly string[]): string | null {
  if (pruned.length === 0) return null;
  return pruned.length === 1
    ? "To keep the number of backups you chose, the launcher deleted 1 old backup."
    : `To keep the number of backups you chose, the launcher deleted ${pruned.length} old backups.`;
}

export const REPAIR_NOT_STARTED = "Repair didn't start. Nothing was changed.";
export const REPAIR_BACKED_UP = "Repair didn't start. A settings backup was already made; it is in Profiles & backups.";

// What the tab says while a Repair asks again and after its question is
// cancelled, from the backup it already made (`made`).
export function repairStoppedLines(made: RepairBackup): string[] {
  if (made.taken === null) return [REPAIR_NOT_STARTED];
  const pruned = prunedText(made.pruned);
  return pruned === null ? [REPAIR_BACKED_UP] : [REPAIR_BACKED_UP, pruned];
}

// How the tab names an architecture.
export function archLabel(arch: Ut99Arch): string {
  return arch === "windows-amd64" ? "64-bit" : "32-bit";
}

// ---- UT99 tab: Clean reinstall -------------------------------------------

// The build a Clean reinstall would install now: the check's selected build,
// or null while there is none to name (a check running or failed). Clean
// reinstall is off while this is null.
export function reinstallOffer(
  m: OfferSource | null,
  error: string | null,
): Extract<Ut99Offer, { kind: "build" }> | null {
  const offer = offerOf(m, error, false);
  return offer?.kind === "build" ? offer : null;
}

// The question Clean reinstall asks, naming the build `offer` it installs.
export function reinstallQuestion(offer: Extract<Ut99Offer, { kind: "build" }>): string {
  return `Make a clean install of ${offer.tag} (${archLabel(offer.arch)}) with PG's settings?\n\nYour settings and downloaded maps are not carried over to the new install. Your demos and screenshots are.\n\nYour current install is kept as the previous build, so you can go back to it, until you delete it or the next change replaces it.`;
}

// The Clean reinstall question when the launcher backs up without asking.
export function reinstallBackedUpQuestion(offer: Extract<Ut99Offer, { kind: "build" }>): string {
  return `${reinstallQuestion(offer)}\n\nYour settings are saved as a backup first.`;
}

// What Clean reinstall sends once the player said yes: the offer named in
// the question (`asked`), only while the check still offers exactly that
// build (`now`, from reinstallOffer). null: the offer changed while the
// question was open, so nothing is sent and the player clicks again.
export function reinstallAfterQuestion(
  asked: Extract<Ut99Offer, { kind: "build" }>,
  now: Ut99Offer | null,
): Extract<Ut99Offer, { kind: "build" }> | null {
  return now?.kind === "build" && now.tag === asked.tag && now.arch === asked.arch && now.sha256 === asked.sha256
    ? asked
    : null;
}

// What the tab says when the offer changed while the question was open.
export const REINSTALL_OFFER_CHANGED =
  "The build on offer changed before you answered, so nothing was done: click Clean reinstall again.";

// ---- UT99 tab: whether the game runs -------------------------------------

// Looks in a row that got no answer before the tab says it can't tell
// whether the game runs.
export const GAME_LOOK_TRIES = 3;

// What the tab knows about its looks at the game: failed looks in a row,
// and whether it can tell at all. While it can't, the game counts as
// running: Play and everything that needs the game closed stay off.
export interface GameLook {
  failures: number;
  unknown: boolean;
}

// A look that worked, by the game poll or by reading the status (opening
// the tab, Check for updates): the tab can tell again.
export const GAME_KNOWN: GameLook = { failures: 0, unknown: false };

// A look that got no answer; `waitOver`: the wait for a launch is over.
export function lookFailed(look: GameLook, waitOver: boolean): GameLook {
  const failures = look.failures + 1;
  return { failures, unknown: look.unknown || waitOver || failures >= GAME_LOOK_TRIES };
}

// How long Launching waits for the game to appear once Play or Aim trainer
// has started it.
export const LAUNCH_WAIT_MS = 30000;

// Whether the wait for a launched game is over at `now`. It begins when the
// launch command answered that the game was started (`startedAt`); while
// that command still runs (`null`) there is no deadline.
export function launchWaitOver(startedAt: number | null, now: number): boolean {
  return startedAt !== null && now - startedAt >= LAUNCH_WAIT_MS;
}

// The heading's words about the game, from what the tab knows now; null
// when it says nothing about the game.
export function gameHeading(look: GameLook, launching: boolean, running: boolean): string | null {
  if (launching) return "Launching…";
  if (look.unknown) return "Can't tell if the game is running";
  return running ? "Game running" : null;
}

// The line under the heading, from what the tab knows now: drawn with the
// tab, so it goes with the state that made it and never replaces a result.
export function gameLine(look: GameLook, launching: boolean, running: boolean): string | null {
  if (look.unknown)
    return "The launcher can't tell whether Unreal Tournament is running. Click Check for updates to look again.";
  return launching || running ? "Close UT99 to change settings, import files or install updates." : null;
}

// ---- UT99 tab: Video & audio -------------------------------------------------

// Mirrors ncp_host::ut99::tune::ScreenMode: how the Windows game starts.
export type ScreenMode = "fullscreen" | "borderless" | "window";

// Mirrors ncp_host::ut99::tune::Renderer.
export interface Renderer {
  id: string;
  label: string;
}

// Mirrors src-tauri ut99::install::Ut99Settings: read from the installed
// UnrealTournament.ini on every status, never remembered.
export interface Ut99Settings {
  // The renderer all three renderer keys name; null when they disagree or
  // one is missing.
  renderer: string | null;
  renderer_offered: boolean;
  renderers: Renderer[];
  // null when the game doesn't use its Windows client.
  screen_mode: ScreenMode | null;
  headphone_audio: boolean;
  // FrameRateLimit of the client section the game reads; null = no limit.
  frame_rate_limit: number | null;
}

// Which renderer to try first, by PC.
export const RENDERER_GUIDE: readonly { pc: string; order: string }[] = [
  { pc: "Modern PC", order: "ICBIND → Vulkan → Direct3D 11 → OpenGL → XOpenGL" },
  { pc: "Older or low-end PC, including older Intel graphics", order: "Direct3D 9 → OpenGL" },
  { pc: "Intel Arc", order: "Vulkan → OpenGL" },
];

// What a player calls the renderer whose class is `value`: its name in the
// Renderer list without "(default)"; a value the list doesn't offer as it is.
export function rendererName(renderers: readonly Renderer[], value: string): string {
  const id = value.trim().toLowerCase();
  return renderers.find((r) => r.id.toLowerCase() === id)?.label.replace(/ \(default\)$/, "") ?? value;
}

// The Borderless fullscreen box for a game that starts in `mode`: ticked or
// not, and the line under it; null: no box.
export function borderlessBox(mode: ScreenMode | null): { checked: boolean; note: string | null } | null {
  if (mode === null) return null;
  return {
    checked: mode === "borderless",
    note: mode === "window" ? "The game is set to run in a window. Tick this box for borderless fullscreen." : null,
  };
}

// What a click on the Borderless fullscreen box sends.
export function setBorderlessCall(enabled: boolean): { command: "ut99_set_borderless"; args: { enabled: boolean } } {
  return { command: "ut99_set_borderless", args: { enabled } };
}

// ---- UT99 tab: the lines of the note at the top --------------------------

// One line of the note: which, and what its Dismiss does: a line id the
// launcher's state remembers for this install (ut99_dismiss), "step" for
// the backend's own dismiss of the step, or null when it has no Dismiss.
export interface NoteLine {
  kind: "frame-here" | "frame-driver" | "old-ini" | "step";
  dismiss: "frame-driver" | "old-ini" | "step" | null;
}

export interface NoteFacts {
  // The build's own frame rate limit is the one to use (true) or the
  // graphics driver's (false); null when there is no build to tell.
  launcherLimit: boolean | null;
  // The game's own limit is set.
  limitSet: boolean;
  // The backups list's `step`: the backup Undo puts back, null for none.
  step: string | null;
  // The line ids dismissed for this install (Ut99Status.dismissed).
  dismissed: readonly string[];
}

// The lines the note shows, top to bottom; none: no note at all. The line
// that asks for the launcher's limit has no Dismiss: it goes once the limit
// is set. The old INI and driver lines can't tell whether the advice was
// followed. The Undo line is there exactly while the backend names a step.
export function noteLines(f: NoteFacts): NoteLine[] {
  const gone = new Set(f.dismissed);
  const lines: NoteLine[] = [];
  if (f.launcherLimit === true && !f.limitSet) lines.push({ kind: "frame-here", dismiss: null });
  if (f.launcherLimit === false && !gone.has("frame-driver")) lines.push({ kind: "frame-driver", dismiss: "frame-driver" });
  if (!gone.has("old-ini")) lines.push({ kind: "old-ini", dismiss: "old-ini" });
  if (f.step !== null) lines.push({ kind: "step", dismiss: "step" });
  return lines;
}

// ---- UT99 tab: settings backups ---------------------------------------------
//
// Mirrors the backups commands of src-tauri ut99, as tests/wire/backups.json
// fixes them.

export type Ut99BackupReason =
  | { kind: "import"; source: string }
  | { kind: "restore_pg"; file: string }
  | { kind: "restore"; from: string }
  | { kind: "use_pg_all" }
  | { kind: "clean_reinstall" }
  | { kind: "update"; tag: string; arch: Ut99Arch }
  | { kind: "repair_game" }
  | { kind: "restore_previous" }
  | { kind: "manual" };

export interface Ut99Backup {
  // The backup's folder name; sent back with Restore.
  id: string;
  at: string;
  // When it was last put back; null when never.
  restored_at: string | null;
  reason: Ut99BackupReason;
  build: { tag: string; arch: Ut99Arch };
  // Made on the installed build. One made on another build is restored
  // too; its row shows the build.
  same_build: boolean;
  // It recorded which settings PG's list had for its build, so a restore on
  // another build can tell which settings are new there.
  keys_recorded: boolean;
  files: string[];
  // The settings files a restore of it would delete now: those the install
  // has and this backup of the same build doesn't. [] for another build,
  // whose restore leaves such files alone.
  removes: string[];
  // A backup of another build: whether its restore now gives the settings
  // new in the installed build PG's values ("added"), or why not: no PG
  // settings list for the installed build at hand, or no record of its own
  // build's settings. null for a backup of the installed build.
  pg_values: Ut99PgValues | null;
  // The player locked it: the launcher never deletes it and doesn't count it
  // toward the number kept. Left out unless locked.
  locked?: boolean;
  // The name the player gave it. Plain text: shown only escaped, never
  // used as a path. Left out unless named.
  name?: string;
  // The newest copy of its line and locked: never deleted, not counted.
  // Left out unless so.
  pinned?: boolean;
  // An older copy of an overwritten backup: no Lock or Unlock on it. Left
  // out unless so.
  older?: boolean;
}

export type Ut99PgValues = "added" | "no_list" | "no_record";

// Newest first. `step`: the backup taken by the latest import, Restore PG
// settings or restore; null when there is none.
export interface Ut99Backups {
  backups: Ut99Backup[];
  step: string | null;
}

// Carried by every result that made a backup (or could have): the backups
// deleted when the launcher removed old backups, and sentences about any that couldn't be.
export interface Ut99Pruned {
  pruned: string[];
  notes: string[];
}

export interface Ut99BackedUp extends Ut99Pruned {
  id: string;
  list: Ut99Backups;
}

export interface Ut99Restored extends Ut99Pruned {
  // The backup of the files as they were just before; null when the
  // request said no backup.
  backup: string | null;
  restored: string[];
  // The settings files deleted because the backup doesn't have them.
  removed: string[];
  // The settings files already were as the backup holds them: nothing was
  // taken or written.
  already: boolean;
  // The keys of the settings new in the installed build that a backup of
  // another build lacked and that got PG's value, one per setting.
  pg_added: string[];
  // Why a backup of another build got no PG value for settings new in the
  // installed build: no settings list for it at hand, or no record of its
  // own build's settings; null otherwise.
  pg_not_added: "no_list" | "no_record" | null;
  // null: the files were put back, but the list couldn't be read after.
  list: Ut99Backups | null;
}

// A refused or part-way restore: part-way when `restored` names a file.
// `step_changed`: an Undo refused because the step no longer names the
// backup it was clicked for; nothing was touched, and this is the list as
// it is now. null for every other refusal. `removals_changed`: refused
// because the files the restore would delete are no longer the ones the
// question named; nothing was touched, and `list` is the list as it is now
// (null when it couldn't be read).
export interface Ut99RestoreRefusal {
  message: string;
  backup: string | null;
  restored: string[];
  left: string[];
  step_changed: Ut99Backups | null;
  removals_changed: boolean;
  list: Ut99Backups | null;
}

// What Restore PG settings answers (the tab's own fields aside).
export interface Ut99ResetBackup extends Ut99Pruned {
  backup: string | null;
  kept: string[];
}

export const backupsListCall = { command: "ut99_backups_list", args: {} } as const;
export const backupNowCall = { command: "ut99_backup_now", args: {} } as const;
// The note's Dismiss of the step line shown, `id` being its backup; the
// backend clears the step only while it still names `id`, and answers the
// list (with a newer step, when there is one).
export function dismissStepCall(id: string): { command: "ut99_backup_dismiss_step"; args: { id: string } } {
  return { command: "ut99_backup_dismiss_step", args: { id } };
}

// Whether the row `b` is locked: only when the backend says so.
export function isLocked(b: Ut99Backup): boolean {
  return b.locked === true;
}

// What Lock (`locked`) or Unlock of the backup `id` sends. Works while the
// game runs; the backend answers the list afterwards.
export function setLockedCall(id: string, locked: boolean): { command: "ut99_backup_set_locked"; args: { id: string; locked: boolean } } {
  return { command: "ut99_backup_set_locked", args: { id, locked } };
}

// A refused Lock or Unlock: the sentence, and the list as it is now (null
// when none came).
export interface Ut99LockRefusal {
  message: string;
  list: Ut99Backups | null;
}

// A Lock's error as the tab reads it: a refusal object, or a sentence.
export function lockRefusal(err: unknown): Ut99LockRefusal {
  if (typeof err === "object" && err !== null && "message" in err) {
    const r = err as Partial<Ut99LockRefusal>;
    return { message: String(r.message), list: r.list ?? null };
  }
  return { message: String(err), list: null };
}

// Under the number of backups kept.
export const LOCKED_NOT_COUNTED = "Profiles are never deleted and don't count toward this number.";

// The most characters a name has; the backend refuses more.
export const NAME_MAX = 40;

// The name of `b`, plain text; null when it has none.
export function backupName(b: Ut99Backup): string | null {
  return b.name !== undefined && b.name !== "" ? b.name : null;
}

// What Rename of the backup `id` sends: `name` as typed (the backend trims
// it; empty takes the name away). Works while the game runs; the backend
// answers the list afterwards, or refuses as Lock does.
export function renameCall(id: string, name: string): { command: "ut99_backup_rename"; args: { id: string; name: string } } {
  return { command: "ut99_backup_rename", args: { id, name } };
}

// What Overwrite of the pinned backup `id` sends. Needs the game closed; the
// backend answers as Back up now does, or refuses as Lock does.
export function overwriteCall(id: string): { command: "ut99_backup_overwrite"; args: { id: string } } {
  return { command: "ut99_backup_overwrite", args: { id } };
}

// Pinned: the newest copy of its line and locked. Never deleted, not
// counted; it is a profile: it shows under Profiles and offers Overwrite.
export function isPinned(b: Ut99Backup): boolean {
  return b.pinned === true;
}

// The rows always shown (profiles: pinned, every one) and the automatic
// backups, both in the backend's order.
export function splitBackups(backups: readonly Ut99Backup[]): { pinned: Ut99Backup[]; other: Ut99Backup[] } {
  return { pinned: backups.filter(isPinned), other: backups.filter((b) => !isPinned(b)) };
}

// The toggle of the automatic backups: its text, with their number either
// way; null when there are none.
export function otherToggle(other: readonly Ut99Backup[], open: boolean): string | null {
  if (other.length === 0) return null;
  return `${open ? "Hide" : "Show"} backups (${other.length})`;
}

// After Back up now made `id` (the list `list` as answered): the automatic
// backups open when the new one is listed there (so its Lock is at hand),
// and the button to focus; nothing for a backup the launcher made itself.
export function afterBackUpNow(list: Ut99Backups, id: string): { open: boolean; focus: string | null } {
  const b = list.backups.find((x) => x.id === id);
  if (!b || isPinned(b)) return { open: false, focus: null };
  return { open: true, focus: lockButton(b) === null ? null : `[data-ut99-backup="lock"][data-id="${id}"]` };
}

// The Lock button of a row: "Lock", "Unlock", or null on an older copy of an
// overwritten backup (a lock there would pin nothing).
export function lockButton(b: Ut99Backup): "Lock" | "Unlock" | null {
  if (b.older === true) return null;
  return isLocked(b) ? "Unlock" : "Lock";
}

// A row's title (plain text): its name, or its time as `date` says it.
export function backupTitle(b: Ut99Backup, date: (at: string) => string): string {
  return backupName(b) ?? date(b.at);
}

// How a sentence names `b` (plain text): "Sniper" in quotes, or its time.
export function backupCalled(b: Ut99Backup, date: (at: string) => string): string {
  const name = backupName(b);
  return name === null ? date(b.at) : `"${name}"`;
}

// A row's title and the smaller text under it, as HTML (escaped). Title:
// the name in bold, or else what made the backup, said short. Under it:
// its time, then what made it (a named row), then when it was last put
// back. The exact time is [`exactWhen`] of `b.at` (the cell's tooltip).
export function backupCellsHtml(b: Ut99Backup, date: (at: string) => string): { title: string; sub: string } {
  const name = backupName(b);
  const reason = backupShortReason(b.reason, date);
  const sub = [
    date(b.at),
    ...(name === null ? [] : [reason]),
    ...(b.restored_at === null ? [] : [`Restored ${date(b.restored_at)}`]),
  ].join(" · ");
  return {
    title: name === null ? escape(reason) : `<strong class="ut99-backups-name">${escape(name)}</strong>`,
    sub: escape(sub),
  };
}

// A button's aria-label (escaped for an attribute): "Restore the backup
// "Sniper"", "Lock the backup 2026-12-20 10:15".
export function backupAria(verb: string, b: Ut99Backup, date: (at: string) => string): string {
  return escape(`${verb} the backup ${backupCalled(b, date)}`);
}

// What Overwrite asks (plain text: a dialog).
export function overwriteQuestion(b: Ut99Backup, date: (at: string) => string): string {
  return `Overwrite ${backupCalled(b, date)} with your current settings? The copy it replaces moves to Automatic backups.`;
}

// Under Profiles: what a profile is, or, when there is none, how to make one.
export const PROFILES_NOTE = "Profiles are settings you keep: Save as profile, or Lock a backup. The launcher never deletes them.";
export const NO_PINNED = "No profiles yet. Use Save as profile to keep your current settings, or Lock a backup.";

// What Restore of `b` sends; `backup` from [`backupArg`]. `undo`: clicked
// in the note's line about the step, so the backend restores it only while
// the step still names it. `removes`: the settings files the question named
// as deleted, so the backend restores only while those are what it would
// delete. `pgValues`: for a backup of another build, what the question said
// about PG's values for settings new in this build (left out for a backup of
// this build), so the backend restores only while that is what it would do.
export interface RestoreCall {
  command: "ut99_backup_restore";
  args: { id: string; backup: boolean; undo: boolean; removes: string[]; pgValues?: Ut99PgValues };
}

// `pg`: what the question said about PG's values; by default the row's own.
export function restoreCall(
  b: Ut99Backup,
  backup: boolean,
  undo: boolean,
  removes: readonly string[],
  pg: Ut99PgValues | null = b.pg_values,
): RestoreCall {
  const args = { id: b.id, backup, undo, removes: [...removes] };
  return { command: "ut99_backup_restore", args: pg === null ? args : { ...args, pgValues: pg } };
}

// What a Restore click on the backup `id` sends once its question is
// answered (`backup`), from the list as the tab holds it now (`stale`: the
// step may have changed since it was read), with `removes` and `pg` exactly
// as the question named them, whatever the list says now (`pg` left out:
// the row's own). An Undo (`undo`) is sent only while the step still names
// `id`; a restore from the list is sent while the list has `id`. null:
// nothing is sent.
export function restoreRequest(
  id: string,
  undo: boolean,
  backup: boolean,
  list: Ut99Backups | null,
  stale: boolean,
  removes: readonly string[],
  pg?: Ut99PgValues | null,
): RestoreCall | null {
  const b = undo ? shownStep(list, stale) : (list?.backups.find((x) => x.id === id) ?? null);
  return b && b.id === id ? restoreCall(b, backup, undo, removes, pg === undefined ? b.pg_values : pg) : null;
}

// What a restore question said about PG's values ([`restoreStep`]): sent
// back with the request.
export function askedPgValues(step: RestoreStep): Ut99PgValues | null {
  return step.other?.pg ?? null;
}

// What the tab says when the backend refused because the files a restore
// would delete changed after the question.
export const REMOVALS_CHANGED =
  "Your settings files changed since the launcher asked, so nothing was restored. Click Restore again to see what it would delete now.";

// What the tab says when an Undo is no longer for the last change.
export const STEP_MOVED = "Your latest settings change isn't the one this Undo was for any more, so nothing was put back.";

// What the tab says when the backend refused because what the restore does
// about PG's values for settings new in this build changed after the
// question (the backend's own sentence).
export const PG_VALUES_CHANGED =
  "What this restore does with settings that are new in this build changed since the launcher asked, so nothing was restored. Click Restore again to see what it does now.";

// What the tab says when the list couldn't be read right before a restore
// question: nothing is asked or sent.
export const RESTORE_LIST_UNREAD =
  "Nothing was restored, because the list of backups couldn't be read just now. Click Check for updates to read it again.";

// What the tab says when the backup clicked in the list is gone from it.
export const BACKUP_GONE = "Nothing was restored, because that backup is no longer in the list.";

// What Use PG's value for all sends: the basis of the flags the tab showed.
export function usePgAllCall(basis: string, backup: boolean): { command: "ut99_settings_use_pg_all"; args: { basis: string; backup: boolean } } {
  return { command: "ut99_settings_use_pg_all", args: { basis, backup } };
}

// What Restore PG settings of `file` sends.
export function resetSettingsCall(file: string, backup: boolean): { command: "ut99_reset_settings"; args: { file: string; backup: boolean } } {
  return { command: "ut99_reset_settings", args: { file, backup } };
}

// A restore's error as the tab reads it: a refusal object, or a sentence.
export function restoreRefusal(err: unknown): Ut99RestoreRefusal {
  if (typeof err === "object" && err !== null && "message" in err) {
    const r = err as Partial<Ut99RestoreRefusal>;
    return {
      message: String(r.message),
      backup: r.backup ?? null,
      restored: r.restored ?? [],
      left: r.left ?? [],
      step_changed: r.step_changed ?? null,
      removals_changed: r.removals_changed === true,
      list: r.list ?? null,
    };
  }
  return { message: String(err), backup: null, restored: [], left: [], step_changed: null, removals_changed: false, list: null };
}

// What the tab does with a refusal `r`: the sentence it shows, whether at
// the top (`top`) or in the backups box; the list to keep (null: none
// came); whether files were put back (the settings are read again); and
// whether the list is read again. A refusal that touched nothing never
// says files were put back.
export interface RefusalShown {
  message: string;
  top: boolean;
  list: Ut99Backups | null;
  filesChanged: boolean;
  reread: boolean;
}

export function refusalShown(r: Ut99RestoreRefusal): RefusalShown {
  if (r.step_changed !== null) return { message: r.message, top: true, list: r.step_changed, filesChanged: false, reread: false };
  if (r.removals_changed) return { message: REMOVALS_CHANGED, top: false, list: r.list, filesChanged: false, reread: r.list === null };
  // Part-way: files may have been put back, and the step moved.
  return { message: r.message, top: false, list: null, filesChanged: r.restored.length > 0, reread: true };
}

// What the tab does with a restore's error `err` ([`refusalShown`]); a
// refusal because what the restore does about PG's values changed since the
// question touched nothing and comes with the list as it is now (read again
// when none came).
export function restoreRefusalShown(err: unknown): RefusalShown {
  if (typeof err === "object" && err !== null && "pg_values_changed" in err && err.pg_values_changed === true) {
    const list = restoreRefusal(err).list;
    return { message: PG_VALUES_CHANGED, top: false, list, filesChanged: false, reread: list === null };
  }
  return refusalShown(restoreRefusal(err));
}

// The backup the note's Undo puts back, from the list.
export function stepBackup(list: Ut99Backups | null): Ut99Backup | null {
  return list?.backups.find((b) => b.id === list.step) ?? null;
}

// The step the note offers to undo: none while the step may have changed
// since the list was read (`stale`), so no older step is shown as the last.
export function shownStep(list: Ut99Backups | null, stale: boolean): Ut99Backup | null {
  return stale ? null : stepBackup(list);
}

// The backup made last; the list itself is in order of last use.
export function newestMade(backups: readonly Ut99Backup[]): Ut99Backup | null {
  return backups.reduce<Ut99Backup | null>(
    (newest, b) => (newest === null || Date.parse(b.at) > Date.parse(newest.at) ? b : newest),
    null,
  );
}

// What a row says made the backup (plain text; `date` formats a time).
export function backupReasonText(r: Ut99BackupReason, date: (at: string) => string): string {
  switch (r.kind) {
    case "import":
      return `Before the import from ${r.source}`;
    case "restore_pg":
      return `Before Restore PG settings (${r.file})`;
    case "restore":
      return `Before restoring the backup from ${date(r.from)}`;
    case "use_pg_all":
      return "Before Use PG's value for all";
    case "clean_reinstall":
      return "Before the clean reinstall";
    case "update":
      return `Before the update to ${r.tag} (${archLabel(r.arch)})`;
    case "repair_game":
      return "Before Repair rebuilt the game";
    case "restore_previous":
      return "Before going back to the previous build";
    case "manual":
      return "You made this backup";
  }
}

// What made the backup, said short for its row (plain text; `date`
// formats a time). Keeps what tells rows apart: the folder imported from,
// the file, the backup restored, the build updated to.
export function backupShortReason(r: Ut99BackupReason, date: (at: string) => string): string {
  switch (r.kind) {
    case "import":
      return `Before import from ${r.source}`;
    case "restore_pg":
      return `Before Restore PG settings (${r.file})`;
    case "restore":
      return `Before restoring ${date(r.from)}`;
    case "use_pg_all":
      return "Before Use PG's value for all";
    case "clean_reinstall":
      return "Before clean reinstall";
    case "update":
      return `Before update to ${r.tag} (${archLabel(r.arch)})`;
    case "repair_game":
      return "Before Repair";
    case "restore_previous":
      return "Before going back a build";
    case "manual":
      return "Manual backup";
  }
}

// What the row of a backup of another build adds: the build it was made on.
export function otherBuildText(b: Ut99Backup): string {
  return `Made on ${b.build.tag} (${archLabel(b.build.arch)})`;
}

// What the confirmation of a restore of a backup made on another build
// says about it (`build` named as a row names it, `pg` the backend's
// `pg_values`), before the backup line. PG's values are promised only when
// the backend says the restore can add them.
function otherBuildRestore(build: string, pg: Ut99PgValues | null): string {
  const fresh =
    pg === "added"
      ? "get PG's values"
      : pg === "no_record"
        ? "keep the game's own defaults"
        : "don't get PG's values, because the launcher doesn't have PG's settings list for this build right now. They keep the game's own defaults";
  return `This backup was made on ${build}. Your settings files are replaced with the ones from that backup. Settings that are new in the build you have now ${fresh}.`;
}

// "A", "A and B", "A, B and C".
function andList(names: readonly string[]): string {
  return names.length <= 1 ? (names[0] ?? "") : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

// What a restore question says about the settings files it deletes (the
// backup's `removes`); "" when it deletes none.
function removesText(files: readonly string[]): string {
  if (files.length === 0) return "";
  return `Restore deletes your ${andList(files)}, because this backup doesn't have ${files.length === 1 ? "it" : "them"}.`;
}

// The restore step of `b` for [`backupPrompt`], `date` its date as shown.
// Its `removes` are the names the question shows, and the ones the
// restore request sends.
export function restoreStep(b: Ut99Backup, date: string): RestoreStep {
  const name = backupName(b);
  const named = name === null ? {} : { name };
  return b.same_build
    ? { kind: "restore", date, removes: [...b.removes], ...named }
    : { kind: "restore", date, removes: [], other: { build: `${b.build.tag} (${archLabel(b.build.arch)})`, pg: b.pg_values }, ...named };
}

// The first sentence of a restore question (plain text): by the backup's
// name when it has one.
function restoreAsk(step: RestoreStep): string {
  return step.name === undefined
    ? `Put your settings back as they were on ${step.date}?`
    : `Restore "${step.name}"? It puts your settings back as they were on ${step.date}.`;
}

// What a restore `step` ([`restoreStep`]) asks when the launcher backs up
// without asking.
export function restoreQuestion(step: RestoreStep): string {
  const ask = restoreAsk(step);
  if (!step.other) {
    const removes = removesText(step.removes);
    return `${ask}\n\n${removes ? `${removes}\n\n` : ""}Your settings as they are now are saved as a new backup first.`;
  }
  return `${ask}\n\n${otherBuildRestore(step.other.build, step.other.pg)} Your current settings are backed up first.`;
}

// What a step that added PG's values for settings new in the build in use
// says (`step` names it, e.g. "Update"); `keys` one per setting. At most a
// few names, then how many more.
export function newSettingsText(step: string, keys: readonly string[]): string {
  const shown = [...new Set(keys)].slice(0, NAMES_SHOWN);
  const more = keys.length - shown.length;
  const names = more > 0 ? `${shown.join(", ")} and ${more} more` : andList(shown);
  return keys.length === 1
    ? `${step} added PG's value for 1 setting that is new in this build: ${names}.`
    : `${step} added PG's values for ${keys.length} settings that are new in this build: ${names}.`;
}

// What the launcher did, after an update or Restore previous build carried
// the settings files into another build, about the settings new in it.
// Mirrors src-tauri ut99::fill::Ut99Filled.
export interface Ut99Filled {
  step: "update" | "restore_previous";
  // The keys that got PG's value, one per setting.
  added: string[];
  not_added: "no_record" | "unpublished" | "not_written" | null;
}

// The sentence for `f`.
export function filledText(f: Ut99Filled): string {
  const step = f.step === "update" ? "Update" : "Restore previous build";
  switch (f.not_added) {
    case null:
      return newSettingsText(step, f.added);
    case "no_record":
      return `${step} didn't add PG's values for settings that are new in this build, because the launcher doesn't know which settings your previous build had. They keep the game's own defaults.`;
    case "unpublished":
      return `${step} didn't add PG's values for settings that are new in this build, because PG has no settings list for this build. They keep the game's own defaults.`;
    case "not_written":
      return f.added.length === 0
        ? `${step} couldn't add PG's values for settings that are new in this build yet. The launcher tries again the next time it checks your settings while the game is closed.`
        : `${newSettingsText(step, f.added)} It couldn't add PG's values to your other settings files yet. The launcher tries again the next time it checks your settings while the game is closed.`;
  }
}

// How many setting names a result names before "and N more".
const NAMES_SHOWN = 3;

// What a restore says when settings new in this build got no PG value.
export const PG_NOT_ADDED = {
  no_list:
    "Settings that are new in this build didn't get PG's values, because the launcher doesn't have PG's settings list for this build right now. Click Check for updates, then Restore this backup again.",
  no_record:
    "Settings that are new in this build didn't get PG's values, because this backup doesn't say which settings its build had. They keep the game's own defaults.",
} as const;

// The note's line about the step backup `b` (plain text) and its button;
// null for a backup no step made. A named backup is named after its date.
export function stepLine(b: Ut99Backup, date: (at: string) => string): { text: string; button: string } | null {
  const name = backupName(b);
  const on = name === null ? date(b.at) : `${date(b.at)} (backup "${name}")`;
  switch (b.reason.kind) {
    case "import":
      return { text: `You imported settings from ${b.reason.source} on ${on}.`, button: "Undo the import" };
    case "restore_pg":
      return { text: `You restored PG's ${b.reason.file} on ${on}.`, button: "Undo" };
    case "restore":
      return { text: `You put back your settings from ${date(b.reason.from)} on ${on}.`, button: "Undo" };
    case "use_pg_all":
      return { text: `You set your settings to PG's values on ${on}.`, button: "Undo" };
    case "clean_reinstall":
      return {
        text: `You made a clean reinstall on ${on}. Your settings from before are saved as a backup.`,
        button: "Restore my settings",
      };
    // Those steps carry the settings over: nothing to undo.
    case "update":
    case "repair_game":
    case "restore_previous":
    case "manual":
      return null;
  }
}

// ---- UT99 tab: whether a step backs the settings up first -------------------

// How many settings backups the launcher keeps, as the tab's status says.
// Above 0 it backs the settings up before a step without asking; 0 (or no
// status yet) asks every time. The one place this rule lives in the tab.
export function backsUpAutomatically(backupsKept: number | null | undefined): boolean {
  return typeof backupsKept === "number" && backupsKept > 0;
}

// The most backups the player can ask to keep.
export const MOST_BACKUPS_KEPT = 100;

// What the tab says, and sends nothing, for a number of backups that isn't one.
export const BACKUPS_KEPT_REFUSAL = "Type a whole number from 0 to 100.";

// The number typed in the box as the tab sends it; null when it isn't a
// whole number from 0 to 100.
export function backupsKeptOf(text: string): number | null {
  const t = text.trim();
  if (!/^\d+$/.test(t)) return null;
  const n = Number(t);
  return n <= MOST_BACKUPS_KEPT ? n : null;
}

// What Save of the number of backups to keep sends.
export function setBackupsKeptCall(count: number): { command: "ut99_set_backups_kept"; args: { count: number } } {
  return { command: "ut99_set_backups_kept", args: { count } };
}

// How many rows the list shows before Show all.
export const BACKUP_ROWS_SHOWN = 5;

// The rows the list shows: all when `all`, else the newest few; `more` is
// the Show all button's text, or null when every row shows anyway.
export function shownBackups<T>(backups: readonly T[], all: boolean): { rows: readonly T[]; more: string | null } {
  if (backups.length <= BACKUP_ROWS_SHOWN) return { rows: backups, more: null };
  return all
    ? { rows: backups, more: "Show fewer" }
    : { rows: backups.slice(0, BACKUP_ROWS_SHOWN), more: `Show all (${backups.length})` };
}

// With 0 backups kept, a step that changes the settings files asks
// ONE question that both confirms it and asks about the backup: a dialog
// with three buttons. `yes` does the step with a backup, `no` without one,
// `cancel` nothing.
export interface BackupPrompt {
  title: string;
  text: string;
  yes: string;
  no: string;
  cancel: string;
}

// `removes`: the settings files it deletes (a backup's `removes`).
// `other`: the backup was made on another build (`build` named as a row
// names it); `pg`: its `pg_values`. `name`: the backup's name, plain text,
// when it has one.
export interface RestoreStep {
  kind: "restore";
  date: string;
  removes: string[];
  other?: { build: string; pg: Ut99PgValues | null };
  name?: string;
}

export type BackupStep =
  | { kind: "reset"; file: string }
  | RestoreStep
  // `settings`: how many, as the Import button says it ("12 settings").
  | { kind: "import"; settings: string }
  | { kind: "use_pg_all" }
  // `question`: the clean reinstall question naming the build.
  | { kind: "reinstall"; question: string }
  // `build`: the build named as the Update button names it.
  | { kind: "update"; build: string }
  | { kind: "repair" }
  | { kind: "revert" };

const ASK = "Back up your current settings first?";

// The question a step asks with 0 backups kept.
export function backupPrompt(step: BackupStep): BackupPrompt {
  switch (step.kind) {
    case "reset":
      return {
        title: `Restore PG's ${step.file}`,
        text: `Replace ${step.file} with PG's settings?\n\nYour other settings files are not changed.\n\n${ASK}`,
        yes: "Back up and replace",
        no: "Replace without a backup",
        cancel: "Cancel",
      };
    case "restore": {
      const removes = removesText(step.removes);
      const lost = removes
        ? `${removes} If you restore without a backup, you can't get ${step.removes.length === 1 ? "it" : "them"} back.\n\n`
        : "";
      return {
        title: "Restore settings",
        text: `${restoreAsk(step)}\n\n${lost}${step.other ? `${otherBuildRestore(step.other.build, step.other.pg)}\n\n` : ""}${ASK}`,
        yes: "Back up and restore",
        no: "Restore without a backup",
        cancel: "Cancel",
      };
    }
    case "import":
      return {
        title: "Import settings",
        text: `Import ${step.settings}?\n\n${ASK}`,
        yes: "Back up and import",
        no: "Import without a backup",
        cancel: "Cancel",
      };
    case "use_pg_all":
      return {
        title: "PG's settings",
        text: `Set these settings to PG's values?\n\n${ASK}`,
        yes: "Back up and set them",
        no: "Set them without a backup",
        cancel: "Cancel",
      };
    case "reinstall":
      return {
        title: "Clean reinstall",
        text: `${step.question}\n\n${ASK}`,
        yes: "Back up and reinstall",
        no: "Reinstall without a backup",
        cancel: "Cancel",
      };
    case "update":
      return {
        title: "Update UT99",
        text: `Update to ${step.build}?\n\n${ASK}`,
        yes: "Back up and update",
        no: "Update without a backup",
        cancel: "Cancel",
      };
    case "repair":
      return {
        title: "Repair",
        text: `Repair makes the game's files again.\n\n${ASK}`,
        yes: "Back up and repair",
        no: "Repair without a backup",
        cancel: "Cancel",
      };
    case "revert":
      return {
        title: "Go back to the previous build",
        text: `Go back to the build you had before the last change?\n\n${ASK}`,
        yes: "Back up and go back",
        no: "Go back without a backup",
        cancel: "Cancel",
      };
  }
}

// What a step sends as `backup`: true when it backs up without asking (no
// question is asked then); otherwise the button pressed in `prompt`: its
// `yes` true, its `no` false. Anything else (Cancel, or the dialog closed,
// which the dialog reports as no button or as Cancel) is null: no request
// is sent.
export function backupArg(auto: boolean, answer: string | null, prompt: BackupPrompt): boolean | null {
  if (auto) return true;
  return answer === prompt.yes ? true : answer === prompt.no ? false : null;
}

// Added to the result of a step that ran without a backup.
export const NO_BACKUP = "No backup was made, so the launcher can't undo this.";

// After an import with a backup, when the list read again shows it as the
// step Undo puts back.
export const UNDO_IMPORT = "To go back to your settings from before, click <strong>Undo the import</strong> at the top of the tab.";

// What a finished import says about going back to the settings from before
// (HTML). `backup`: the backup it took first and when it was made, null for
// none. `read`: the list was read again after it, showing `step` as the
// step. Undo the import only when that step is this import's backup;
// otherwise that backup is named by its time as `date` says it (never as the
// newest: a later one may be newer by then), and when the list couldn't be
// read, Check for updates reads it again.
export function importBackHtml(
  backup: { id: string; at: string } | null,
  read: boolean,
  step: string | null,
  date: (at: string) => string,
): string {
  if (backup === null) return NO_BACKUP;
  if (read && step === backup.id) return UNDO_IMPORT;
  const saved = `Your settings from before are saved in the backup from <strong>${escape(date(backup.at))}</strong>.`;
  return read
    ? `${saved} To go back to them, click <strong>Show backups</strong>, then <strong>Restore</strong> on that backup.`
    : `${saved} The list of backups couldn't be read just now. To go back to them, click <strong>Check for updates</strong>, then <strong>Show backups</strong>, then <strong>Restore</strong> on that backup.`;
}

// What a finished import shows (HTML, the notes aside): done, how many
// `settings` (as "12 settings"), how to go back (`back`, [`importBackHtml`]),
// its `lines`, and the sentence about the status it couldn't read after
// (`warning`; null when it was read).
export function importDoneHtml(settings: string, back: string, lines: readonly string[], warning: string | null): string {
  return `<span class="ok">✓ Imported ${escape(settings)}. Start the game to try them. ${back}</span>${lines
    .map((l) => `<div class="src">${escape(l)}</div>`)
    .join("")}${warning === null ? "" : `<div class="warn">${escape(warning)}</div>`}`;
}

// Whether Use PG's value for all, sent with `backup`, says it can't be
// undone: it ran without a backup, wrote settings files (`written`), and
// its answer carries no `note` of its own.
export function usePgAllNoBackup(backup: boolean, note: string | null, written: readonly string[]): boolean {
  return !backup && note === null && written.length > 0;
}

// A step's request arguments with the `backup` it sends ([`backupArg`]).
export function withBackup<A extends object>(args: A, backup: boolean): A & { backup: boolean } {
  return { ...args, backup };
}

// What a row adds about the settings files its restore deletes; null when
// it deletes none.
export function rowRemovesText(b: Ut99Backup): string | null {
  return b.removes.length === 0 ? null : `Restoring it deletes your ${andList(b.removes)}.`;
}

// What a finished restore of the backup made at `at` says (plain text).
export function restoredText(r: Ut99Restored, at: string, date: (at: string) => string): string {
  const fresh =
    r.pg_not_added !== null ? ` ${PG_NOT_ADDED[r.pg_not_added]}` : r.pg_added.length > 0 ? ` ${newSettingsText("Restore", r.pg_added)}` : "";
  if (r.already) return `Your settings already are as they were on ${date(at)}.${fresh}`;
  const removed =
    r.removed.length === 0
      ? ""
      : ` Restore deleted your ${andList(r.removed)}, because the backup doesn't have ${r.removed.length === 1 ? "it" : "them"}.`;
  return `✓ Your settings are back as they were on ${date(at)}.${removed}${fresh}${r.backup === null ? ` ${NO_BACKUP}` : ""}`;
}

// ---- UT99 tab: what Install, Update, Clean reinstall and Repair answer -----

// A refused or stopped Install, Update, Clean reinstall or Repair: a
// sentence ("cancelled" for a cancel), or an object. `switched`: the game
// was changed, but the launcher couldn't record it; `notes`: sentences
// about runtime files that stayed, or where they are.
export interface Ut99InstallFailure {
  message: string;
  cancelled: boolean;
  switched: boolean;
  notes: string[];
}

// The error of one of those commands as the tab reads it.
export function installFailure(err: unknown): Ut99InstallFailure {
  if (typeof err === "object" && err !== null && "message" in err) {
    const f = err as Partial<Ut99InstallFailure>;
    return {
      message: String(f.message),
      cancelled: f.cancelled === true,
      switched: f.switched === true,
      notes: Array.isArray(f.notes) ? f.notes.map(String) : [],
    };
  }
  const message = String(err);
  return { message, cancelled: message === "cancelled", switched: false, notes: [] };
}

// What the tab adds when the game was changed but not recorded.
export const SWITCHED_UNRECORDED = "The game was changed anyway. Click Check for updates to see which build you have now.";

// The lines a failure `f` shows (plain text), top first: the backend's
// sentence, or `cancelSentence` (the tab's own) for a cancel that changed
// no game; then the notes about runtime files.
export function installFailureLines(f: Ut99InstallFailure, cancelSentence: string): string[] {
  if (f.switched) return [f.message, SWITCHED_UNRECORDED, ...f.notes];
  return [f.cancelled ? cancelSentence : f.message, ...f.notes];
}

// What a finished Install, Update or Clean reinstall says (plain text):
// `done` and the build's `tag`; a Clean reinstall without a backup
// (`reinstall`, `backup` false) adds that it can't be undone.
export function installedText(done: string, tag: string, reinstall: boolean, backup: boolean): string {
  return `✓ ${done} ${tag}.${reinstall && !backup ? ` ${NO_BACKUP}` : ""}`;
}
