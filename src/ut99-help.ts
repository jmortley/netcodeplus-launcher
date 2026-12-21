// ---- UT99 tab: the Help view --------------------------------------------------
//
// A "Help" button in the UT99 tab switches between the install view
// (#ut99-panel) and PG's help (#ut99-help): a snapshot of the website's
// /launcher page that the signed UT99 manifest names. The backend downloads it
// and checks its digest (`ut99_help`); ut99-help-copy.ts rebuilds it from
// plain elements. Links to https pages open in the browser through the
// launcher's opener; links to a heading scroll the help.

import { invoke } from "./ut99-log";
import { buildHelp, HELP_ID_PREFIX, type HelpHeading } from "./ut99-help-copy";
import "./ut99-help.css";

const help = {
  open: false,
  loading: false,
  // Kept for the session once it loaded; a failure is retried on the next open.
  loaded: false,
};

// The heading a caller asked for; scrolled to once the help is on screen.
let wanted: string | null = null;

// Opens the help, at a heading when `section` names one. A snapshot that has
// no such heading opens at the top.
export function openUt99Help(section?: string): void {
  wanted = section ?? null;
  if (!help.open) {
    help.open = true;
    showView();
  }
  if (help.loaded) scrollToWanted();
  else if (!help.loading) void loadHelp();
}

// `wanted` is the heading's id on the website; the copy gives every id a prefix.
function scrollToWanted(): void {
  if (wanted) document.getElementById(HELP_ID_PREFIX + wanted)?.scrollIntoView({ block: "start" });
  wanted = null;
}

// Wires the toggle and the help's own links. Called once from initUt99.
export function initUt99Help(): void {
  document.getElementById("ut99-help-toggle")?.addEventListener("click", () => {
    help.open = !help.open;
    showView();
    if (help.open && !help.loaded && !help.loading) void loadHelp();
  });
  document.getElementById("ut99-help")?.addEventListener("click", (ev) => {
    const t = ev.target as HTMLElement | null;
    if (t?.closest("[data-ut99-help-retry]")) return void loadHelp();
    const to = t?.closest<HTMLElement>("[data-ut99-help-to]")?.dataset.ut99HelpTo;
    if (to) document.getElementById(to)?.scrollIntoView({ block: "start", behavior: "smooth" });
  });
}

function showView(): void {
  const panel = document.getElementById("ut99-panel");
  const view = document.getElementById("ut99-help");
  const toggle = document.getElementById("ut99-help-toggle");
  if (panel) panel.hidden = help.open;
  if (view) view.hidden = !help.open;
  if (toggle) toggle.textContent = help.open ? "Back to UT99" : "Help";
}

// A one-line state in the help view: the spinner, or a message.
function showState(className: string, text: string, retry = false): void {
  const view = document.getElementById("ut99-help");
  if (!view) return;
  const line = document.createElement("div");
  line.className = className;
  line.textContent = text;
  if (retry) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "link-btn";
    btn.dataset.ut99HelpRetry = "";
    btn.textContent = "Try again";
    line.append(" ", btn);
  }
  view.replaceChildren(line);
}

async function loadHelp(): Promise<void> {
  help.loading = true;
  showState("ut99-checking", "Loading the help…");
  try {
    const html = await invoke<string | null>("ut99_help");
    if (html === null) {
      showState("src", "There is no help here yet. Check again later.");
      return;
    }
    const { content, headings } = buildHelp(html);
    const view = document.getElementById("ut99-help");
    if (!view) return;
    const body = document.createElement("div");
    body.className = "ut99-help-body";
    body.append(content);
    view.replaceChildren(contents(headings), body);
    help.loaded = true;
    scrollToWanted();
  } catch (err) {
    showState("warn", `Couldn't load the help: ${String(err)}`, true);
  } finally {
    help.loading = false;
  }
}

// The contents list beside the help: every h2, with its h3s below it.
function contents(headings: HelpHeading[]): HTMLElement {
  const nav = document.createElement("nav");
  nav.className = "ut99-help-toc";
  nav.setAttribute("aria-label", "Contents");
  const title = document.createElement("div");
  title.className = "ut99-help-toc-title";
  title.textContent = "Contents";
  const list = document.createElement("ul");
  headings.forEach((h) => {
    const item = document.createElement("li");
    item.className = h.level === 3 ? "ut99-help-toc-sub" : "";
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "link-btn";
    btn.dataset.ut99HelpTo = h.id;
    btn.textContent = h.text;
    item.append(btn);
    list.append(item);
  });
  nav.append(title, list);
  return nav;
}
