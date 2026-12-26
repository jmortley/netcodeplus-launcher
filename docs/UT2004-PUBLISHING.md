# Publishing for the UT2004 tab

The tab offers patches, competitive settings, maps and servers from a manifest.
The launcher carries one of its own (`src-tauri/src/ut2004/built_in.json`), so
the tab works as shipped. To change what players get **without a new launcher
release**, publish a signed manifest at

    https://tampro.ut2k4.com/launcher/files/manifest.json

Launchers only look for it once they were built with your two public keys.

## Once: make the keys

Two signatures protect players even if the web server or one key is stolen.
Keep both secret keys and their passphrases off the server, and back them up:
without them you can't publish to the launchers already out there.

    minisign -G -E -p ut2004.pub -s ut2004.key
    node tools/manifest-slhdsa.mjs keygen ut2004-slh

`-E` asks for an Ed25519 key, the only kind the launcher reads: minisign 2 makes
another kind without it. Leave it out with minisign 0.x, which has no such
option.

Put the public halves in `src-tauri/src/ut2004/mod.rs` and release a launcher:

- `PUBLIC_KEY_B64`: the second line of `ut2004.pub`
- `SLH_DSA_PUBLIC_KEY_B64`: the key in `ut2004-slh.pub`

## The source folder

    config.json
    presets/competitive-tam/UT2004.ini     only the lines the preset sets
    presets/competitive-tam/User.ini
    content/Maps/DM-Something.ut2
    content/Textures/Something.utx

A preset's ini holds **only what it should change**, under the usual
`[Section]` lines, not a whole ini file. A key written on several lines sets
all of them. The launcher refuses a manifest whose presets touch names,
passwords, key binds, or lines that make the game load other code.

Leave out what suits one player or one monitor too: the refresh rate, the
adapter, the resolution, brightness, sensitivity. A preset is applied to
everyone, and a value like `DesiredRefreshRate=60` would hold a fast monitor
at 60 Hz. A test checks this for the built-in manifest.

`config.json`:

```json
{
  "base_url": "https://tampro.ut2k4.com/launcher/files",
  "valid_days": 180,
  "presets": [
    { "id": "competitive-tam", "name": "Competitive TAM", "description": "What it does, in a sentence." }
  ],
  "servers": [{ "name": "Chicago (CHI1)", "address": "74.91.119.155:7777" }],
  "testing_patch": {
    "tag": "3374-rc3",
    "windows": { "url": "https://…/patch.zip", "sha256": "…", "size_bytes": 47460147 },
    "core_sha256": "…",
    "note": "One line for the player."
  }
}
```

`stable_patch` has the same fields and is offered to everyone; `testing_patch`
only to players who tick **Offer testing builds**. Leave out what you don't
offer. A patch zip holds folders as they are in the game (`System/`, …).
`core_sha256` is the SHA-256 of its `System/Core.dll`, how a patch installed by
hand is recognised. When OldUnreal's patch is final and your servers accept it,
move it from `testing_patch` to `stable_patch`. The current values are in
`built_in.json`.

## Every time

    node tools/ut2004-manifest.mjs <source folder> <output folder>
    cargo run -p ncp-manifest --features ut2004 --example ut2004_check -- <output folder>/manifest.json
    minisign -S -s ut2004.key -m <output folder>/manifest.json
    node tools/manifest-slhdsa.mjs sign <output folder>/manifest.json ut2004-slh.key

Upload the output folder's contents to `launcher_files/` next to TAMPro:
`content/` first, then the manifest with its `.minisig` and `.slhdsa`.

Publish again before `valid_days` runs out, even with nothing new. Launchers
don't act on an expired manifest; they fall back to the one they carry and say
that the check failed.
