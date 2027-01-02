# The private season's game

Once ut4stats has confirmed a player ([SEASON-SIGN-IN.md](SEASON-SIGN-IN.md)), a
**Game files** section under *Private access* can check what is published,
download the game for this PC, install it, start it, and later update or repair
it. Downloads can be paused and go on after a restart. On Windows the player picks
what it draws with. Settings of UT4 4.15 can be imported.

It has its own folders for downloads, games and settings. The installed UT4, its
plugins, settings and sign-in are never touched. Like the sign-in, it exists only
in builds with the `season` feature and the `season` Vite mode.

The private build uses the launcher's existing public keys in
`src-tauri/src/trust_root.rs`. Sign-in still requires approval through ut4stats.
Installations also require a signed season release and its private R2 objects.

ut4stats already serves all three files of a release, `manifest.json.slhdsa`
included.

There is no switch, build or setting that accepts one signature or an unsigned
release.

## A release

`manifest.json`, at most 4 MiB, in one of three versions. Version 2 has a game for
each system and can be installed. Version 3 is the same and a few small files on top,
so that nobody downloads the game again for those. Version 1 is a list of loose files,
which are only downloaded: nothing in it says how to install them, and the launcher
doesn't guess. A launcher that meets a higher version asks for an update.

### Version 2: a game for each system

The sample, shortened. All of it is `crates/manifest/tests/fixtures/season-v2.json`,
and a test keeps it valid:

```json
{
  "purpose": "ut4-season-client",
  "channel": "elim-s6",
  "schema_version": 2,
  "sequence": 2,
  "build_id": "s6-2027.01.11-1",
  "compatibility": 600,
  "map_set": "s6-maps-1",
  "generated_at": "2027-01-11T18:00:00Z",
  "expires_at": "2027-04-30T00:00:00Z",
  "min_launcher_version": "2.0.1",
  "profile_version": 329,
  "targets": {
    "windows-x86_64": {
      "archive_format": "zip",
      "sha256": "3b1f6a0c5d2e4f7089a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f607",
      "size_bytes": 5900004096,
      "unpacked_size_bytes": 6692044800,
      "files": [
        {
          "path": "Play Season 6.cmd",
          "content_sha256": "1111111111111111111111111111111111111111111111111111111111111111",
          "unpacked_bytes": 4096
        }
      ]
    },
    "linux-x86_64": { "archive_format": "tar" }
  }
}
```

The fields above `profile_version` are those of version 1, below.

| Field | Rule |
|---|---|
| `profile_version` | 1 to 999999. The game's settings are in a folder with this number, each number gets its own copy of player preferences |
| `targets` | `windows-x86_64`, `linux-x86_64` or both, nothing else. A PC whose system is missing is told so and downloads nothing |
| `archive_format` | `zip` for Windows, `tar` (not compressed) for Linux |
| `sha256`, `size_bytes` | of the archive as a file. **Only an archive has these two names.** ut4stats allows the download of whatever has both |
| `files` | every file in the archive and no other. Folders are not listed |
| `path` | without the package's own folder, by the rules of version 1. At most 240 characters, and the whole path on the player's drive has to stay under Windows' limit |
| `content_sha256`, `unpacked_bytes` | of the file as it will be on the drive |
| `unpacked_size_bytes` | the sum of all `unpacked_bytes` |

It is refused if a file the game can't do without is missing (the game itself, its
two PAKs, on Linux also `Play.sh` and the browser's helper), or if it has a PAK of
the game's that isn't one of the two. Those names, the package's folder and how the
game is started are in the launcher (`Target` in `crates/manifest/src/season.rs`,
`crates/host/src/season/play.rs`), not in the release: a release can't bring a
command, an argument or an address.

**Making the list.** From the final archives, after the last change to them:

```powershell
python tools/season-inventory.py --windows UT4-Season6.zip --linux UT4-Season6-Linux.tar > targets.json
```

It reads the archives from start to end, unpacks nothing, takes the package's folder
off the paths, and stops at what the launcher would refuse. Copy its `targets` into
the release. When only one system's game changed, leave the other one's part as it
was, down to the archive: then its players have nothing to download.

What the archives may be:

- One folder at the top, `UT4-Season6/` or `UT4-Season6-Linux/`, with everything in it.
- Plain files. Folders of their own are fine; links, devices, sparse files, passwords
  and anything before or behind the archive are not.
- ZIP: stored or deflated, with ZIP64 where it is needed. TAR: ustar or PAX. Of the PAX
  records only names, sizes, times and owners.
