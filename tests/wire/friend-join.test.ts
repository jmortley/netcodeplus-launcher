import assert from "node:assert/strict";
import { test } from "node:test";
import { connectFriendMatch } from "../../src/friend-join.js";

test("unlocked friend match connects without prompting", async () => {
  const calls: string[][] = [];
  await connectFriendMatch(
    { address: "127.0.0.1", port: 7777, password_required: false },
    () => { throw new Error("unexpected password prompt"); },
    async (server, password) => { calls.push([server, password]); },
    () => true,
  );
  assert.deepEqual(calls, [["127.0.0.1:7777", ""]]);
});

test("locked friend match waits for password and does not connect if stale", async () => {
  const calls: string[][] = [];
  const prompts: Array<(password: string) => void> = [];
  let current = true;
  await connectFriendMatch(
    { address: "127.0.0.1", port: 7777, password_required: true },
    (connect) => { prompts.push(connect); },
    async (server, password) => { calls.push([server, password]); },
    () => current,
  );
  assert.deepEqual(calls, []);
  assert.equal(prompts.length, 1);
  prompts[0]("secret");
  assert.deepEqual(calls, [["127.0.0.1:7777", "secret"]]);
  current = false;
  prompts[0]("other");
  assert.equal(calls.length, 1);
});

test("stale friend match does not prompt or connect", async () => {
  await connectFriendMatch(
    { address: "127.0.0.1", port: 7777, password_required: true },
    () => { throw new Error("unexpected password prompt"); },
    async () => { throw new Error("unexpected connection"); },
    () => false,
  );
});
