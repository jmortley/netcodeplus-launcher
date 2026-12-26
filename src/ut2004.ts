// ---- UT2004 tab (plays, patches and sets up Unreal Tournament 2004) ---------
//
// Only shown when the launcher was built with the `ut2004` feature
// (`ut2004_enabled`). The backend does every file operation and holds the
// TAMPro token; this file asks, and draws the answers (`ut2004-view.ts`).

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

import { escape, size, when } from "./ut99-format";
import { ask } from "./ut2004-ask";
import { refill, typed, type MouseBoxes } from "./ut2004-mouse";
import {
  browserActionsHtml,
  browserDetailHtml,
  browserHeadHtml,
  browserListHtml,
  browserRows,
  discordHtml,
  errorText,
  homeCard,
  mouseHtml,
  newReadyCheck,
  newTeam,
  playHtml,
  pollDelay,
  pugHtml,
  readPug,
  serversHtml,
  settingsHtml,
  setupHtml,
  UFC_DISCORD,
  undoBackup,
  updatesHtml,
  type Change,
  type ImportPreview,
  type Pug,
  type ServerRow,
  type Ut2004Status,
} from "./ut2004-view";
import "./ut2004.css";

interface Hooks {
  openTab(): void;
  // The game was found, or is no longer there.
  installedChanged(): void;
  // A ready check waits for the player: sound and notification.
  readyAlert(): void;
  // Teams were made or reshuffled: the same, with the player's color.
  teamAlert(team: "red" | "blue"): void;
}

interface Progress {
  step: string;
  done: number;
  total: number;
}

const MODE_KEY = "ncp-ut2004-mode";
const DPI_KEY = "ncp-ut2004-dpi";
// How often the live games are asked for while the tab is looked at.
const SERVERS_EVERY_MS = 20_000;
// How often a running game is looked for, to notice that it has closed.
const RUNNING_EVERY_MS = 3_000;
// How often the community's servers are, while the Servers page is.
const COMMUNITY_EVERY_MS = 60_000;

const tab = {
  hooks: null as Hooks | null,
  status: null as Ut2004Status | null,
  error: null as string | null,
  // The step running from this tab, as the player reads it.
  step: null as string | null,
  // It downloads, so it can be cancelled.
  download: false,
  progress: null as Progress | null,
  message: null as { html: string; warn: boolean } | null,
  launching: false,
  preview: null as ImportPreview | null,
  servers: null as ServerRow[] | null,
  asking: false,
  // The page shown: Overview or Servers.
  // Of the mouse distance and sensitivity, the one typed last.
  mouseKept: null as "cm" | "sensitivity" | null,
  page: "overview" as "overview" | "browser",
  // Other people's servers with players; null until first asked for.
  community: null as ServerRow[] | null,
  communityError: null as string | null,
  communityAsking: false,
  communityAt: 0,
  // The server selected on the Servers page.
  selected: null as string | null,
  pug: null as Pug | null,
  pugBusy: false,
  queues: new Map<string, string>(),
  timer: 0,
  // Counts the polls, so an answer older than the newest question is dropped.
  poll: 0,
};

const $ = (id: string): HTMLElement | null => document.getElementById(id);
const opened = (): boolean => $("view-ut2004")?.classList.contains("active") === true && !document.hidden;

// The mode last joined: in several queues, the one TAMPro tells of.
function mode(): string {
  const modes = tab.status?.pug_modes.map(([id]) => id) ?? [];
  const saved = localStorage.getItem(MODE_KEY);
  return saved !== null && modes.includes(saved) ? saved : (modes[0] ?? "default");
}

export function ut2004Installed(): boolean {
  return !!tab.status?.root;
}

// ---- drawing ------------------------------------------------------------------

// Sets a part only when it differs, so a half-typed token, an open list or
// the focus stays through the polls.
const drawn = new Map<string, string>();
// Tells whether it did.
function put(id: string, html: string): boolean {
  const el = $(id);
  if (!el || drawn.get(id) === html) return false;
  drawn.set(id, html);
  el.innerHTML = html;
  return true;
}

