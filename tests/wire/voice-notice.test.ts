// The voice add-on's server notice: it names the owner, in the card and in the prompt.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  VOICE_SERVER_OWNER,
  VOICE_SOURCE_LINK_ID,
  VOICE_SOURCE_URL,
  voiceServerNoticeHtml,
  voiceServerNoticeText,
  voiceSourceLineHtml,
} from "../../src/voice-notice.js";

const SENT = "your voice, your UT4 account name and ID, the server you are playing on and your IP address";

test("the owner is named once, in one place", () => {
  assert.equal(VOICE_SERVER_OWNER, "Counter Rebel");
});

test("the card line names who owns and maintains the voice server", () => {
  const html = voiceServerNoticeHtml();
  assert.equal(html.includes("Counter Rebel owns and maintains it, for public games."), true);
  assert.equal(html.includes("The launcher's maintainers do not run it."), true);
});

test("the install prompt says the same, as plain text", () => {
  const text = voiceServerNoticeText();
  assert.equal(text.includes("owned and maintained by Counter Rebel, for public games"), true);
  assert.equal(/[<>]/.test(text), false);
});

test("the source link is an https address of the add-on's repository", () => {
  // `open_external` refuses anything that is not https.
  assert.equal(VOICE_SOURCE_URL, "https://github.com/CounterRebel/voicebypass-Communiy");
});

test("the source line carries the button the card wires", () => {
  const html = voiceSourceLineHtml();
  assert.equal(html.includes(`<button id="${VOICE_SOURCE_LINK_ID}" type="button" class="link-btn">Convergence on GitHub</button>`), true);
  // The address is opened by the click handler, never put in the markup.
  assert.equal(html.includes("https://"), false);
});

test("both say what reaches that server", () => {
  for (const notice of [voiceServerNoticeHtml(), voiceServerNoticeText()]) {
    assert.equal(notice.includes(`With voice on, ${SENT} go to that server.`), true);
  }
});
