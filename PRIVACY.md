# Privacy

The UT Community Launcher collects **no analytics and no telemetry**, has no
ads or trackers, and never phones home in the background. It only talks to the
network when a feature you used needs it (sign in, browse servers, view stats,
join a PUG, check for updates). Update checks happen when you open the launcher
and, in builds with the UT99 and UT2004 tabs (Windows), when you open one of them. This document spells out exactly what is stored
on your machine and what is sent where — the launcher is source-available, so
you can verify every claim here against the code.

## What stays on your machine

- **`state.json`** — a plain-text JSON file in your per-user app config folder
  (`%APPDATA%\org.netcodeplus.launcher\state.json`). It holds your preferences
  and non-secret identifiers: detected UT4 install path, launch profile /
  priority / CPU-affinity / window choice, your UT4 username + display name +
  account id, your linked ut4stats player id + name, your PUG launcher token,
  the installed NetcodePlus plugin version per install, and the update
  bookkeeping (manifest sequence floor, last launcher path/version), and the
  legacy Convergence voice preference. It is
  **local only** — never uploaded, never synced by the launcher.
- **Windows Credential Manager** — your UT4 **login refresh token** (the one
  secret) is stored here under the service name `netcodeplus-launcher`, kept out
  of `state.json` and out of any OneDrive-synced folder. Your **password is
  never stored** — it is used once to sign in and then discarded; each launch
  mints a short-lived, single-use exchange code for the game.
- **`servers-seen.json`** — a plain-text JSON file next to `state.json`. It
  holds the hubs this launcher has seen in the master server's list in the last
  7 days: each hub's address and port, its name, the trust level the master
  server gave it, and when it was last listed. The Servers tab uses it to offer
  hubs that are missing from the list, for example when the list cannot be
  loaded. It holds **no players**, no player counts and no passwords. It is
  **local only**, and deleting it is safe.
- **`ut99-state.json`** (only in builds with the UT99 tab) — a plain-text JSON
  file next to `state.json`. It holds what the UT99 tab remembers: the UT99
  install folder, the testing and 32-bit choices, the installed build, the
  checksum of the PG settings written at the first install, the UT99 update
  bookkeeping (manifest sequence floor), the mouse DPI you typed, whether
  the game starts at high priority, how many settings backups to keep, which
  settings backup the Undo line at the top of the tab is for, and which
  notes there you dismissed. It is **local only**.
- **`ut2004.json`** (only in builds with the UT2004 tab) — a plain-text JSON
  file next to `state.json`. It holds the UT2004 folder you chose, the testing
  and priority choices, the update bookkeeping (manifest sequence floor) and
  your TAMPro launcher token, if you linked one. It is **local only**.
- **UT2004 backups** (only in builds with the UT2004 tab) — before the launcher
  changes your UT2004 settings it copies `UT2004.ini` and `User.ini` into
  `ut2004-backups` next to `state.json` (the newest 20 are kept). They hold
  everything those files hold, saved passwords included. Game files a patch or
  map replaces are kept in `LauncherBackup` in your UT2004 folder. Nothing is
  uploaded. Settings you import are read on this computer only.
- **Settings from another UT99** (only in builds with the UT99 tab) — when
  you pick another UT99 folder, the launcher reads its settings files on this
  computer only and uploads nothing. That folder is only read. Your renderer
  file is recognised by its checksum, worked out on this computer, and the
  packs your settings need are copied from that folder. The only download is
  PG's public settings list.
- **Settings backups** (only in builds with the UT99 tab) — before the
  launcher changes your UT99 settings or swaps the game folder, and when you
  click Back up now, it copies your three UT99 settings files into your UT99
  install folder (`backups/<date>`), beside the game. They stay on this
  computer and are uploaded nowhere. They hold everything those files hold,
  saved passwords included. The launcher keeps as many as you set (20 unless
  you change it) and deletes older ones only when it makes a new one. Some
  changes make no backup: changing one setting in the tab, and work that
  touches only PG's own files or the game itself, not your three settings
  files. When you choose an action's "without a backup" button, no backup is
  made and none is deleted. Backups are never uploaded and never put in an
  export.