function draw(): void {
  drawHome();
  drawBrowser();
  put("ut2004-discord", discordHtml(UFC_DISCORD));
  const s = tab.status;
  if (!s) {
    put("ut2004-play", tab.error ? `<div class="warn">${escape(tab.error)}</div>` : "Loading…");
    return;
  }
  const locked = tab.step !== null || tab.launching || s.busy;
  put("ut2004-play", s.root ? playHtml(s, locked) : setupHtml());
  put("ut2004-pug", s.root ? pugHtml(s, tab.pug, tab.queues, tab.pugBusy) : "");
  put("ut2004-updates", s.root ? updatesHtml(s, locked) : "");
  put("ut2004-settings", s.root ? settingsHtml(s, tab.preview, locked) : "");
  drawMouse(s, locked);
  put("ut2004-servers", s.root ? serversHtml(tab.servers, tab.asking, locked) : "");
  drawMessage();
}

const mouseForm = (): HTMLFormElement | null => document.querySelector("#ut2004-mouse form");
const mouseBox = (form: HTMLFormElement, name: string): HTMLInputElement =>
  form.elements.namedItem(name) as HTMLInputElement;

function drawMouse(s: Ut2004Status, locked: boolean): void {
  const fresh = put("ut2004-mouse", s.root ? mouseHtml(s) : "");
  const form = mouseForm();
  if (!form) return;
  if (fresh) {
    tab.mouseKept = null;
    mouseBox(form, "dpi").value = localStorage.getItem(DPI_KEY) ?? "";
    refillMouse(form, "dpi");
  }
  const apply = form.querySelector<HTMLButtonElement>("[type=submit]");
  if (apply) apply.disabled = locked || s.running;
  const running = form.querySelector<HTMLElement>("[data-ut2004-running]");
  if (running) running.hidden = !s.running;
}

// Works the other boxes out again after the player typed in `name`.
function refillMouse(form: HTMLFormElement, name: string): void {
  if (name === "cm" || name === "sensitivity") tab.mouseKept = name;
  if (name === "ut4" || name === "ut4fov") tab.mouseKept = "sensitivity";
  const names = ["dpi", "cm", "sensitivity", "fov", "speed", "ut4", "ut4fov"] as const;
  const boxes = Object.fromEntries(names.map((n) => [n, mouseBox(form, n).value])) as unknown as MouseBoxes;
  const now = refill(boxes, name, tab.mouseKept);
  for (const n of names) if (n !== name && now[n] !== boxes[n]) mouseBox(form, n).value = now[n];
  if (name === "dpi" && !Number.isNaN(typed(boxes.dpi))) localStorage.setItem(DPI_KEY, boxes.dpi.trim());
}

function applyMouse(form: HTMLFormElement): Promise<void> {
  const seen = tab.status?.mouse;
  if (!seen) return Promise.resolve();
  const of = (name: string): number => Number(mouseBox(form, name).value.trim().replace(",", ".") || NaN);
  const wanted = {
    sensitivity: of("sensitivity"),
    fov: of("fov"),
    speed: of("speed"),
    look_speed: seen.look_speed === null ? null : of("look"),
  };
  if (Object.values(wanted).some((v) => v !== null && !Number.isFinite(v))) {
    say("Fill in the game sensitivity, field of view and mouse speeds with numbers.", true);
    return Promise.resolve();
  }
  return step("Changing mouse settings", false, async () =>
    changed(await invoke<number>("ut2004_set_mouse", { seen, wanted })),
  );
}

function drawBrowser(): void {
  if (tab.page !== "browser") return;
  const tam = browserRows(tab.servers ?? []);
  const community = tab.community && browserRows(tab.community);
  tab.selected ??= tam[0]?.address ?? null;
  // One that emptied is gone: nothing is selected then, rather than another
  // server slipping under Join.
  const selected = [...tam, ...(community ?? [])].find((r) => r.address === tab.selected) ?? null;
  put("ut2004-srv-head", browserHeadHtml(tab.asking || tab.communityAsking));
  put("ut2004-srv-list", browserListHtml(tam, community, tab.communityError, tab.selected));
  put("ut2004-srv-detail", browserDetailHtml(selected));
  put(
    "ut2004-srv-actions",
    browserActionsHtml(selected, ut2004Installed(), tab.step !== null || tab.launching || tab.status?.busy === true),
  );
}

