// ---- UT99 tab: the log file ------------------------------------------------
//
// `invoke` for the UT99 tab's files: the same call, and a command that fails
// is also written to the UT99 log (src-tauri ut99::log), one line with its
// name and error text (a refusal sent as an object by its sentence). The
// "Open log" row under Advanced options shows the file, for a tester to
// send with a problem report.

import { invoke as tauriInvoke, type InvokeArgs, type InvokeOptions } from "@tauri-apps/api/core";

import { errorText } from "./ut99-format";
import { resultHtml, showResult } from "./ut99-result";

export async function invoke<T>(command: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T> {
  try {
    return await tauriInvoke<T>(command, args, options);
  } catch (err) {
    // Never in the way of the caller's own handling.
    void tauriInvoke("ut99_log_error", { command, error: errorText(err) }).catch(() => {});
    throw err;
  }
}

let wired = false;

function escape(value: string): string {
  return value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

// The row for Advanced options.
export function logHtml(): string {
  return `<div class="ut99-advanced-row" id="ut99-log">Send this file when you report a problem.
    <button type="button" class="link-btn" data-ut99-log>Open log</button>${resultHtml("log")}</div>`;
}

// Opens the log. It changes nothing, so it is no action that ends a result;
// a failure is a result of its own.
async function openLog(): Promise<void> {
  try {
    await invoke("ut99_open_log");
  } catch (err) {
    showResult("log", `<span class="warn">${escape(String(err))}</span>`);
  }
}

// Wires the button. Called once at launcher start.
export function initUt99Log(): void {
  if (wired) return;
  wired = true;
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-log]");
    if (!btn || btn.disabled) return;
    void openLog();
  });
}
