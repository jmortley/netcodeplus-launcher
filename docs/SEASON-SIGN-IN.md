# Private season sign-in

A **Private access** section under the UT4 account lets an invited player sign
in with Discord through ut4stats. It shows who the server says the player is and
until when, and unlocks the private game
([SEASON-DOWNLOADS.md](SEASON-DOWNLOADS.md)). It is not connected to the UT4 login
or to Discord Rich Presence. The game that is installed there doesn't get the
session, only the name that is suggested for the player in it.

It is not in any release. The `season` feature and the `season` Vite mode put
it into a build; without them neither the program nor the page contains it.
That is about what ships, not about who may enter: **the server decides that**,
at every sign-in and at every start with a saved session. Anyone can build this.

## Build and run

From the repository root, on Windows:

```powershell
npm ci
npm run tauri build -- --no-bundle --config src-tauri/tauri.season.conf.json
.\target\release\netcodeplus-launcher.exe
```

For development, with reloading:

```powershell
npm run tauri dev -- --config src-tauri/tauri.season.conf.json
```

`npm run tauri build -- --no-bundle` gives the normal launcher.

The test build is the same app as the installed one, so:

- Close the installed launcher first (also in the tray). Otherwise the test
  build only brings that one to the front.
- It uses the same settings, UT4 sign-in and game folders.
- `ncp://` links open whichever launcher ran last. Start the installed one once
  after testing to give them back.
- If it offers a launcher update, decline: that would replace the test build
  with a normal one.

## How it works

| Step | Request | Answer that counts |
|---|---|---|
| Start | `POST /api/season/start/` | `200` with the exact sign-in page, a code and a device code |
| Browser | the fixed page `/api/season/link/`, opened without the code | the player types the code there, then signs in with Discord |
| Wait | `POST /api/season/poll/` every 5 seconds or slower | `202` wait, `200` a session, `401` expired, `403` with `access_denied` ended, `404` closed |
| Verify | `GET /api/test_channel/elim-s6/whoami/` | `200` with this channel, a name and an expiry in the future. A name for the game is optional |
| Save | the OS credential store | only after the verification |
| Sign out | `POST /api/season/logout/` | `204` |

The code is in `src-tauri/src/season/`: `wire.rs` has the addresses and reads the
answers, `flow.rs` the states, `mod.rs` the real network, clock, browser and
credential store. The page side is `src/season-view.ts` (text) and `src/season.ts`
(clicks and countdowns). The HTTPS-only client is `crates/net/src/strict.rs`.

Rules worth knowing before changing it:

- **One number per attempt.** Every sign-in, check and sign-out gets the next
  number, and a step may only change the state while its number is the latest.
  A late answer after a cancel or a sign-out changes nothing; a session in it is
  revoked.
- **Two async locks.** `store` keeps credential-store work in order, so cleaning
  up after a cancelled attempt cannot remove a newer session. `polling` keeps two
  attempts from polling at once.
- **The page sees no secret.** The device code stays in memory. The session is in
  memory and in the credential store (service `netcodeplus-launcher`, entry
  `elim-s6-channel-token`; the UT4 login has its own entry). The page gets the code
  the player types, the state, and after verification the season's title, the
  roster name, the UT4 name if there is one, and the end time. The
  `season-changed` event is empty.
