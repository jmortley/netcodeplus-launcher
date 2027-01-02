import type { Action, SeasonView } from "./season-view.js";

// The native state survives a lost reply. Recover with an idempotent restore,
// never by repeating the last click (which could start a second pairing).
// The downloads use it too, with a view and actions of their own.
export function seasonBridge<
  V extends { revision: number } = SeasonView,
  A extends string = Action,
>(
  request: (command: A | "restore" | "status") => Promise<V>,
  subscribe: (changed: () => void) => Promise<unknown>,
  draw: (view: V, force: boolean) => void,
  unavailable: () => void,
) {
  let listening = false;
  let connecting = false;
  let sent = 0;
  let answered = 0;
  let revision = 0;
  let failed = false;
  let missedChange = false;

  async function ask(command: A | "restore" | "status", force = false): Promise<void> {
    // An unsuccessful initial restore could otherwise leave the page showing
    // "Checking" forever after a focus event reads the still-new native state.
    if (!listening || (failed && command !== "restore")) return;
    const id = ++sent;
    const before = revision;
    let view: V;
    try {
      view = await request(command);
    } catch {
      // A later focus refresh at the same revision does not repaint the
      // disabled button, so it cannot stand in for the lost action.
      if (id < answered && (command === "status" || revision !== before || failed)) return;
      answered = Math.max(answered, id);
      failed = true;
      unavailable();
      return;
    }
    if (failed && (id < answered || command !== "restore")) return;
    answered = Math.max(answered, id);
    revision = Math.max(revision, view.revision);
    // draw also checks the native revision. The first successful read after a
    // failure needs to put the controls back even if that revision is unchanged.
    draw(view, force || failed);
    failed = false;
  }

  async function connect(): Promise<void> {
    if (connecting) return;
    if (!listening) {
      connecting = true;
      try {
        await subscribe(() => {
          if (failed) missedChange = true;
          else void ask("status");
        });
        listening = true;
      } catch {
        unavailable();
        return;
      } finally {
        connecting = false;
      }
    }
    missedChange = false;
    await ask("restore", true);
    // A fast keyring lookup can finish before the restore reply arrives.
    if (missedChange && !failed) await ask("status");
  }
  return { ask, connect };
}
