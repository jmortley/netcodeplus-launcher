import assert from "node:assert/strict";
import { test } from "node:test";

import { VOICE_UNAVAILABLE, finishVoiceWarning, tryVerifiedVoiceLaunch, warnIfVoiceUnavailable, windowActionForVoiceWarning } from "../../src/voice-fallback.js";

test("voice off does not show a warning", () => {
  let calls = 0;
  assert.equal(warnIfVoiceUnavailable(false, () => { calls++; }), null);
  assert.equal(calls, 0);
});

test("voice opt-in reports the blocker without waiting for the warning UI", () => {
  let shown = "";
  const warning = warnIfVoiceUnavailable(true, (text) => {
    shown = text;
    return new Promise<void>(() => {});
  });
  assert.equal(warning, VOICE_UNAVAILABLE);
  assert.equal(shown, VOICE_UNAVAILABLE);
  assert.equal(warning!.includes("without voice enrollment"), true);
  assert.equal(warning!.includes("launcher will stay open"), true);
});

test("a broken warning UI cannot prevent the normal launch path", async () => {
  assert.equal(warnIfVoiceUnavailable(true, () => { throw new Error("dialog failed"); }), VOICE_UNAVAILABLE);
  assert.equal(warnIfVoiceUnavailable(true, async () => { throw new Error("dialog failed"); }), VOICE_UNAVAILABLE);
  await Promise.resolve();
});

test("fallback keeps its warning visible without changing voice-off window behavior", () => {
  for (const action of ["close", "minimize", "none"]) {
    assert.equal(windowActionForVoiceWarning(action, null), action);
    assert.equal(windowActionForVoiceWarning(action, VOICE_UNAVAILABLE), "none");
  }
});

test("voice off and unsupported builds never invoke isolated launch", async () => {
  let probes = 0;
  let launches = 0;
  const probe = async () => { probes++; return false; };
  const launch = async () => { launches++; return "launched"; };
  assert.equal(await tryVerifiedVoiceLaunch(false, true, probe, launch), null);
  assert.equal(await tryVerifiedVoiceLaunch(true, false, probe, launch), null);
  assert.equal(probes, 0);
  assert.equal(await tryVerifiedVoiceLaunch(true, true, probe, launch), null);
  assert.equal(probes, 1);
  assert.equal(launches, 0);
});

test("verified opt-in launches once and propagates disabled fallback warning", async () => {
  let launches = 0;
  const result = await tryVerifiedVoiceLaunch(true, true, async () => true, async () => {
    launches++;
    return { warning: "voice disabled" };
  });
  assert.deepEqual(result, { warning: "voice disabled" });
  assert.equal(launches, 1);
});

test("only an explicitly pre-spawn unsupported error permits normal fallback", async () => {
  assert.equal(await tryVerifiedVoiceLaunch(true, true, async () => { throw Error("offline"); }, async () => "unexpected"), null);
  assert.equal(await tryVerifiedVoiceLaunch(true, true, async () => true, async () => { throw "VOICE_UNSUPPORTED: not signed"; }), null);
  let caught = "";
  try {
    await tryVerifiedVoiceLaunch(true, true, async () => true, async () => { throw Error("spawn outcome unknown"); });
  } catch (error) {
    caught = String(error);
  }
  assert.equal(caught.includes("spawn outcome unknown"), true);
});

test("post-launch warning completes before window action and never retries spawn", async () => {
  const events: string[] = [];
  let launches = 0;
  const result = await tryVerifiedVoiceLaunch(true, true, async () => true, async () => {
    launches++;
    return { warning: "session file protection or creation failed" };
  });
  await finishVoiceWarning(result!.warning, async (text) => {
    events.push(text);
  }, async () => { events.push("close"); });
  assert.deepEqual(events, ["session file protection or creation failed", "close"]);
  assert.equal(launches, 1);
});

test("broken warning or close UI cannot trigger another launch", async () => {
  let finished = 0;
  await finishVoiceWarning("warning", async () => { throw Error("dialog"); }, async () => { finished++; throw Error("window"); });
  assert.equal(finished, 1);
});