function drawMessage(): void {
  if (tab.step !== null) {
    const p = tab.progress;
    const share = p && p.total > 0 ? Math.min(100, (p.done / p.total) * 100) : 0;
    put(
      "ut2004-msg",
      `<div class="ut99-card"><div class="ut99-row"><span class="ut2004-grow">${escape(p?.step ?? tab.step)}${
        p && p.total > 0 ? ` · ${size(p.done)} of ${size(p.total)}` : ""}</span>
        ${tab.download ? `<button type="button" class="ut99-secondary" data-ut2004="cancel">Cancel</button>` : ""}</div>
        ${share > 0 ? `<div class="game-progress"><div class="game-progress-bar" style="width:${share.toFixed(1)}%"></div></div>` : ""}</div>`,
    );
    return;
  }
  put("ut2004-msg", tab.message ? `<div class="ut99-card ${tab.message.warn ? "warn" : "ok"}">${tab.message.html}</div>` : "");
}

function drawHome(): void {
  const el = $("dash-ut2004");
  if (!el) return;
  const card = homeCard(tab.status, tab.pug, tab.launching);
  el.hidden = !card;
  if (!card) return;
  put(
    "dash-ut2004",
    `<h3><span class="grow">Unreal Tournament <span>2004</span></span><button class="card-link" data-ut2004-home="open" type="button">Open →</button></h3>
    <div class="dash-ut99-row">
      <div class="dash-ut99-text"><strong>${escape(card.title)}</strong><span>${escape(card.line)}</span></div>
      <button type="button" class="btn ut99-secondary" data-ut2004-home="open">Live games</button>
      <button type="button" class="btn" data-ut2004-home="${card.action}"${card.off ? " disabled" : ""}>${escape(card.label)}</button>
    </div>`,
  );
}

function say(text: string, warn = false): void {
  tab.message = { html: escape(text), warn };
  draw();
}

// ---- status and steps -----------------------------------------------------------

async function read(command: "ut2004_status" | "ut2004_refresh"): Promise<void> {
  const had = ut2004Installed();
  try {
    tab.status = await invoke<Ut2004Status>(command);
    tab.error = null;
  } catch (err) {
    tab.error = errorText(err);
  }
  if (had !== ut2004Installed()) tab.hooks?.installedChanged();
  draw();
}

// Runs one change: shows it, then its outcome, then the new status.
async function step(what: string, download: boolean, work: () => Promise<string>): Promise<void> {
  if (tab.step !== null) return;
  Object.assign(tab, { step: what, download, progress: null, message: null });
  draw();
  try {
    const text = await work();
    tab.message = text ? { html: escape(text), warn: false } : null;
  } catch (err) {
    tab.message = { html: escape(errorText(err)), warn: true };
  }
  Object.assign(tab, { step: null, download: false, progress: null });
  await read("ut2004_status");
}

const changed = (n: number): string =>
  n === 0 ? "Nothing to change." : `Changed ${n} setting${n === 1 ? "" : "s"}. The old files are in the backups below.`;

// Called whenever the tab is opened.
export async function renderUt2004(): Promise<void> {
  await read("ut2004_status");
  void read("ut2004_refresh");
  showPage(tab.page);
  void pollPug();
}

async function askServers(): Promise<void> {
  if (tab.asking) return;
  tab.asking = true;
  draw();
  try {
    tab.servers = await invoke<ServerRow[]>("ut2004_servers");
  } catch (err) {
    say(errorText(err), true);
  }
  tab.asking = false;
  draw();
}

// ---- the server browser -----------------------------------------------------------

async function askCommunity(): Promise<void> {
  if (tab.communityAsking) return;
  tab.communityAsking = true;
  tab.communityAt = Date.now();
  drawBrowser();
  try {
    tab.community = await invoke<ServerRow[]>("ut2004_community");
    tab.communityError = null;
  } catch (err) {
    // Old rows would pass for live ones.
    tab.community = null;
    tab.communityError = errorText(err);
  }
  tab.communityAsking = false;
  drawBrowser();
}

