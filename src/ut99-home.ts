// The UT99 card on Home: what it says and which buttons it has. Only what
// the launcher already knows is used (the local install status, and the
// update answer if the UT99 tab was opened): Home itself never contacts PG.

export interface Ut99HomeFacts {
  // The local status was read; `failed`: it couldn't be.
  known: boolean;
  failed: boolean;
  // Why the recorded install folder is not used, if it isn't.
  refused: boolean;
  // OldUnreal's build tag; null with none installed.
  tag: string | null;
  // An install, update or repair runs.
  working: boolean;
  launching: boolean;
  running: boolean;
  // The launcher can't tell whether the game runs.
  unsure: boolean;
  // Play is off until the Visual C++ files are there.
  blocked: boolean;
  // The tab offers an Update.
  update: boolean;
}

export interface Ut99HomeButton {
  // "open" shows the UT99 tab; "play" also starts the game there.
  action: "open" | "play";
  label: string;
  primary: boolean;
  disabled?: boolean;
}

export interface Ut99HomeCard {
  title: string;
  line: string;
  buttons: Ut99HomeButton[];
}

// Whether the card offers a Play that works now.
export function canPlay(card: Ut99HomeCard | null): boolean {
  return !!card?.buttons.some((b) => b.action === "play" && !b.disabled);
}

export type TopbarGame = "ut4" | "ut99" | "ut2004";

// The game the top bar's Play button starts: UT4, unless the player chose
// another one (`saved`) and it is installed.
export function topbarGame(ut99Installed: boolean, saved: string | null, ut2004Installed = false): TopbarGame {
  if (ut99Installed && saved === "ut99") return "ut99";
  if (ut2004Installed && saved === "ut2004") return "ut2004";
  return "ut4";
}

// The card, or null while there is nothing to say yet.
export function ut99HomeCard(f: Ut99HomeFacts): Ut99HomeCard | null {
  const open = (label: string, primary = true): Ut99HomeButton => ({ action: "open", label, primary });
  if (f.failed) return { title: "UT99 needs attention", line: "Open the UT99 tab for details.", buttons: [open("Open UT99")] };
  if (!f.known) return null;
  if (f.working)
    return { title: "Working on UT99", line: "An install, update or repair is running.", buttons: [open("Show progress")] };
  if (f.refused) return { title: "UT99 needs attention", line: "Open the UT99 tab for details.", buttons: [open("Open UT99")] };
  if (f.tag === null)
    return {
      title: "Play the original, too",
      line: "With OldUnreal's patch and PG's competitive settings.",
      buttons: [open("Install")],
    };
  const build = `OldUnreal ${f.tag}`;
  if (f.launching || f.running) {
    const label = f.launching ? "Launching…" : "Playing";
    return {
      title: f.launching ? "Launching…" : "Game running",
      line: build,
      buttons: [{ action: "play", label, primary: true, disabled: true }],
    };
  }
  if (f.unsure) return { title: "Can't tell if the game is running", line: build, buttons: [open("Open UT99")] };
  if (f.update) {
    const buttons = [open("Update")];
    if (!f.blocked) buttons.unshift({ action: "play", label: "Play", primary: false });
    return { title: "Update available", line: build, buttons };
  }
  if (f.blocked) return { title: "Setup required", line: build, buttons: [open("Finish setup")] };
  return { title: "Ready to play", line: build, buttons: [{ action: "play", label: "Play", primary: true }] };
}
