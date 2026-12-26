// The sidebar's UT4 group: the row that opens UT4's page, the pages that sit
// under it, and how the row is drawn. Kept apart from main.ts so the rules can be tested without a page.

// The pages listed under UT4 in the sidebar, in the order they are drawn.
// Settings is here too: apart from the theme and the top bar's game, what it
// holds is UT4's (UT99 and UT2004 keep their settings on their own tabs).
export const UT4_PAGES: readonly string[] = ["servers", "community", "stats", "wrapped", "editor", "addons", "settings"];

// UT4's own page, which the group's row opens.
export const UT4_HOME = "ut4";

// What a click on the group's row does while `view` is on screen: from
// anywhere else it opens UT4's page; on that page already, it opens or closes
// the list.
export function foldRowClick(view: string): "open-page" | "toggle" {
  return view === UT4_HOME ? "toggle" : "open-page";
}

// Where the player's own open/closed choice is kept (localStorage).
export const UT4_FOLD_KEY = "ncp-nav-ut4";

// Open unless the player closed it, so nobody loses a button after updating.
export function foldSavedOpen(saved: string | null): boolean {
  return saved !== "closed";
}

export function foldSavedValue(open: boolean): string {
  return open ? "open" : "closed";
}

export interface FoldDrawn {
  // The list under the row is shown.
  open: boolean;
  // The row itself is lit: the page on screen is one of its own, and its list
  // is closed, so nothing else in the sidebar says where the player is.
  lit: boolean;
}

// How the group looks after the player clicks its row (`wantOpen`) while
// `view` is on screen.
export function foldAfterToggle(wantOpen: boolean, view: string): FoldDrawn {
  return { open: wantOpen, lit: !wantOpen && UT4_PAGES.includes(view) };
}

// How the group looks after `view` is opened: one of the pages in its list
// opens the list, so a link from elsewhere (Home's "All UT4 servers") shows
// where it led. Any other page, UT4's own included, leaves the list as it was.
export function foldAfterView(wasOpen: boolean, view: string): FoldDrawn {
  return { open: wasOpen || UT4_PAGES.includes(view), lit: false };
}