- **`ut99-pg-keys.json`** (only in builds with the UT99 tab) — a plain-text
  JSON file next to `state.json`. For the last few UT99 builds the launcher
  checked, it lists the names of the settings in PG's settings list, so it
  can tell which settings a build added when you switch builds. It holds
  setting names only: no values, nothing of yours. It is **local only** and
  never uploaded.
- **Export settings and Import from export (.zip)** (only in builds with the
  UT99 tab) — Export settings writes one .zip file to the place you choose
  in the save dialog, on this computer, and uploads nothing. It holds your
  UT99 settings files without saved passwords, the server admin name and
  e-mail, and lines whose value may carry a password (such as a key bind
  that logs in as admin), plus the crosshair and hit sound files they use.
  Other lines, such as comments and chat binds, are in it as they are: look
  through it before you pass it on. Import from export (.zip) unpacks a
  temporary copy of the file into the launcher's cache folder
  (`ut99-import-unpacked`), never into the game folder, and removes it when
  the list is closed, replaced by another one, or imported; one left behind
  is removed at the next start. The .zip itself is only read.
- **`ut99.log`** (only in builds with the UT99 tab) — a plain-text log next to
  `state.json`, with one older file `ut99.old.log`. It records what the UT99
  tab did and what failed: file names inside your UT99 install, download
  addresses, error texts, and the settings the tab changed. For a settings
  import it records counts, file names and the folders, never the values.
  It is **local only**: the launcher never uploads it. You send it yourself,
  if you want, when you report a problem. Values of passwords and tokens are
  masked.

- **Private season access** (only if you use it) — your season session, a token
  that lasts about an hour, is kept in the system's credential store (on Windows
  the Credential Manager) under the service name `netcodeplus-launcher`, apart from
  your UT4 login. The launcher never sees your Discord password. Next to
  `state.json` are `season-elim-s6-accepted.json` (the newest season release it has
  accepted), `season-elim-s6-install.json` (the folder you chose and what was checked
  there) and `season-elim-s6-prefs.json` (your renderer choice). Downloads are kept in
  `%LOCALAPPDATA%\org.netcodeplus.launcher\season-elim-s6`, the game in `UT4-Season6`
  in the folder you chose, and its settings, with backups of what an import replaced,
  in `%LOCALAPPDATA%\UT4-Season6`. Settings of your other UT4 are read on this
  computer only, and nothing of them is uploaded.

To clear local data: **Sign out** in the launcher (deletes the refresh token and
cached account info), **Sign out** under Private access (deletes the season
session), **unlink** your ut4stats profile / clear your PUG token in
the UI, and/or delete `state.json` (and `ut99-state.json`, `ut2004.json`,
`ut2004-backups` and the season files above).

## Optional Convergence add-on

**Who runs the voice server.** The voice ticket service and the voice relay
named in the offer are owned and maintained by Counter Rebel, for public games.
The launcher's maintainers do not run them and have no access to what they
receive. With voice on, your voice, your UT4 account name and ID, the server
you are playing on and your IP address go to that server. The Add-ons card and
the install prompt say the same.

The Add-ons page offers Convergence only when the verified signed launcher
manifest contains an offer. Installing it is optional: the package downloads
from the URL in that manifest, and the launcher backs up the replaced game DLLs
in the game folder. It checks that UT4 is closed and may run a short-lived
administrator helper for protected folders. Restore uses the saved backup and
signed installation evidence.

Launcher-managed voice is opt-in and activates only for an installed DLL whose
digest is named by the current verified signed manifest. The managed voice relay
host and port, like the ticket-service base URL, come from that signed
Convergence manifest entry and are passed to the game only for the managed
session. Before using the player's login session, the launcher sends an empty
HTTPS `POST /configuration` request to the Convergence ticket service whose base
URL is carried by the signed Convergence manifest entry. It requires the expected
Launcher OAuth client ID, relay-key provisioning, and a ticket lifetime of at
least one hour. A timeout, network failure, malformed response, different client,
missing relay key, or shorter lifetime disables managed voice and the game
launches normally.

