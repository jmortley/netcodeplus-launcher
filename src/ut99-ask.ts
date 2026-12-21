// ---- UT99 tab: the one question before a step that changes settings files --
//
// An import, a Restore PG settings and a restore each ask once. With a
// number of backups kept above 0: the step's own confirmation (none for an
// import), and the backup is taken without asking. With 0: one dialog that
// confirms the step and asks about the backup, with three buttons
// ([`backupPrompt`]). Closing that dialog is Cancel.

import { message } from "@tauri-apps/plugin-dialog";

import { backupArg, backupPrompt, type BackupStep } from "./ut99-wire";

// The `backup` the step sends, or null to send nothing. `confirmAuto` is the
// step's own confirmation, asked only when the launcher backs up without asking (null: the
// step has none).
export async function askStep(
  auto: boolean,
  step: BackupStep,
  confirmAuto: (() => Promise<boolean>) | null,
): Promise<boolean | null> {
  const prompt = backupPrompt(step);
  if (auto) return confirmAuto === null || (await confirmAuto()) ? backupArg(true, null, prompt) : null;
  const answer = await message(prompt.text, {
    title: prompt.title,
    kind: "warning",
    buttons: { yes: prompt.yes, no: prompt.no, cancel: prompt.cancel },
  });
  return backupArg(false, answer, prompt);
}