- **Two names.** `name` is the organizers' label on the roster and only shown.
  `player_name` is the nickname ut4stats suggests for the game, made by it from the
  player's Discord username. It is used as it came, if all of it is 2 to 16 of `a-z`,
  `0-9`, `_` and `.`, without `..`, and not `player`. Missing, `null` or anything
  else means no suggestion. That changes nothing about the sign-in, and no other
  name takes its place: not the roster label, not `discord_username`, which isn't
  read, and not an earlier answer. It belongs to the verified session in memory, is
  never saved, and every new verification replaces or clears it. How the game gets
  it is in [SEASON-DOWNLOADS.md](SEASON-DOWNLOADS.md#playing).
- **`403` has two meanings.** The site's rate limiter answers with a plain `403`
  page. Only a `403` with `{"error":"access_denied"}` ends an attempt, and it can
  also be a cancelled sign-in or a Discord problem, so the text does not say that
  the player was rejected.
- **What removes a saved session:** `401` from the verification, the end of its
  time, or signing out. Being offline, a rate limit, a `404`, a server error or a
  malformed answer keep it, locked, with a **Check again** button.
- **Switching accounts.** If a session could not be verified, use **Check again**
  or **Sign out** before starting a new pairing. The launcher has one season
  credential slot. This keeps one player's failed check from clearing another
  player's saved session. Sign-out is available during a saved-session check.
- **Sign-out clears this PC first,** then tells the server, and says which of the
  two did not work. If cancellation races with saving, a warning remains when
  the local credential could not be removed and the server did not confirm logout.
- **Check status** reconnects the page to the launcher after a failed command
  or listener. It reads the current state without repeating the player's action.
- **Time.** A pairing code lasts 5 minutes. Season 6 sessions expire one hour
  after pairing begins, including time spent in the browser. The launcher uses
  the server's expiry. Its separate 8-hour local limit protects against a PC
  clock change and cannot extend the server session.

## Tests

```powershell
cargo test --workspace --all-features --no-fail-fast
npm run test:wire
```

`src-tauri/src/season/tests.rs` runs the real state code against a scripted
server, clock, browser and credential store. `tests/wire/season-views.json` holds
the views the page is tested with; the Rust test `the_views_the_page_is_tested_with_are_the_real_ones`
fails when they no longer match, and rewrites them with `NCP_WIRE_WRITE=1`.
Nothing in either contacts a server or the real credential store.

## Checklist for a live test (Windows)

For a session an organizer opens and closes. Do not write down codes, sessions or
browser addresses with a `?` in them.

**Closed channel**

1. Start the test build with no saved session. *Private access* shows, with no
   season name. Nothing is sent to ut4stats.com before the button is pressed.
2. **Sign in with Discord**: it says private access isn't open. No browser opens.

**Open channel, approved player**

3. Sign out of UT4 first: the section still works. Sign in again: the UT4 name and
   *Private access* do not affect each other.
4. **Sign in with Discord**: the browser opens `https://ut4stats.com/api/season/link/`
   with nothing after it. The code and a countdown show.
5. Change tabs in the launcher and come back: same code, countdown still running.
   **Open browser again** opens the same page and keeps the code.
6. Enter the code and approve in Discord. Within about 5 seconds the launcher shows
   *Elimination Season 6*, the roster name, the UT4 name and the end time. With an
   older ut4stats there is no line about a UT4 name, and the rest is the same.
7. Windows Credential Manager → Windows Credentials has an entry with
   `elim-s6-channel-token` next to the UT4 one (`ut4-refresh-token`).
8. Restart the launcher: *Checking your access…*, then signed in, without a browser.
9. Disconnect the network and restart: locked, "can't be reached", **Check again**.
   Reconnect and press it: signed in.
10. **Sign out**: locked at once, the entry is gone, the UT4 login is untouched, and
    a restart stays signed out.

**Things that go wrong**

11. Start, then **Cancel**, then finish in the browser anyway: stays signed out.
12. Cancel on Discord's page: "wasn't completed", with no claim about the roster.
13. An account that isn't approved: the same text as 12.
14. Wait 5 minutes without entering the code: expired, and no new attempt by itself.
15. Sign out while offline: signed out here, and it says that the server didn't
    confirm. **Try signing out again** after reconnecting clears the message.
16. Organizer revokes the player, then restart: "no longer valid", entry gone.
17. Organizer closes the channel, then restart: locked, nothing about the season.
18. Put the PC to sleep until after the session ended, then wake it: no season name
    is visible.
19. Discord Rich Presence works as before, on and off, signed in and out.
20. Start the installed launcher again: no *Private access* section.