function showPage(page: "overview" | "browser"): void {
  tab.page = page;
  $("view-ut2004")?.setAttribute("data-page", page);
  const overview = $("ut2004-overview");
  const browser = $("ut2004-browser");
  if (overview) overview.hidden = page !== "overview";
  if (browser) browser.hidden = page !== "browser";
  for (const btn of document.querySelectorAll<HTMLElement>(".ut2004-pages button")) {
    btn.classList.toggle("on", btn.dataset.id === page);
    btn.setAttribute("aria-pressed", String(btn.dataset.id === page));
  }
  draw();
  void askServers();
  if (page === "browser" && Date.now() - tab.communityAt >= COMMUNITY_EVERY_MS / 2) void askCommunity();
}

async function launch(address: string | null = null, spectate = false): Promise<void> {
  if (tab.launching) return;
  tab.launching = true;
  tab.message = null;
  draw();
  let failed = false;
  try {
    await invoke("ut2004_launch", { address, spectate });
  } catch (err) {
    failed = true;
    tab.message = { html: escape(errorText(err)), warn: true };
    tab.hooks?.openTab();
  }
  // The process shows up a moment after the start.
  if (!failed) await new Promise((r) => window.setTimeout(r, 3000));
  tab.launching = false;
  await read("ut2004_status");
}

export async function playUt2004(): Promise<void> {
  if (tab.status?.running) return tab.hooks?.openTab();
  await launch();
}

// ---- folders and settings ---------------------------------------------------------

async function pickFolder(title: string): Promise<string | null> {
  const picked = await open({ directory: true, title });
  return typeof picked === "string" ? picked : null;
}

async function use(path: string): Promise<void> {
  tab.preview = null;
  await step("Checking the folder", false, async () => {
    await invoke("ut2004_choose", { path });
    return "";
  });
}

async function previewImport(folder: string, personal: boolean): Promise<void> {
  try {
    const changes = await invoke<Change[]>("ut2004_import_preview", { folder, personal });
    tab.preview = { folder, personal, changes };
    tab.message = null;
    draw();
  } catch (err) {
    say(errorText(err), true);
  }
}

async function setOption(name: string, on: boolean): Promise<void> {
  const s = tab.status;
  if (!s) return;
  try {
    if (name === "full_screen") await invoke("ut2004_set_full_screen", { on });
    else
      await invoke("ut2004_set_options", {
        testingChannel: name === "testing_channel" ? on : s.testing_channel,
        highPriority: name === "high_priority" ? on : s.high_priority,
      });
  } catch (err) {
    tab.message = { html: escape(errorText(err)), warn: true };
  }
  // The tick box moved without us: draw it from the status in any case.
  drawn.delete("ut2004-play");
  drawn.delete("ut2004-updates");
  await read("ut2004_status");
}

// ---- TAMPro -----------------------------------------------------------------------

async function pollPug(): Promise<void> {
  window.clearTimeout(tab.timer);
  const s = tab.status;
  if (!s?.pug_configured || !s.pug_linked) return;
  const mine = ++tab.poll;
  const [status, queues] = await Promise.allSettled([
    invoke<string>("ut2004_pug_status", { mode: mode() }),
    opened() ? invoke<string>("ut2004_pug_queues") : Promise.reject(new Error("not looked at")),
  ]);
  if (mine !== tab.poll) return;
  if (status.status === "fulfilled") {
    const before = tab.pug;
    tab.pug = readPug(status.value) ?? { state: "idle" };
    if (newReadyCheck(before, tab.pug)) tab.hooks?.readyAlert();
    const team = newTeam(before, tab.pug);
    if (team) tab.hooks?.teamAlert(team);
  } else if (opened()) {
    tab.message = { html: escape(errorText(status.reason)), warn: true };
  }
  if (queues.status === "fulfilled") readQueues(queues.value);
  draw();
  tab.timer = window.setTimeout(() => void pollPug(), pollDelay(tab.pug, opened()));
}

function readQueues(json: string): void {
  try {
    const list = (JSON.parse(json) as { queues?: { mode: string; players: number; max_players: number }[] }).queues;
    if (Array.isArray(list)) tab.queues = new Map(list.map((q) => [String(q.mode), `${q.players}/${q.max_players}`]));
  } catch {
    // The counts are a nicety; the queue works without them.
  }
}

