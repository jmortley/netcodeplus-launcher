export const VOICE_UNAVAILABLE =
  "Launcher-managed Convergence voice is unavailable for this installation or service configuration. " +
  "The game will launch normally without voice enrollment, and the launcher will stay open to show this warning. A previously configured Convergence DLL may still connect; restore the original DLLs to prevent that.";

// Only the backend's pre-auth, pre-spawn marker permits retry on the normal path.
export async function tryVerifiedVoiceLaunch<T>(
  requested: boolean,
  windows: boolean,
  supported: () => Promise<boolean>,
  launch: () => Promise<T>,
): Promise<T | null> {
  if (!requested || !windows) return null;
  try {
    if (!(await supported())) return null;
  } catch {
    return null;
  }
  try {
    return await launch();
  } catch (error) {
    if (String(error).startsWith("VOICE_UNSUPPORTED:")) return null;
    throw error;
  }
}

// The game is already running. A warning or window-action failure must never
// escape as a launch failure or cause a second spawn.
export async function finishVoiceWarning(
  warning: string,
  show: (text: string) => Promise<void>,
  finish: () => Promise<void>,
): Promise<void> {
  try { await show(warning); } catch { /* game already launched */ }
  try { await finish(); } catch { /* game already launched */ }
}

export function warnIfVoiceUnavailable(
  voiceRequested: boolean,
  warn: (message: string) => void | Promise<void>,
): string | null {
  if (!voiceRequested) return null;
  try {
    void Promise.resolve(warn(VOICE_UNAVAILABLE)).catch(() => {});
  } catch {
    // A broken warning UI must not prevent a game or PUG launch.
  }
  return VOICE_UNAVAILABLE;
}

export function windowActionForVoiceWarning(action: string, warning: string | null): string {
  return warning ? "none" : action;
}