- Permissions, times and owners are ignored. The launcher marks the three Linux
  programs itself.

### Version 3: small files for a game that is there

Everything version 2 has, unchanged from the release whose archives these are, and a
`patch`. All of the sample is `crates/manifest/tests/fixtures/season-v3.json`:

```json
{
  "schema_version": 3,
  "sequence": 3,
  "build_id": "s6-2027.01.12-1",
  "min_launcher_version": "2.2.0",
  "patch": {
    "id": "s6-addons-1",
    "base": {
      "build_id": "s6-2027.01.11-1",
      "sequence": 2,
      "manifest_sha256": "d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4"
    },
    "profile_migration": "force-models-329-v1",
    "targets": {
      "windows-x86_64": [
        {
          "path": "UnrealTournament/Content/Paks/FrameCap427-WindowsNoEditor.pak",
          "sha256": "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
          "size_bytes": 14284
        }
      ]
    }
  }
}
```

| Field | Rule |
|---|---|
| `min_launcher_version` | the first launcher that knows version 3, or later |
| `id` | for people, by the rules of `build_id` |
| `base` | the release the archives are from: its name, its `sequence` (lower than this one) and the SHA-256 of its exact bytes |
| `profile_migration` | the name of one change to the player's settings that is in the launcher. There is one |
| `targets` | the same systems as the release's, each with exactly the two files below, `sha256` and `size_bytes` as in version 1, each at most 16 MiB |

`FrameCap427` and `MutNoESP427`, for each system its own. The two places are in the
launcher (`Target::addons`), like those of the game's own PAKs. So a patch can't bring a
third file, another place, a command, an address or a setting. The archives stay as they
are and are never expected to have these files. The game a player gets is the list of the
archive and the two files together.

To go back, publish a release of version 2 with the old contents and a **higher**
`sequence`. Launchers refuse the old one itself. It costs players no download.

### Version 1: loose files

The sample is `crates/manifest/tests/fixtures/season-v1.json`:

```json
{
  "purpose": "ut4-season-client",
  "channel": "elim-s6",
  "schema_version": 1,
  "sequence": 1,
  "build_id": "s6-2027.01.04-1",
  "compatibility": 600,
  "map_set": "s6-maps-1",
  "generated_at": "2027-01-04T18:00:00Z",
  "expires_at": "2027-04-30T00:00:00Z",
  "min_launcher_version": "2.0.1",
  "files": [
    {
      "path": "UnrealTournament/Content/Paks/season.pak",
      "sha256": "d14a028c2a3a2bc9476102bb288234c415a2b01f828ea62ac5b3e42f5a6b7c8d",
      "size_bytes": 157286400
    }
  ]
}
```

Every field is needed and no other is allowed.

| Field | Rule |
|---|---|
| `purpose`, `channel` | exactly as above |
| `schema_version` | `1` |
| `sequence` | from 1, higher with **every** publish, also when going back to older files |
| `build_id`, `map_set` | for people. Letters, digits, `.`, `_`, `-`, at most 64, starting with a letter or digit |
| `compatibility` | a number the client and its servers share. Nothing reads it yet |
| `generated_at`, `expires_at` | with a time zone. From `expires_at` on nobody can download or finish it |
| `min_launcher_version` | `x.y.z` |
| `files` | at least one. All of them together at most 1 TiB |
| `path` | from the game's folder, with `/`. At most 240 printable ASCII characters; nothing Windows treats specially (`..`, `:`, device names, a dot or space at the end, `NAME~1`); no two that differ only in capitals |
| `sha256` | 64 **lowercase** hex digits of the whole file |
| `size_bytes` | its length. The same digest always has the same length |

### Signing

Use the normal launcher signing process with the existing Ed25519 key and
one of the launcher's trusted SLH-DSA-SHA2-256s keys. Keep private keys on
the signing machine. The same keys authorize both kinds of release, so any
key rotation or recovery plan needs to cover both.

Sign the Season 6 `manifest.json` in its own release directory. Check the
signed `purpose` is `ut4-season-client`, the `channel` is `elim-s6`, and the
sequence advances from the last season release. The normal update manifest
and its sequence stay separate. Keep the bytes identical through publication,
including line endings.

| File | Required signature |
|---|---|
| `manifest.json.minisig` | Prehashed minisign Ed25519 |
| `manifest.json.slhdsa` | `tools/manifest-slhdsa.mjs` with context `ncp-launcher-manifest-v1` |

Verify both signatures against those same manifest bytes with the usual
launcher verification tools before publishing. Only the season manifest
and its two signatures belong at the season endpoints on ut4stats.

