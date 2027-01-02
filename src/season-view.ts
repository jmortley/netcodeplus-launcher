// ---- Private access: what it says ------------------------------------------
//
// Text and HTML only, from the backend's view; `season.ts` does the rest. The
// season's name is not in here: the backend sends it once the server has
// confirmed the player. Everything the backend sends goes through `escape`.

import { escape } from "./ut99-format.js";

// The sign-in page. Shown so it can be typed or copied when the browser does
// not open; the launcher itself opens its own copy of the address.
export const SIGN_IN_PAGE = "https://ut4stats.com/api/season/link/";

export type Phase =
  | "loading"
  | "idle"
  | "starting"
  | "pairing"
  | "checking"
  | "signed_in"
  | "signing_out";

export type Notice =
  | "closed"
  | "code_expired"
  | "not_completed"
  | "rate_limited"
  | "unavailable"
  | "bad_reply"
  | "not_saved"
  | "not_read"
  | "session_ended"
  | "session_expired"
  | "signed_out";

// Mirrors the `season_*` commands' View.
export interface SeasonView {
  revision: number;
  phase: Phase;
  code: string | null;
  code_seconds: number | null;
  browser_failed: boolean;
  trouble: boolean;
  title: string | null;
  name: string | null;
  // Only shown here. What the game gets, the backend takes from the session.
  player_name: string | null;
  expires_at: string | null;
  session_seconds: number | null;
  notice: Notice | null;
  can_cancel: boolean;
  can_retry: boolean;
  hold_seconds: number | null;
  remote_left: boolean;
  local_left: boolean;
  can_finish: boolean;
}

// The `season_*` commands a button can ask for.
export type Action = "sign_in" | "open_browser" | "cancel" | "retry" | "sign_out";

const NOTICES: Record<Notice, string> = {
  closed: "Private access isn't open right now. Try again later.",
  code_expired: "That code expired or was already used. Sign in again to get a new one.",
  not_completed:
    "The sign-in wasn't completed. It may have been cancelled, Discord may have had a problem, or this account may not have access.",
  rate_limited: "Too many tries from your connection. Wait a moment before trying again.",
  unavailable:
    "The sign-in service can't be reached right now. Check your internet connection, or try again later.",
  bad_reply:
    "The sign-in service sent an answer the launcher can't accept. Check that your PC's date and time are right, then try again.",
  not_saved:
    "Your PC's credential store didn't save the sign-in, so you were not signed in. Try again.",
  not_read: "Your PC's credential store couldn't be read, so a saved sign-in wasn't checked.",
  session_ended: "Your session is no longer valid. Sign in again.",
  session_expired: "Your session ran out. Sign in again.",
  signed_out: "You're signed out.",
};

// "4:05"; "1:02:03" from an hour up.
export function clock(seconds: number): string {
  const left = Math.max(0, Math.ceil(seconds));
  const two = (n: number) => String(n).padStart(2, "0");
  const h = Math.floor(left / 3600);
  const m = Math.floor((left % 3600) / 60);
  return h > 0 ? `${h}:${two(m)}:${two(left % 60)}` : `${m}:${two(left % 60)}`;
}

// "7 h 59 min"; the last minute counts down.
export function sessionLeft(seconds: number): string {
  if (seconds < 60) return `${Math.max(0, Math.ceil(seconds))} s`;
  const minutes = Math.floor(seconds / 60);
  const h = Math.floor(minutes / 60);
  return h > 0 ? `${h} h ${minutes % 60} min` : `${minutes} min`;
}

// The one time that is running down in this view, and how it is said.
export function countdown(view: SeasonView): { seconds: number; text: (n: number) => string } | null {
  if (view.phase === "pairing") return { seconds: view.code_seconds ?? 0, text: clock };
  if (view.phase === "signed_in") return { seconds: view.session_seconds ?? 0, text: sessionLeft };
  if (view.phase === "idle" && view.hold_seconds) return { seconds: view.hold_seconds, text: clock };
  return null;
}

function button(action: Action, label: string, kind: "" | "link-btn" = "", off = false): string {
  return `<button id="season-${action}" type="button"${kind && ` class="${kind}"`} data-season="${action}"${off ? " disabled" : ""}>${label}</button>`;
}

const actions = (...buttons: string[]) =>
  `<div class="season-actions">${buttons.filter(Boolean).join("")}</div>`;