async function pugStep(work: () => Promise<string>): Promise<void> {
  if (tab.pugBusy) return;
  tab.pugBusy = true;
  draw();
  try {
    const text = await work();
    tab.message = text ? { html: escape(text), warn: false } : null;
  } catch (err) {
    tab.message = { html: escape(errorText(err)), warn: true };
  }
  tab.pugBusy = false;
  await pollPug();
}

const queueAction = (action: "joinpug" | "leavepug", of: string): Promise<void> =>
  pugStep(async () => {
    const answer = JSON.parse(await invoke<string>("ut2004_pug_action", { action, mode: of })) as { message?: unknown };
    return typeof answer.message === "string" ? answer.message : "Done.";
  });

const readyUp = (): Promise<void> =>
  pugStep(async () => {
    const answer = readyAnswer(await invoke<string>("ut2004_pug_ready"));
    return answer ? "You're ready." : "That ready check is over.";
  });

const readyAnswer = (json: string): boolean => (JSON.parse(json) as { state?: string }).state === "readied";

async function setToken(token: string | null): Promise<void> {
  try {
    await invoke("ut2004_set_token", { token });
    Object.assign(tab, { pug: null, message: null });
  } catch (err) {
    tab.message = { html: escape(errorText(err)), warn: true };
  }
  await read("ut2004_status");
  await pollPug();
}

// ---- clicks -------------------------------------------------------------------------

async function act(action: string, id: string): Promise<void> {
  const s = tab.status;
  if (!s) return;
  switch (action) {
    case "play":
      return launch();
    case "folder":
      return invoke<void>("ut2004_open_folder").catch((err: unknown) => say(errorText(err), true));
    case "choose": {
      const path = await pickFolder("Choose your UT2004 folder");
      return path === null ? undefined : use(path);
    }
    case "use":
      return use(id);
    case "refresh":
      return read("ut2004_refresh");
    case "clear-admin":
      try {
        await invoke("ut2004_clear_requires_admin");
        say("UT2004 now starts without the Windows prompt.");
      } catch (err) {
        say(errorText(err), true);
      }
      return read("ut2004_status");
    case "cancel":
      return invoke<void>("ut2004_cancel");
    case "patch":
      if (
        s.offer?.testing &&
        !(await ask({
          title: `Install OldUnreal patch ${id}?`,
          text: [
            `${id} is a release candidate. Some servers or their anti-cheat may refuse it until it is final.`,
            "You can undo it here at any time.",
          ],
          ok: "Install",
        }))
      )
        return;
      return step(`Downloading patch ${id}`, true, async () => {
        await invoke("ut2004_install_patch", { tag: id });
        return `Patch ${id} is installed.`;
      });
    case "undo":
      return step("Putting the old files back", false, async () => {
        await invoke("ut2004_undo_patch", { id });
        return "The patch was undone.";
      });
    case "content":
      return step("Downloading maps and files", true, async () => {
        const n = await invoke<number>("ut2004_install_content");
        return `Downloaded ${n} file${n === 1 ? "" : "s"}.`;
      });
    case "optimize": {
      const p = s.presets.find((x) => x.id === id);
      const n = p?.changes?.length ?? 0;
      if (
        !p ||
        !(await ask({
          title: `Apply ${p.name} settings?`,
          text: [
            p.description,
            `${n} setting${n === 1 ? "" : "s"} will change. Your current files are backed up first, and you can undo this under Optimize game. The full list is there too.`,
          ],
          ok: "Optimize",
        }))
      )
        return;
      return act("preset", id);
    }
    case "preset":
      return step("Changing settings", false, async () => changed(await invoke<number>("ut2004_apply_preset", { id })));
    case "undo-preset": {
      const p = s.presets.find((x) => x.id === id);
      const backup = p && undoBackup(s, p.name);
      if (
        !backup ||
        !(await ask({
          title: `Undo ${p.name}?`,
          text: [
            `Your settings files go back to how they were on ${when(backup.taken_at)}, just before ${p.name} was applied.`,
            "Anything you changed in them since then, such as binds, sensitivity or other settings applied here, goes back too. Your current files are backed up first.",
          ],
          ok: "Undo",
        }))
      )
        return;
      return step("Undoing", false, async () => {
        await invoke("ut2004_restore", { id: backup.id });
        return `${p.name} was undone. Your earlier settings are back.`;
      });
    }
    case "restore":
      if (
        !(await ask({
          title: "Restore this backup?",
          text: ["Your settings files go back to how they were then. The current ones are backed up first."],
          ok: "Restore",
        }))
      )
        return;
      return step("Restoring settings", false, async () => {
        await invoke("ut2004_restore", { id });
        return "Your settings were restored.";
      });
    case "import": {
      const folder = await pickFolder("Choose the folder with the ini files");
      return folder === null ? undefined : previewImport(folder, false);
    }
    case "import-cancel":
      tab.preview = null;
      return draw();
    case "import-apply": {
      const p = tab.preview;
      if (!p) return;
      return step("Importing settings", false, async () => {
        const n = await invoke<number>("ut2004_import_apply", { folder: p.folder, personal: p.personal });
        tab.preview = null;
        return changed(n);
      });
    }
    case "page":
      return showPage(id === "browser" ? "browser" : "overview");
    case "select":
      tab.selected = id;
      return drawBrowser();
    case "servers":
      if (tab.page === "browser") void askCommunity();
      return askServers();
    case "join-server":
      return launch(id);
    case "spectate":
      return launch(id, true);
    case "join":
      localStorage.setItem(MODE_KEY, id);
      return queueAction("joinpug", id);
    case "leave":
      return queueAction("leavepug", id);
    case "ready":
      return readyUp();
    case "unlink":
      return setToken(null);
  }
}