### Publishing

1. Upload each new object to `ut4-elim-s6/objects/<first two digits>/<sha256>`.
   Never change or remove one a release still lists.
2. Replace the three files on ut4stats, as close together as possible. A launcher
   that asks in between sees signatures that don't fit, refuses them, and is right
   the next time it asks.

The server gives a session 1,200 links an hour and the launcher asks for one per
new object, at most 1,100 an hour and 100 a minute. For a game that is one link and one
for each of its small files, and one more whenever a download goes on after the link has
run out.

## How it works

| Step | Request | Answer that counts |
|---|---|---|
| Who | `GET /api/test_channel/elim-s6/whoami/` | as for the sign-in |
| What | `GET /api/test_channel/elim-s6/manifest.json`, then the same with `.minisig` and `.slhdsa` | `200`. `404` is "nothing published", or "a signature is missing" |
| Link | `POST /api/season/download/<sha256>/`, empty, right before the file is fetched | `200` with `url`, `sha256`, `size_bytes`, `expires_in` (1 to 3600); digest and size as signed |
| File | `GET` that link, with `Range: bytes=N-` to go on | `200` all of it, or `206` with exactly the rest |

*Who* and *What* are asked by every check, before every download, when all of it is
here, before a new installation counts, before a repair, and before every start of
the game. Without an answer none of them happens. Nothing ends a game that runs.

- `crates/manifest/src/season.rs`: the format, both signatures, older releases.
- `crates/net/src/ranged.rs`: the request to the storage, and which answers may be
  used from which byte.
- `crates/host/src/vault.rs`: the download folder.
- `crates/host/src/season/`: `platform.rs` which system this is and its places,
  `site.rs` the folder of the installations, `unpack.rs` from an archive to files and
  whether they are right, `patch.rs` small files for an installation that is there,
  `roster.rs` the list of characters, `play.rs` the start. `import.rs` takes settings over from
  UT4 4.15: what would change, the copies, writing it. `profile.rs` is the format of
  the player profiles and `merge.rs` which of their values go over.
- `src-tauri/src/season/download/`: `wire.rs` the addresses and answers, `state.rs`
  what is known and who may change it, `job.rs` the download, `install.rs` everything
  after it, `settings.rs` the renderer and the import, `mod.rs` the real network, the
  system's folder picker and the commands.
- `src/season-download-view.ts` and `src/season-settings-view.ts` (text) and
  `src/season-download.ts` (clicks).

Rules worth knowing before changing it:

- **A job holds two numbers,** its own and the session's. Every change of state asks
  for both under the lock (`step`), every wait ends when one is gone (`stopped`), and
  the next job waits until the last one has put its file down. So a late answer, a
  second click, a sign-out, another account or the end of the session can't finish
  or restart anything.
- **A link is a password.** It is checked to be exactly the object's place on the one
  storage host, kept in memory for one file, sent as it came, and hidden from
  `Debug`. The storage never gets the session, and the client for it has no cookies,
  referrer or redirects. No error names an address, and nothing in `season/` logs.
- **`401` from ut4stats ends the session** it belongs to, through the sign-in's own
  clean-up. A refusal by the storage only costs the link. A plain `403` from ut4stats
  is its rate limiter.
- **Waiting.** After a problem: 1, 2, 4 and 8 seconds, or what `Retry-After` says, or a
  minute after a rate limit without one. Five problems in a row end the job; getting 8 MiB
  further than ever before, or finishing a file, starts the count again. If the server
  asks for more than two minutes the job ends and the buttons wait.
- **Unfinished files are only ever added to at their end,** with the bytes the server
  said they are. An answer that doesn't fit, `416`, or a wrong digest starts that file
  from nothing, once. The second time the job ends.
- **Every file is hashed every time,** also one that has been here since the last
  release. Names and lengths only make the estimate before a download.
- **Files come one at a time.**
- **Older releases are refused** by the highest `sequence` accepted so far and the digest
  of that manifest, also after a sign-out or a restart. If that note can't be read,
  nothing is accepted; it is not guessed.

## Installing

**Install** is one click for all of it:

1. *Download*, unless the archive is here already. Then the archive is hashed: *Download
   verified*.
2. *Unpacking* into a new folder beside the installation, if there is one. All entries
   are compared with the signed list before the first file is made, then every file is
   hashed while it is written.
3. *Reading back* every file from the drive.
4. *Who* and *What* once more. If the same release is still published and hasn't
   expired, `active.json` is replaced: from that moment on the new one is *Installed*.