// The number changes every second; a screen reader is not told each time.
function counter(view: SeasonView): string {
  const now = countdown(view);
  return now ? `<span data-season-left aria-hidden="true">${now.text(now.seconds)}</span>` : "";
}

function pairingHtml(view: SeasonView): string {
  const address = `<span class="season-address">${SIGN_IN_PAGE}</span>
    <button type="button" class="link-btn" data-copy="${SIGN_IN_PAGE}">Copy address</button>`;
  return `<p>${
    view.browser_failed
      ? `<span class="warn">Your browser didn't open.</span> Open this page yourself:`
      : "This page opened in your browser:"
  }<br />${address}</p>
    <p>Enter this code there, then sign in with Discord:</p>
    <div class="season-code">${escape(view.code ?? "")}</div>
    <p class="src">It works for ${counter(view)} more and only once.</p>
    <p class="season-care"><strong>Only enter the code from your own launcher.</strong> Never enter a code somebody sent you: it would sign them in as you.</p>
    ${view.trouble ? `<p class="warn">The sign-in service isn't answering. Still trying…</p>` : ""}
    ${actions(button("open_browser", "Open browser again"), button("cancel", "Cancel", "link-btn"))}`;
}

function signedInHtml(view: SeasonView): string {
  const ends = new Date(view.expires_at ?? "");
  const at = Number.isNaN(ends.getTime())
    ? ""
    : ` at ${ends.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
  // An older server doesn't suggest one. Then there is nothing to say about it.
  const inGame = view.player_name
    ? `<p>UT4 name: <strong>${escape(view.player_name)}</strong></p>
    <p class="src">Suggested to the game each time you press Play. You can still change it in the game.</p>`
    : "";
  return `<p class="ok">${escape(view.title ?? "")}</p>
    <p>Roster name: <strong>${escape(view.name ?? "")}</strong></p>
    ${inGame}
    <p class="src">Your session ends${at} (${counter(view)} left).</p>
    ${actions(button("sign_out", "Sign out", "link-btn"))}`;
}

function idleHtml(view: SeasonView): string {
  const waiting = view.hold_seconds !== null;
  const bad = view.notice !== null && view.notice !== "signed_out";
  const lines = [
    view.notice
      ? `<p${bad ? ' class="warn"' : ""}>${NOTICES[view.notice]}</p>`
      : `<p class="src">For invited players. You sign in with Discord in your browser.</p>`,
  ];
  if (view.remote_left) {
    lines.push(
      `<p class="warn">The server didn't confirm the sign-out. Your session expires one hour after you start signing in.</p>`,
    );
  }
  if (view.local_left) {
    lines.push(
      `<p class="warn">The saved sign-in couldn't be removed from your PC's credential store.${
        view.remote_left ? " The launcher may sign you in again the next time it starts." : ""
      }</p>`,
    );
  }
  if (view.can_retry) {
    lines.push('<p class="src">Check this session again or sign out before switching accounts.</p>');
  }
  if (waiting) lines.push(`<p class="src">You can try again in ${counter(view)}.</p>`);
  return `${lines.join("")}
    ${actions(
      view.can_retry
        ? button("retry", "Check again", "", waiting)
        : button("sign_in", "Sign in with Discord", "", waiting),
      view.can_finish
        ? button("sign_out", "Try signing out again", "link-btn", waiting)
        : view.can_retry
          ? button("sign_out", "Sign out", "link-btn")
          : "",
    )}`;
}

function bodyHtml(view: SeasonView): string {
  const cancel = view.can_cancel ? actions(button("cancel", "Cancel", "link-btn")) : "";
  switch (view.phase) {
    case "loading":
      return '<p class="src">Checking your access…</p>';
    case "checking":
      return `<p class="src">Checking your access…</p>${cancel || actions(button("sign_out", "Sign out", "link-btn"))}`;
    case "starting":
      return `<p class="src">Getting a code…</p>${cancel}`;
    case "signing_out":
      return `<p class="src">Signing out…</p>`;
    case "pairing":
      return pairingHtml(view);
    case "signed_in":
      return signedInHtml(view);
    case "idle":
      return idleHtml(view);
  }
}

export function seasonHtml(view: SeasonView): string {
  return `<h2>Private access</h2>${bodyHtml(view)}`;
}