After that check, the launcher refreshes the player's master-server session once,
mints a one-use enrollment exchange code, and sends that code over HTTPS to the
Convergence ticket service. The service redeems it with the UT4 master server
and learns the account ID. Enrollment finishes or times out before the launcher
mints a separate game exchange code, so the service never receives the game
code or the launcher's refresh token. Enrollment failure also disables managed
voice without blocking the game. The service and relay receive normal network
metadata such as the player's IP address. The service returns a ticket and
transport key; the launcher stores them together in a per-game file protected
by Windows DPAPI for the current user. Only that file's path, not its contents,
is passed to the game. A voice-only helper waits for game exit and removes the
file; if cleanup fails, the encrypted file can remain. Neither the helper nor
the game receives the launcher's refresh token. Tickets expire, including
during a game, and are not renewed by the launcher.

Installing the replacement Convergence DLL is separate from opting in to
launcher-managed enrollment. A previously configured DLL may read its existing
per-user configuration and DPAPI-protected ticket and transport-key files under
`%LOCALAPPDATA%\UT4VoiceRelay`, and may connect to its configured voice relay
independently when the game runs, including when the launcher preference is
off. The relay can receive voice audio and in-game identity/room information;
its address is determined by the DLL's configuration or environment. The
standalone client source defaults to `45.66.136.15:52020`, but its configured
relay may differ. Restore the original DLLs to stop using this replacement. The
launcher cannot guarantee a silent voice fallback while independently configured
DLLs remain installed.

## What the launcher connects to, and why