5. The installation before, and the archive it came from, are removed.

Until step 4 the old installation is whole and is the one that counts. After a
problem, **Cancel**, a sign-out, a crash or a power cut the new folder is removed, now or
the next time the launcher works there, and the verified archive stays for the next try.

- **The place.** `%LOCALAPPDATA%\Programs` or `~/Games`, or the folder a player picks in
  the system's own window. The page can't name one. In it the launcher makes
  `UT4-Season6` and never uses one that is there and isn't its own. Refused are folders
  of another UT4, the launcher's own data and the game's settings, network folders on
  Windows, drives on which nothing can be started, and paths that get too long. A link is
  followed when the folder is picked; if a folder on the way becomes one later, that is
  refused. Once something is installed the place stays.
- **Room.** The game, 4 KiB for every file and 64 MiB on its drive, and what is still to
  be downloaded and 64 MiB on the drive with the downloads; together if that is the same
  one. An update needs that much *besides* the installation there is.
- **What is removed.** Only what is in the signed list of that installation, and of a
  finished one only what is unchanged. A file the player changed or put there stays, and
  its folder with it. The launcher checks the signed digest before removing finished
  files of any size. A missing or damaged active receipt preserves all completed games
  until a replacement is active. A game that runs is left alone until later.
- **Verify / Repair** reads every file. If one of the game's is wrong the game is installed
  again, from the archive if that is still right and otherwise from a new download. With a
  release of version 3 that download doesn't start by itself: the page says what it takes,
  and only **Repair** starts it. A wrong small file of a patch costs at most that file: the
  downloaded ones are kept.
- **No surprise download.** A click on **Update**, **Repair** or **Install** never
  downloads more of an archive than the page said was left. If the game, the archive or the
  part of it that was here goes missing or turns out damaged, the page says what happened
  and the new size, and waits for another click. With a release of version 3, and on the way
  back from one, that is also so when a download that runs has to begin again.
- **Only the published game** can be played or repaired. After a new release there is
  only **Update**. If the new release has the same archive and the same small files for this
  system, nothing has to be done.
- **Checked by this launcher.** `active.json` alone, copied from elsewhere or written by
  somebody, doesn't make a game playable. The launcher notes in its own settings what it
  has read from start to end; anything else has to go through **Verify** once.

### A small update

When the installed game is from the archive that is still published, **Update** brings only
the small files that are missing or different. That is decided by **Check for updates**,
before anything is counted or downloaded, and the page says so. The archive is not asked
for, whether it is still on this PC or not.

1. *Checking*: no game runs from there, no file of somebody else is in the way, and every
   file of the installed game is read and is the one that was signed. Launchers before this
   one installed it, and that is good enough: their `active.json` is read as it is.
2. *Download* of the missing files. Files that are in `objects` or already in their place,
   with the right bytes, are not downloaded.
3. They are written into a new folder `patch-K` beside `game`, where the game never looks,
   and read back. Nothing in `game` has changed.
4. *Who* and *What* once more. Then `active.json` is replaced, which decides that the
   installation has the patch.
5. The files are moved to their places, and what an earlier patch had and this one doesn't
   is removed. The list of characters is completed.

Before step 4 any problem, **Cancel**, a crash or a power cut leaves the installation as it
was. After it, whatever is left of step 5 is done by the next thing the launcher does there,
and always before a start. So the game runs with all of the old files or all of the new
ones. What is downloaded already stays for the next try.

- **A damaged game** is found in step 1, before a download. If the archive is here the game
  is made again from it. If not, the page names the whole price and waits for **Repair**. If
  a file is missing or has another length, **Check for updates** says so already. Before the
  archive is downloaded every file is read once more: somebody may have put it right.
- **A file in the way.** If there is a file where one of the patch goes, and no patch put it
  there, nothing is changed and the page names it. If it has exactly the signed bytes it is
  used. If a patch put it there and it was changed since, it is moved to `set-aside` beside
  `game`, and the page says where. The launcher never deletes either.
- **Room.** Twice the files that are missing, 64 MiB on each of the two drives, and 4 KiB
  per file.
- **The other system.** A release that changes only the files for Linux changes nothing on
  Windows, and the other way around.
- **Older launchers** don't take a patched installation for one of theirs: they say that
  none is there and keep its folder.

Only a start with **Play** checks, and finishes, all of this. `Play Season 6.cmd` and
`Play.sh` in the game's folder know the archive's files alone and may refuse the two PAKs.
They belong to the archive, and the launcher neither runs nor changes them.