export async function initUt2004(hooks: Hooks): Promise<void> {
  const enabled = await invoke<boolean>("ut2004_enabled").catch(() => false);
  if (!enabled || tab.hooks) return;
  tab.hooks = hooks;
  const nav = $("nav-ut2004");
  if (nav) nav.style.display = "";
  for (const el of document.querySelectorAll<HTMLElement>(".ut2004-only")) el.hidden = false;

  const view = $("view-ut2004");
  view?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut2004]");
    if (btn && !btn.disabled) void act(btn.dataset.ut2004 ?? "", btn.dataset.id ?? "");
  });
  view?.addEventListener("change", (ev) => {
    const el = ev.target as HTMLInputElement | HTMLSelectElement;
    if (el.dataset.ut2004Option !== undefined) void setOption(el.dataset.ut2004Option, (el as HTMLInputElement).checked);
    if (el.dataset.ut2004Personal !== undefined && tab.preview)
      void previewImport(tab.preview.folder, (el as HTMLInputElement).checked);
  });
  view?.addEventListener("submit", (ev) => {
    ev.preventDefault();
    const form = ev.target as HTMLFormElement;
    if (form.dataset.ut2004Form === "token") void setToken(String(new FormData(form).get("token") ?? ""));
    if (form.dataset.ut2004Form === "mouse") void applyMouse(form);
  });
  view?.addEventListener("input", (ev) => {
    const box = ev.target as HTMLInputElement;
    if (box.form?.dataset.ut2004Form === "mouse") refillMouse(box.form, box.name);
  });
  $("dash-ut2004")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut2004-home]");
    if (!btn || btn.disabled) return;
    const action = btn.dataset.ut2004Home ?? "open";
    if (action === "open") {
      showPage("overview");
      hooks.openTab();
    }
    else void act(action, "");
  });
  // Back from the game or another window: the files and the queue may differ.
  window.addEventListener("focus", () => {
    if (tab.step !== null || tab.launching) return;
    void read("ut2004_status").then(() => pollPug());
  });

  // The window gets the focus back before the game has quite gone.
  window.setInterval(() => {
    if (tab.status?.running && !tab.launching) void read("ut2004_status");
  }, RUNNING_EVERY_MS);
  window.setInterval(() => {
    if (!opened() || tab.status?.running) return;
    void askServers();
    if (tab.page === "browser" && Date.now() - tab.communityAt >= COMMUNITY_EVERY_MS) void askCommunity();
  }, SERVERS_EVERY_MS);

  await listen<Progress>("ut2004-progress", (e) => {
    tab.progress = e.payload;
    drawMessage();
  });
  await read("ut2004_status");
  await pollPug();
}
