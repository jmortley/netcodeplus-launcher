// Who runs the voice server, said in plain words wherever the launcher offers
// the Convergence voice add-on: the Add-ons card (before and after install)
// and the install prompt. Kept in one place so the three cannot drift apart.

/** The person who owns and maintains the voice server. Not the launcher's maintainers. */
export const VOICE_SERVER_OWNER = "Counter Rebel";

/** What reaches that server once a player turns voice on. */
const SENT = "your voice, your UT4 account name and ID, the server you are playing on and your IP address";

/** The notice as a line of the Add-ons card. */
export function voiceServerNoticeHtml(): string {
  return `<div class="voice-server-notice"><strong>Who runs the voice server:</strong> ${VOICE_SERVER_OWNER} owns and maintains it, for public games. The launcher's maintainers do not run it. With voice on, ${SENT} go to that server.</div>`;
}

/** The add-on's public source: the repository the offered package is built from. */
export const VOICE_SOURCE_URL = "https://github.com/CounterRebel/voicebypass-Communiy";

/** The id of the source link, for the card to wire its click. */
export const VOICE_SOURCE_LINK_ID = "convergence-source";

/** A card line linking the add-on's source. A button, like the card's other links. */
export function voiceSourceLineHtml(): string {
  return `<div class="src">Source code: <button id="${VOICE_SOURCE_LINK_ID}" type="button" class="link-btn">Convergence on GitHub</button> (by ${VOICE_SERVER_OWNER}, Apache-2.0). The package offered here is built from that source by the launcher's maintainers.</div>`;
}

/** The same notice as a sentence of the install prompt (plain text, no markup). */
export function voiceServerNoticeText(): string {
  return `The voice server is owned and maintained by ${VOICE_SERVER_OWNER}, for public games, not by the launcher's maintainers. With voice on, ${SENT} go to that server.`;
}