## Playing

Before every start: *who*, *what*, the length of every file, the contents of the
programs and of a patch's files, no second game from that place, and no PAK that isn't the
game's in the installation or below `Saved` of its settings. Those are named and left where
they are. PAKs of the engine's browser are not the game's.

The game gets its own settings folder: `%LOCALAPPDATA%\UT4-Season6\<profile_version>`, or
`$XDG_DATA_HOME/UT4-Season6/<profile_version>` (`~/.local/share/...` without it). It is the
one the packages' own scripts use.

After activation and before Play, the launcher fills in missing `Saved/Config/Mod.ini`
and `Saved/NetcodePlus/HUDLayout.json` from the player's classic UT4 Saved folder.
It uses the same path as the classic settings editor, including redirected Windows
Documents and the active Linux Wine prefix where configured. It copies each file
byte-for-byte into the profile, independently of the game install drive. It leaves
existing season preferences and all originals alone. No PAKs or other settings are
imported this way; for those there is [a button](#import-415-settings). This is local to
the client and never edits a server configuration.

This first import is optional. Files that are missing, empty, unreadable, or larger than
4 MiB are skipped. If no client `Mod.ini` is present after import, Play creates the
same default as the packaged scripts. Imported `SendStats` values are left as they are.

### More characters for Force Models

With a patch whose `profile_migration` is `force-models-329-v1`, the launcher sees to it
that `AllowModels` in the section `[ForceModels]` of the season's own
`Saved/Config/Mod.ini` has these seven:

`Malcolm_New` (the game's Taye), `CH_Sapphire`, `CH_NecrisFemale`, `CH_NecrisFemaleCoat`,
`CH_NecrisFemaleHair`, `CH_NecrisMale`, `CH_NecrisMaleAlt`

With the game's own four that makes eleven. Only what is missing is added, behind what is
there. Everything else in the file stays as it was, byte for byte: other names and their
order, remarks, line ends, and how the text is written down (UTF-8 or UTF-16, with or
without a mark).

That happens after an update and before every start, once the file is there, so also after
settings of UT4 4.15 were imported. If nothing is missing nothing is written. Before a
change the file is copied to `Backups/<time in UTC>` as for an import. If the list is there
twice, uses `+` or `-`, or can't be read for certain, or if the file is a link or
write-protected, it stays as it is. The page says so, the game can be played, and the next
**Play** tries again. A file named `Mod.ini` elsewhere, UT4 4.15's included, is never
changed.

**Team skins come first.** The game takes over the settings of MutTeamSkins, the mutator
before Force Models, once: when there is a section `[TeamSkins.Enable]`, no section
`[ForceModels]`, and no `MigratedFromTeamSkins` other than 0 in `[ForceModels.Versioning]`.
If the launcher made `[ForceModels]` then, the player's old settings would be lost. So it
writes nothing, the page says so, and the seven are added with the first **Play** after the
game did its part. It does that in a match or when its Force Models menu is opened.

**Unusual files.** The engine takes a `|` outside quotes for the end of a line, and goes on
in the next line after a `\` or an open `{`. The launcher reads the file the same way, and
compares what the engine will find before and after: the list once, with all seven, and
nothing else different. If that isn't so the file stays as it is, and the page says so.

Which names the game's own menu shows for these models is up to the game. Going back to a
release without the patch leaves the list as it is. Names the game doesn't need do no harm.

### Renderer

On Windows the player picks DirectX 11 or DirectX 12 beside **Play**. The game gets
exactly one of `-d3d11` and `-d3d12`: with two of them the engine doesn't start. Linux
always gets `-vulkan` and has nothing to pick.

The choice is in `season-elim-s6-prefs.json`, a file of its own. It belongs to the PC, so
it outlives a sign-out, a restart and an update of the game. Without the file, or with
one that makes no sense, it is DirectX 11, and nothing else is reset. It can't be changed
while the launcher works. What was picked when **Play** was accepted counts. If it can't
be saved the page says so and keeps the one before.

The `-dx12` switch in the launcher's settings is for classic UT4 alone. Neither of the two
has an effect on the other.

### What the game inherits

The session and the links are never passed on, and the launcher's
add-ons and UT4 sign-in are taken out of what the game inherits.

If ut4stats suggested a UT4 name for the player
([SEASON-SIGN-IN.md](SEASON-SIGN-IN.md)), the game gets it in the environment
variable `UT_S6_PLAYER_NAME`, the same way on both systems. It is the name from the
verification this very start made, read in the last moment before the process is
made, together with whether the job and the session still hold. So a start never
goes on with the name of somebody who signed out. Without a suggestion the variable
is removed from what the game inherits. The name is set for the game's process only.
It is not in the arguments, a settings file, the launcher's own environment or any
other game's.

It is a suggestion. A build of the game that doesn't know the variable takes no
notice, and the launcher can't tell. One that knows it takes the name each time it is
started from here, so a name changed in the game lasts until the next **Play**.

Linux: it runs natively, from the package's folder, without Wine. If it ends at once, the
launcher asks `ldd` which libraries are missing and names them. If there is no Vulkan
loader in the usual places it says so.

## Import 4.15 Settings

The button is there when the published game is installed and can be played. It shows
what could be taken over from UT4 4.15 and why something can't. The player ticks any of
five, none is ticked beforehand, and **Import selected** does it. Looking and **Cancel**
write nothing.

| Category | From `Saved` of UT4 4.15 | To `Saved` of the season's settings | How |
|---|---|---|---|
| NetcodePlus settings | `Config/Mod.ini` | the same | the whole file, byte for byte. That includes `SendStats` |
| HUD layout | `NetcodePlus/HUDLayout.json` | the same | the whole file, byte for byte |
| Crosshairs | `user_profile_2.local` | `user_profile_2.4.27.local` | some values |
| Keybinds | the same | the same | some values |
| Mouse settings | the same | the same | some values |

The launcher doesn't make a profile for the season's game. Without one the last three say
"Launch Season 6 once, close the game, then return here to import your player settings."

**What is taken over from the profile**

- *Crosshairs*: the switches for custom crosshairs and for one crosshair for all weapons,
  that one crosshair, and crosshair, scale and color of each weapon both games have.
- *Keybinds*: both keys and the gamepad's button of each action both games have. An action
  is taken over as a whole or not at all.
- *Mouse settings*: sensitivity, inversion, smoothing, and the three values of the
  acceleration.

Everything else in the season's profile stays as it was, down to the byte, and so does
the order of its lists.

**What is left out, and shown**

- Weapons and actions the season's game doesn't have, such as the Grenade Launcher.
- A weapon with a crosshair that game can't show, and an action with a key it doesn't know
  (only the engine's own names are known, no `UnknownCharCode_...`).
- An action with a key that another action has, which isn't changed along with it. The page
  names both. Holding one back can hold back another.
- Weapons and actions that only the season's game has keep what they have.

**Before it is offered and again before it is written** the launcher asks *who* and *what*,
and needs the installation it has checked and both games closed. The second time it holds
the installation like **Play** and **Verify / Repair** do, and reads all files again. If
what would be written isn't what the player saw, nothing is, and the page shows the new
state.

**Writing.** The files that are replaced are copied to
`<settings folder>/Backups/<time in UTC>/Saved/...` and compared. If that fails nothing
is changed. Each new file is made beside the old one, compared, and put in its place in
one step. The profile is written once for all of its categories, and read again and
compared value by value before. If anything fails after that, all files of this import are
put back. The page says for each category what became of it. If one couldn't even be put
back it says that, too, and the copy is still there.

**Somebody else's changes stay.** A file is only replaced, put back or removed while it has
exactly the bytes the launcher read or wrote last. That is looked at right before, and again
after every wait for a program that has the file open. If another program wrote to it, its
version stays and the page says so.

If the session ends while it writes, the import is finished or undone all the same, but
the page can't show the report any more. If the PC loses power at that moment, each file
is the old or the new one, and the copies are there.

**Going back.** Close the game and copy the folder `Saved` from the backup into the
settings folder, over the files there. A file that wasn't there before the import isn't in
the backup: delete it. The launcher never removes a backup.

**The format.** Both games write a player profile as the number `0xBEEF0001`, the version
of the engine's files (511 for 4.15, 522 for 4.27), the values one after the other, each
with name, type and length, and four zero bytes. The launcher reads that much. It takes
the six fields it knows apart and keeps all others as they came. It refuses a profile of
any other version, one it can't write again exactly as it was, and one whose
`SettingsRevisionNum` is older than these fields need (32 and 40).
Texts in a language are never read, as the two engines write them differently.

Two rules are the game's own and apply when it starts: if neither key of the weapon wheel is
set it gets the middle mouse button, and a crosshair's scale is kept between 0.00001 and 10.

Nothing out of a file reaches the page but names from a fixed list
(`tests/wire/season-import-names.json`) and counts. Nothing of it is logged.

## On the PC

| Where | What |
|---|---|
| `<place>/UT4-Season6/launcher.json` | says that the folder is the launcher's |
| `.../<system>/active.json` | which installation counts |
| `.../<system>/install-N/game/` | the game |
| `.../<system>/install-N/release.json`, `.minisig`, `.slhdsa` | the signed list it was made from |
| `.../<system>/install-N/finished` | every file was right once |
| `.../<system>/install-N/patch-K/` | the signed list with the small files that were added last, and those that aren't in their place yet. `finished`: all are |
| `.../<system>/install-N/set-aside/` | changed files that were where one of those goes |
| `.../<system>/lock` | held while a launcher works there |

The launcher's own files, on Windows. On Linux `~/.local/share` and `~/.config` take the
places of `%LOCALAPPDATA%` and `%APPDATA%`:

| Where | What |
|---|---|
| `%LOCALAPPDATA%\org.netcodeplus.launcher\season-elim-s6\partial\<sha256>` | not complete, or not checked |
| `...\objects\<sha256>` | complete, and right when it arrived |
| `...\releases\<sha256 of the manifest>.json`, `.json.minisig`, `.json.slhdsa` | the signed files of each release that was finished |
| `...\verified.json` | the last one that was finished |
| `...\lock` | held while a launcher writes there |
| `%APPDATA%\org.netcodeplus.launcher\season-elim-s6-accepted.json` | the newest release accepted |
| `...\season-elim-s6-install.json` | the place a player chose, and what was checked there |
| `...\season-elim-s6-prefs.json` | the renderer |
| `%LOCALAPPDATA%\UT4-Season6\<profile_version>\Backups\<time>` | what an import replaced, or `Mod.ini` before the list was completed |

- `verified.json` says what was true at `verified_at`. Nothing is installed because of
  it: the release is asked for and the archive hashed again.
- **Objects that were never installed are not removed,** like the archive of a release
  that was replaced before anybody clicked **Install**. Deleting `season-elim-s6` while
  the launcher is closed is safe and costs a new download.
- To remove the game, close it and the launcher and delete `UT4-Season6` in the chosen
  place. The settings are in the other folder.
- No folder of it may be a link, and nothing is written through one. A partial file that
  is a link, or has a second name elsewhere, is unlinked and started again.
- To accept releases again after the note was damaged, delete it by hand. That gives up
  the protection against older releases until the next one is accepted.

## Tests

```powershell
cargo test --workspace --all-features --no-fail-fast
npm run test:wire
python tools/test_season_inventory.py
```

`src-tauri/src/season/download/tests.rs` runs the real code against a scripted
ut4stats and storage, with keys made for the run, a clock the tests move, and
temporary folders. `tests/wire/season-download-views.json` holds the views the page is
tested with; `the_views_the_page_is_tested_with_are_the_real_ones` rewrites it with
`NCP_WIRE_WRITE=1`. `crates/net/src/ranged.rs` tests the storage client over real local
connections. `crates/host/src/season/tests.rs` makes small archives of every kind the
launcher takes or refuses, and lengths of many gigabytes without the bytes.
`src-tauri/src/season/download/tests/install.rs` installs, updates, repairs and "starts"
such games for both systems, and `.../tests/install/patch.rs` puts small files on top of
them, with every request written down. `.../tests/settings.rs` is about the renderer and the import,
and `crates/host/src/season/import_tests.rs` about what an import reads and writes. Its two
profiles (`crates/host/tests/fixtures/season-profile-*.bin`) were written by the two engines
from made-up values. `crates/host/tests/season_start.rs` starts itself as the game and
looks at the arguments that arrive. Nothing contacts ut4stats, the storage or the real
credential store, and no game is run.

## Building

Windows, with the season (and the UT99 and UT2004 tabs, as in the normal build):

```powershell
npm run tauri build -- --no-bundle --config src-tauri/tauri.season.conf.json
```

Linux, on a 64-bit Linux with the packages `.github/workflows/ci.yml` installs, with the
season alone:

```bash
npm ci
npm run tauri build -- --no-bundle --config src-tauri/tauri.season-linux.conf.json
```

Both make `target/release/netcodeplus-launcher`. The public builds in `ci.yml` use
neither file.

## Checklist for a live test

For a session an organizer opens and closes, with test files. Never write down a link,
or anything with a `?` in it.

**Before**

1. Confirm the build uses the same public keys as launcher updates.
2. Sign in before a release is published. **Check for updates** should report
   that no release is available.

**Download**

3. Signed out: no *Game files*. Signed in: **Check for updates** shows build, maps,
   system, size, room and folder.
4. **Install**: bytes, speed and time move. Changing tabs in the launcher and coming
   back shows the same download.
5. **Pause**, then **Resume download**: it goes on from the same byte count.
6. Close the launcher in the middle of a large file (also in the tray), start it, check,
   **Resume download**: it goes on from about where it was.
7. Unplug the network for 10 seconds: it says it is trying again, and goes on. For two
   minutes: it stops with **Try again**, still signed in.
8. Pause for longer than a link lives (15 minutes), then resume.
9. **Download verified**, then unpacking, reading back, **Installed**. In PowerShell,
   `Get-FileHash` of the file in `objects` is its name.
10. The installed UT4 and its settings have no new or changed file, and it starts as
    before.

**Install and play, on each system**

11. **Play**: the main menu comes up, with the season's content. Close it. The settings
    are in the season's own folder.
    With a build that knows `UT_S6_PLAYER_NAME`, the player has the UT4 name that is
    shown under *Private access*, can change it in the game, and has it again after the
    next **Play**. With an older build the game keeps its own name.
    On Windows: once with each **Renderer**. The log in the settings folder names the one
    that is used. The choice is still there after the launcher was closed.
12. **Play** twice: the second time it says that the game runs already.
13. Another folder: on a second drive, one with a space in its name, one that has an
    `UT4-Season6` of the player's own (refused), a USB stick.
14. **Cancel** while it unpacks, then **Install**: no new download.
15. End the launcher in the task manager while it unpacks, start it, **Install**: no new
    download, and no second folder is left.
16. Put a PAK into `Content/Paks`: **Play** names it and doesn't start.
17. Change one byte of the season PAK, **Verify / Repair**: installed again without a
    download.
18. Linux: `./Play.sh --check` in the installed `game` folder is content. Then **Play**
    with Vulkan, on a desktop with X11 and one with Wayland. A folder on a drive that was
    mounted with `noexec` is refused. The in-game browser works.

**Update**

19. The organizer publishes a second release with a new game for one system: PCs with that
    one are offered **Update**, the others have nothing to download and can go on playing.
20. **Update** while the old game runs: the new one is installed, the old folder goes away
    after the game is closed and **Play** was pressed again.
21. Put a file into the game's folder, then update: the file is still there and the page
    says where.
22. The organizer puts the first release back: refused as older, and not playable.

**A small update**, from a launcher and a game without the two PAKs

23. Close the game. **Check for updates**: 62.7 KB, and that the game isn't downloaded
    again. **Update**: it reads the game, and the two PAKs are in `Content/Paks`. The size of
    the download in the network monitor fits.
24. **Check for updates** again: nothing to download. **Play**, then close: `Mod.ini` in the
    season's settings was changed once, and there is one backup of it.
25. In the game: F5 → **Force Models** offers all eleven characters, and `(none)` forces
    none. In the log both PAKs are mounted.
26. A normal match: damage and frame rate are as before. Neither mutator is on.
27. A match with FrameCap, and a server with MutNoESP: both work.
28. Change one byte of `MutNoESP427-...pak`, **Play**: refused. **Verify / Repair**: the
    changed file is in `set-aside`, and nothing or only 48 KB are downloaded.
29. End the launcher in the task manager during an update, start it and check: the game has
    both PAKs or is offered the update again.

**Settings**

30. Install on a PC with UT4 4.15 and press **Import 4.15 Settings** before the first
    **Play**: the last three ask for a start of the game. Start it, close it, and they can
    be ticked.
31. Import all five, **Play**: NetcodePlus menu, HUD, crosshair of each weapon, keys and
    mouse are those of UT4 4.15. Change something in the game's own settings menu, close it
    and start it again: the change and everything imported are still there.
32. **Import 4.15 Settings** with one of the games running: it says so and writes nothing.
33. Go back with the backup as described above, **Play**: everything is as before.

**Access**

34. **Sign out** during a download and while it unpacks: *Game files* is gone at once, the
    network goes quiet, and no unfinished folder is left.
    Then sign in as somebody else and **Play**: the game has the second player's name.
35. The organizer revokes the player during a download: at the end the session is "no
    longer valid", and nothing is installed. Revoked with a game installed: **Play** ends
    the session, and the files stay.
36. Sleep the PC during a download until after the session ended: no season name is
    visible after waking, and nothing goes on.
37. A drive with too little room: it says how much is missing and downloads nothing.
38. Start the installed launcher again: no *Private access* and no *Game files*.