| Destination | When | What is sent |
|---|---|---|
| **GitHub releases** (`github.com`) | On startup, to check for updates | A plain `GET` of public, signed files (the update manifest + the NetcodePlus plugin download). |
| **Convergence package host** (URL in signed manifest) | Only when you choose to install the offered add-on | A `GET` of the signed package; the host receives normal connection metadata such as your IP address. |
| **Convergence ticket service** (HTTPS URL in the signed Convergence manifest; owned and maintained by Counter Rebel) | Only when managed voice is requested for an approved signed Convergence installation | First an empty configuration request; after it passes, a one-use UT4 enrollment exchange code and normal connection metadata. The service redeems the code with the master server and learns the account ID. |
| **PG's UT99 files** (`launcher.ut.banko.gg`) | Only in builds with the UT99 tab, and only for something you did in it. The signed UT99 manifest and its two signatures are fetched first each time. When you open the tab or click Check for updates: the manifest, PG's list of maps and files (to check yours), and PG's settings list for your build (to check your settings). When you click Install, Update or Clean reinstall: also the file list of the build being made (every file is checked against it before the game is changed), and PG's maps and files that are missing or differ. When you click Verify: the manifest and the file list of your build. When you click Repair: the same, and what it puts back (PG's maps and files, the Visual C++ runtime files next to the game). When you click Install runtime: the manifest. When you open Help: the help text. When you pick a folder or an export file to import settings from, or click Export settings: PG's settings list, unless the tab already has it. When you click a button under Restore PG settings: PG's settings for that file. Play, Aim trainer, Use PG's value, a renderer change, an import, Undo the import, and closing the game contact nothing: they use what the tab already has. Never on a timer, and never if you do not open the tab | Nothing about you — plain `GET`s of public files. Each file is checked against the signed manifest before use. |
| **UT99 game downloads** (`files.oldunreal.net`, `files2.oldunreal.net`, `files3.oldunreal.net`, `archive.org`, `github.com`) | Only when you click Install, Update, Clean reinstall or Repair in the UT99 tab, and only for a file not already kept in the install's `downloads` folder | Nothing about you — plain `GET`s of the game's CD image and OldUnreal's patch. The CD image must match a digest built into the launcher; the patch must match the signed UT99 manifest. |
| **Microsoft** (`download.visualstudio.microsoft.com`) | Only when you click Install runtime; during Install, Update or Clean reinstall when the 64-bit game needs the Visual C++ runtime and your PC does not have it; or during a Repair that has to make the game's files again while your PC lacks it, and only after you agree to it in Repair | Nothing about you — a plain `GET` of Microsoft's installer, which must match a digest built into the launcher. |
| **UT4 master server** (`master-ut4.timiimit.com`) | When you sign in, launch, open the Servers tab, load or refresh Friends, resolve player names, or join a friend's match | Your username + password **once** at sign-in (over TLS); authenticated operations use a rotating refresh token and access token. Friends requests send your account ID and request your friends and their account names; match presence is fetched anonymously. Joining also sends your account ID and the selected match ID to the master server. The server browser list is fetched anonymously. |
| **ut4stats.com** | When you view your stats (if linked), when you open Wrapped, or on startup for News and to check whether a yearly recap exists | Your public ut4stats player id when fetching your own stats; your UT4 account id (the same public id) when fetching your own yearly recap; nothing identifying for News or the community recap. |
| **Season access** (`ut4stats.com`) | Only if you click Sign in with Discord under Private access: then about every 5 seconds for up to 5 minutes, until you have finished in your browser. After that when you check for updates, download, install, verify, play or sign out there, and once on startup while a session is saved | The one-time code of that sign-in, then your season session (in a header, over HTTPS). You sign in on Discord's own page in your browser. ut4stats.com learns your Discord ID and username and whether you have the season's role in its Discord server, and keeps them with the times of your sign-ins and which game files you asked for, with your IP address. Your UT4 login is not sent. |
| **Season game storage** (Cloudflare R2, `*.r2.cloudflarestorage.com`) | Only when you click Install, Update, Repair or Resume download under Game files | Nothing about you — `GET`s of game files over links that ut4stats.com makes for you and that expire. Each file is checked against the signed season release. The storage sees your IP address. |
| **PUG bot** (`ut4stats.com`, launcher API) | Only if you've set a PUG launcher token — to join/leave/spectate and poll queue status (every few seconds while the token is set) | Your PUG launcher token (in a header, over HTTPS); the bot resolves your identity from it. |
| **UT2004 community servers** | Only in builds with the UT2004 tab: when you open the tab, every 20 seconds while it is open, and when you click Refresh | Nothing about you — the game's own "who is playing" question, sent straight to each server listed in the tab. The server sees your IP address, as with any server browser. |
| **UT2004 public server list** (`ut2004master.333networks.com`) | Only in builds with the UT2004 tab: when you open its Servers page, about once a minute while it is open, and when you click Refresh (at most once a minute). Up to 80 listed servers with players are then asked directly who is playing | Nothing about you — a plain `GET` of a public list, and the game's own "who is playing" question. Each server sees your IP address, as with any server browser. |
| **UT2004 downloads** (`github.com`, and `tampro.ut2k4.com` once a signed UT2004 manifest is published) | When you open the UT2004 tab (the manifest only), or click Install patch or Download in it | Nothing about you — plain `GET`s. Every download must match the checksum in the manifest. |
| **TAMPro** (`tampro.ut2k4.com`) | Only if you've linked a TAMPro token in the UT2004 tab — to join or leave a queue, ready up and check your queue (every 10 seconds while queued, else every 45 seconds or slower) | Your TAMPro token (in a header, over HTTPS); the bot knows your Discord account from it. |
| **Your browser** | When you click a Discord / "Get UT4" / release / source link, or a link in the UT99 help | The launcher just opens the URL in your default browser (HTTPS only); it sends nothing itself. |

That's the launcher's connection list; game DLLs are separate software and may
connect as described above. Download hosts receive standard network metadata,
including your IP address. One caveat for
UT99: its signed manifest names the addresses of its downloads. Today those are
the hosts above; a later signed manifest can name another HTTPS host.

## What it does not do

- No analytics, usage metrics, crash reporting, or telemetry.
- No advertising or third-party trackers.
- No background daemon or tray agent. The separately installed game add-on can
  run inside UT4 after the launcher closes. The managed voice launch path also
  starts a cleanup helper that may outlive the launcher until the game exits;
  it does not renew tickets. While the launcher is open the only
  recurring calls are PUG queue polling (only while you have a PUG token set)
  and, while the UT2004 tab is open, asking its servers who is playing.
- No selling, sharing, or aggregating of your data — there is no server that
  receives any of it beyond the community services listed above.

## Transport security

Network requests use TLS validated against **bundled root certificates**
(rustls + webpki) rather than the OS trust store, and downloaded update
artifacts are additionally verified against a signature in the signed manifest
before use (see [`README.md` → Security](README.md#security)).

## Beta + contact

This is a beta; this document describes current behavior and may change as
features land. Questions or concerns: see [`SECURITY.md`](SECURITY.md) for
anything security-sensitive, otherwise open an issue.
