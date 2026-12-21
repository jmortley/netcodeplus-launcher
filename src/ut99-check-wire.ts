// ---- UT99 tab: which settings check answer is shown ----------------------
//
// ut99-check.ts's order of answers, without the page so tests/wire can
// check it. Checks and "Use PG's value" writes run side by side and answer
// in any order. Each answer carries the revision taken right before the
// read it shows (a write's answer: after the write), so the answer read
// last is the one shown, whichever comes first.

// A check or write on its way: the installed tree it is about and the
// revision on screen when it began.
export interface Ticket {
  tree: number;
  shownAtStart: number;
}

export class CheckOrder {
  // Raised when the installed tree changes: answers begun before are about
  // other files.
  private tree = 0;
  // The revision of the answer on screen; 0 with none.
  private shown = 0;

  // A check or write begins.
  begin(): Ticket {
    return { tree: this.tree, shownAtStart: this.shown };
  }

  // The installed tree changed: nothing on screen, no answer begun before
  // is shown.
  reset(): void {
    this.tree++;
    this.shown = 0;
  }

  // Whether the answer of `t`, read at `revision`, is shown: it is about the
  // installed tree and not read before the one on screen. It then is the
  // one on screen.
  take(t: Ticket, revision: number): boolean {
    if (t.tree !== this.tree || revision < this.shown) return false;
    this.shown = revision;
    return true;
  }

  // Whether the failure of `t` is shown: it is about the installed tree and
  // no answer was shown since it began.
  fails(t: Ticket): boolean {
    return t.tree === this.tree && this.shown === t.shownAtStart;
  }
}
