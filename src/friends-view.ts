// The Friends card on the UT4 page: what each row says, which rows offer Join,
// and the order the rows come in. Pure functions, so the wire tests can run them.

export interface FriendMatchInfo {
  address: string;
  port: number;
  allow_join_in_progress: boolean;
  open_public_players: number;
  open_private_players: number;
  trust_level: number | null;
  password_required?: boolean;
}

export interface LauncherFriend {
  account_id: string;
  display_name: string;
  status: "accepted" | "pending";
  direction: "inbound" | "outbound";
  match_info: FriendMatchInfo | null;
}

export interface FriendsListResult {
  friends: LauncherFriend[];
  presence_error: string | null;
}

/** Where a friend stands, which decides the row's text and its place in the list. */
export type FriendState = "joinable" | "full" | "closed" | "idle" | "incoming" | "outgoing";

const ORDER: FriendState[] = ["joinable", "full", "closed", "idle", "incoming", "outgoing"];

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

export function friendState(friend: LauncherFriend): FriendState {
  if (friend.status !== "accepted") return friend.direction === "inbound" ? "incoming" : "outgoing";
  const game = friend.match_info;
  if (!game) return "idle";
  if (!game.allow_join_in_progress) return "closed";
  return game.open_public_players > 0 || game.open_private_players > 0 ? "joinable" : "full";
}

/** Friends you can join first, then the rest in a match, then everyone else; by name within each. */
export function sortFriends(friends: LauncherFriend[]): LauncherFriend[] {
  return [...friends].sort(
    (a, b) =>
      ORDER.indexOf(friendState(a)) - ORDER.indexOf(friendState(b)) ||
      a.display_name.localeCompare(b.display_name, undefined, { sensitivity: "base" }),
  );
}

/** The dim text after the name. `presenceKnown` is false when the match lookup failed. */
export function friendDetail(friend: LauncherFriend, presenceKnown: boolean): string {
  switch (friendState(friend)) {
    case "incoming":
      return "Sent you a friend request";
    case "outgoing":
      return "Friend request sent";
    case "idle":
      return presenceKnown ? "Not in a public match" : "Match unknown";
    default:
      return friend.match_info?.password_required ? "In a private match" : "In a match";
  }
}

function trustBadge(game: FriendMatchInfo): string {
  const trust = game.trust_level === 0 ? "Epic-trusted" : game.trust_level === 1 ? "Trusted" : null;
  return trust ? `<span class="srv-badge" title="${trust} server">XP</span>` : "";
}

export function friendRowHtml(friend: LauncherFriend, presenceKnown: boolean): string {
  const state = friendState(friend);
  const game = friend.match_info;
  let side = "";
  if (state === "joinable" && game) {
    side = `${trustBadge(game)}<button type="button" class="btn btn-sm pug-connect" data-friend-join="${escape(friend.account_id)}">▶ Join</button>`;
  } else if (state === "full") {
    side = `<span class="pop">Full</span>`;
  } else if (state === "closed") {
    side = `<span class="pop">Not open to join</span>`;
  }
  return `<div class="drow"><span class="grow"><b>${escape(friend.display_name)}</b><span class="map"> · ${friendDetail(friend, presenceKnown)}</span></span>${side}</div>`;
}

/** Everything inside the card under its heading, for a loaded list. */
export function friendsListHtml(result: FriendsListResult): string {
  const presenceKnown = !result.presence_error;
  const friends = sortFriends(result.friends);
  const rows = friends.map((friend) => friendRowHtml(friend, presenceKnown)).join("");
  const inMatch = friends.some((friend) => friend.status === "accepted" && friend.match_info);
  return [
    rows || `<p class="src">No friends on this account yet.</p>`,
    result.presence_error
      ? `<p class="warn friends-note">Could not check who is in a match: ${escape(result.presence_error)}</p>`
      : "",
    inMatch
      ? `<p class="src friends-note">Who is in a match comes from the game servers. The launcher cannot verify it.</p>`
      : "",
  ].join("");
}

/** The card before anything is loaded. Nothing is requested until the button is clicked. */
export function friendsCardHtml(): string {
  return `<div class="dash-card dash-friends">
    <h3><span class="grow">Friends</span><button id="ut4-friends-refresh" type="button" class="card-link">Load friends</button></h3>
    <div id="ut4-friends-list" aria-live="polite"><p class="src">See which friends are in a match and join them. Nothing is requested until you load the list.</p></div>
    <div id="ut4-friends-status" class="friends-status" aria-live="polite"></div>
  </div>`;
}
