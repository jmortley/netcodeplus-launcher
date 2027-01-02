// The Friends card on the UT4 page: row text, which rows offer Join, and the order.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  friendDetail,
  friendRowHtml,
  friendState,
  friendsCardHtml,
  friendsListHtml,
  sortFriends,
  type FriendMatchInfo,
  type LauncherFriend,
} from "../../src/friends-view.js";

const id = (n: number): string => n.toString(16).padStart(32, "0");

const game = (over: Partial<FriendMatchInfo> = {}): FriendMatchInfo => ({
  address: "127.0.0.1",
  port: 7777,
  allow_join_in_progress: true,
  open_public_players: 2,
  open_private_players: 0,
  trust_level: null,
  password_required: false,
  ...over,
});

const friend = (name: string, over: Partial<LauncherFriend> = {}): LauncherFriend => ({
  account_id: id(name.length),
  display_name: name,
  status: "accepted",
  direction: "outbound",
  match_info: null,
  ...over,
});

test("a friend's state follows the relationship first, then the match", () => {
  assert.equal(friendState(friend("a", { match_info: game() })), "joinable");
  assert.equal(friendState(friend("a", { match_info: game({ open_public_players: 0, open_private_players: 1 }) })), "joinable");
  assert.equal(friendState(friend("a", { match_info: game({ open_public_players: 0 }) })), "full");
  assert.equal(friendState(friend("a", { match_info: game({ allow_join_in_progress: false }) })), "closed");
  assert.equal(friendState(friend("a")), "idle");
  assert.equal(friendState(friend("a", { status: "pending", direction: "inbound" })), "incoming");
  // A pending friend never counts as in a match, whatever came with the record.
  assert.equal(friendState(friend("a", { status: "pending", match_info: game() })), "outgoing");
});

test("only a joinable friend gets a Join button, carrying that friend's account id", () => {
  const joinable = friendRowHtml(friend("Shock", { account_id: id(7), match_info: game() }), true);
  assert.equal(new RegExp(`data-friend-join="${id(7)}"`).test(joinable), true);
  for (const other of [
    friend("a", { match_info: game({ open_public_players: 0 }) }),
    friend("a", { match_info: game({ allow_join_in_progress: false }) }),
    friend("a"),
    friend("a", { status: "pending", match_info: game() }),
  ]) {
    assert.equal(!/data-friend-join/.test(friendRowHtml(other, true)), true);
  }
  assert.equal(/>Full</.test(friendRowHtml(friend("a", { match_info: game({ open_public_players: 0 }) }), true)), true);
});

test("the trust badge shows for levels 0 and 1 only", () => {
  const badge = (trust_level: number | null): boolean =>
    friendRowHtml(friend("a", { match_info: game({ trust_level }) }), true).includes("srv-badge");
  assert.deepEqual([0, 1, 2, null].map(badge), [true, true, false, false]);
  assert.equal(/Epic-trusted server/.test(friendRowHtml(friend("a", { match_info: game({ trust_level: 0 }) }), true)), true);
});

test("the text after the name says what the launcher knows", () => {
  assert.equal(friendDetail(friend("a", { match_info: game() }), true), "In a match");
  assert.equal(friendDetail(friend("a", { match_info: game({ password_required: true }) }), true), "In a private match");
  assert.equal(friendDetail(friend("a"), true), "Not in a public match");
  // The match lookup failed: do not claim the friend is not playing.
  assert.equal(friendDetail(friend("a"), false), "Match unknown");
  assert.equal(friendDetail(friend("a", { status: "pending", direction: "inbound" }), true), "Sent you a friend request");
  assert.equal(friendDetail(friend("a", { status: "pending" }), true), "Friend request sent");
});

test("joinable friends come first, requests last, by name within each group", () => {
  const order = sortFriends([
    friend("zed", { status: "pending" }),
    friend("Yan"),
    friend("bob", { match_info: game() }),
    friend("Xia", { match_info: game({ open_public_players: 0 }) }),
    friend("Al", { match_info: game() }),
    friend("ann", { status: "pending", direction: "inbound" }),
    friend("abe"),
  ]).map((f) => f.display_name);
  assert.deepEqual(order, ["Al", "bob", "Xia", "abe", "Yan", "ann", "zed"]);
});

test("names and errors are escaped", () => {
  const html = friendsListHtml({
    friends: [friend(`<img src=x onerror="1">`)],
    presence_error: `<b>down</b>`,
  });
  assert.equal(!/<img|<b>down/.test(html), true);
  assert.equal(/&lt;img src=x onerror=&quot;1&quot;&gt;/.test(html), true);
  assert.equal(/Could not check who is in a match: &lt;b&gt;down&lt;\/b&gt;/.test(html), true);
});

test("the server-reported note shows only when someone is shown in a match", () => {
  const note = /The launcher cannot verify it/;
  assert.equal(note.test(friendsListHtml({ friends: [friend("a", { match_info: game() })], presence_error: null })), true);
  assert.equal(!note.test(friendsListHtml({ friends: [friend("a")], presence_error: null })), true);
  assert.equal(/No friends on this account yet/.test(friendsListHtml({ friends: [], presence_error: null })), true);
});

test("the card before loading asks for nothing and has the ids the launcher wires", () => {
  const html = friendsCardHtml();
  for (const hook of ["ut4-friends-refresh", "ut4-friends-list", "ut4-friends-status"]) {
    assert.equal(new RegExp(`id="${hook}"`).test(html), true);
  }
  assert.equal(/>Load friends</.test(html), true);
  assert.equal(!/data-friend-join/.test(html), true);
});
