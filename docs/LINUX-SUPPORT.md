# Linux support — design & roadmap

Native Linux launcher for the **Lutris/Wine** UT4 audience.

## The core reality

On Linux, UT4 is **not** a native game — it's the **Windows build run under
Wine/Lutris**. Confirmed in the field: the running game logs
`Base directory: C:/…` (it lives inside the Wine prefix's `drive_c`; the real
Linux root would show as `Z:`), and the Lutris client is a **Shipping** build
that loads `UE4-NetcodePlus-Win64-Shipping.dll` (not the Development
`UE4-NetcodePlus.dll`).

So the Linux launcher is a **native Linux app that manages a Wine prefix** — it
does *not* run the game natively. Concretely:

- **Launch** = run the Windows exe **through Wine** against its prefix
  (`WINEPREFIX=<prefix> wine UT4.exe …`), not a direct spawn (a PE binary can't
  exec on Linux). Our launch args (`-ncpconnect=…`, auth) forward unchanged.
- **Plugin** lives at `<prefix>/drive_c/Program Files/UnrealTournament/UnrealTournament/Plugins/NetcodePlus/`
  — **copy, not symlink** (Wine quirk). Our release zip already carries both the
  Shipping + Development Win64 DLLs, so a whole-folder install is correct, and the
  version gate reports the same `NETCODE_PLUGIN_VERSION` as a Windows client.
- Verify success in `<prefix>/drive_c/…/Saved/Logs/UnrealTournament.log` →
  `LogLoad: netcodeplus loaded`.

## It already half-runs on Linux

- The **Rust workspace cross-compiles to Linux** (CI runs `clippy`/`test` on
  `ubuntu-latest`); every platform module has `#[cfg(not(windows))]` stubs.
- **Credentials are already cross-platform** — the `keyring` crate with
  `linux-native` (kernel keyutils). Note: keyutils can be session-volatile;
  consider the secret-service backend for refresh-token persistence.
- Tauri renders via **WebKitGTK** on Linux instead of WebView2.

This is an **adaptation, not a rewrite**.

## What's Windows-specific (the porting surface)

| Module | Linux status / work |
|---|---|
| `launch` | ✅ **done** — runs through Wine/Proton (`crate::linux`), with the game's Lutris runner and environment |
| `linux` (new) | ✅ pure Wine path/argv helpers and Lutris config parsing, unit-tested |
| `shortcut` / detect | ✅ `.lnk`/registry find nothing on Linux; Lutris/Wine-prefix detection does, with the **manual folder-pick** as fallback |
| `install` / `plugin_install` | ✅ target the in-prefix path with copy semantics |
| `elevate` | UAC/`runas` — N/A on Linux (prefix is user-owned); stub stays a no-op |
| `dotnet` | .NET gate for the Windows installer — N/A; gate the UI off |
| `disk` | **not done** — free space is read through WinAPI; the Linux side is a stub that reports nothing (statvfs would do it) |
| `compat` | RUNASADMIN registry flag — Windows-only; gated off |
| self-update | ✅ the **AppImage** swaps itself in place (same signed-manifest hash-pin model); a `.deb` install is notify-only |

## Packaging — "deb vs others"

Don't fragment per-distro. Tauri's bundler emits Linux targets directly:

- **AppImage = primary.** One self-contained binary that runs on Ubuntu/Fedora/
  Arch/etc., no install, and self-updates via the same download-and-replace model
  the launcher already uses. This *is* the "deb vs others" answer.
- **`.deb` = nice-to-have** for Ubuntu/Debian/Mint/Pop (apt + desktop
  integration). Tauri emits it from the same build.
- **Skip Flatpak** initially: its sandbox fights reaching into the Lutris/Wine
  prefix and spawning `wine`/`lutris`, which is the launcher's core job.
- Runtime dep: `webkit2gtk-4.1` (present on Ubuntu).

**Don't** try to run the existing Windows `.exe` under Wine — the UI is WebView2,
and WebView2/Edge-under-Wine is broken (blank window). The native WebKitGTK build
is the path.

## Testing strategy (given Tailscale-only / no easy display)

Most of the work is headless-testable; only the final visual/game pass needs
pixels.

- **Tier 1 — no display (do all of this remotely/CI):** `cargo test`/`clippy`,
  the plugin-copy-into-prefix, Lutris-prefix detection (config parsing), the
  launch-argv assembly. Write the host logic as **pure functions behind
  `cargo test`** — they run on the Windows dev box *and* CI's `ubuntu-latest`.
- **Tier 2 — headless smoke (SSH):** `xvfb-run ./UT4-Launcher.AppImage` →
  confirms it starts + renders to a virtual framebuffer without crashing;
  screenshot it.
- **Tier 3 — needs a display:** real GUI interaction + actually launching the
  game → VNC/RDP into the box's desktop over Tailscale, or in person. The game
  already runs there via Lutris, so the prefix is known-good.

GitHub runners build the **AppImage as a CI artifact** (the build job is pinned
to `ubuntu-22.04`, not `ubuntu-latest` — a newer runner raises the bundle's
glibc floor and it stops launching on older host distros; see the comment in
`ci.yml`) — so the box is only needed for the Wine-specific + visual reality.

## Roadmap

1. ✅ **Launch through Wine** (`ncp-host::linux` + the `cfg(not(windows))` glue),
   test-covered. — *PR #6.*
2. ✅ **Lutris/Wine-prefix detection** — parse `~/.config/lutris/games/*.yml`
   (+ common prefix scan) → the UT4 root inside `drive_c`. Pure-function +
   tests; falls back to the manual folder-pick.
3. ✅ **Plugin-into-prefix** — `install`/`plugin_install` target the in-prefix
   path with copy semantics.
4. ✅ **AppImage packaging + CI artifact** — Tauri Linux bundle;
   `webkit2gtk-4.1`; the `build (AppImage + deb)` CI job uploads both.
5. ✅ **Self-update for Linux** — the manifest's `launcher_linux` entry + the
   in-place AppImage swap (same hash-pin model).
6. ✅ **UI gating** — Linux shows its own "getting UT4" guidance instead of the
   Windows installer.
7. ✅ **Lutris-env fidelity** — launches via the game's configured runner and
   environment instead of system `wine`; override in Settings.
8. **Visual/game validation** — ongoing, through reports from Linux players
   (see Status).

## Status

*Last checked against the code: 2026-12-25 (launcher 1.12.0).*

The Linux launcher is **shipped**, not a plan. Every release carries an AppImage
and a `.deb`, both built by CI (`build (AppImage + deb)`, pinned to
`ubuntu-22.04`) from the full app, not just `ncp-host`.

What works today:

- **Launch through Wine/Proton**, using the game's own Lutris runner and
  environment when Lutris knows the game, with an explicit runner override in
  Settings → Wine/Proton (Linux).
- **Finding the install** from Lutris's game configs, with the manual folder
  pick as the fallback.
- **NetcodePlus, the content paks, UT4AC and the ini changes** are written
  inside the Wine prefix.
- **Self-update:** the AppImage replaces itself in place from the signed
  manifest's `launcher_linux` entry. A `.deb` install, or an AppImage in a
  folder you can't write to (such as `/opt`), is only told that an update exists.

What does not:

- **Installing UT4 itself.** The installer is a Windows program; on Linux the
  launcher shows how to get the game and then manages it.
- **The UT99 and UT2004 tabs** are Windows-only for now.
- **Free disk space** is not checked before a download.

CI on `main` is green, and a red check there is a real failure; the old note
here about it being red no longer applies. The Linux builds are not run by a
maintainer before each release, so reports from Linux players are how a
regression gets noticed.

## Troubleshooting

### Blank / white window on launch (WebKitGTK DMABUF)

WebKitGTK ≥ 2.42 defaults to a DMABUF renderer that aborts with
`EGL_BAD_PARAMETER` on some AMD/Wayland stacks, leaving a blank white window.
As of **1.6.2** the launcher disables that renderer by default
(`WEBKIT_DISABLE_DMABUF_RENDERER=1` is set before the webview forks), so a fresh
install should render normally.

- **In-app toggle:** Settings → Wine/Proton (Linux) → *"Use GPU-accelerated
  rendering"*. Leave **unchecked** (the default) to keep the workaround on; check
  it to opt into the GPU/DMABUF path. The env is read once at webview-fork time,
  so **restart the launcher** after toggling.
- **`.deb` users / manual override:** the setting is baked into the app, but you
  can always force it from the shell regardless of the toggle:

  ```bash
  WEBKIT_DISABLE_DMABUF_RENDERER=1 ./UT4-Community-Launcher-x86_64.AppImage
  # or, for the .deb install (the package installs /usr/bin/netcodeplus-launcher):
  WEBKIT_DISABLE_DMABUF_RENDERER=1 netcodeplus-launcher
  ```

### AMD GPU permission error — `amdgpu ACCEL_WORKING failed (-13)`

`-13` is `EACCES`: your user can't open the render node. This is a host GPU-perms
issue, not a launcher bug. Add yourself to the `render` and `video` groups and
re-login:

```bash
sudo usermod -aG render,video "$USER"   # idempotent — safe if already a member
# then log out and back in
```

### Won't launch on Arch / Fedora — bundled `libwayland-client` (old or self-built AppImages only)

**Released AppImages from 1.6.2 on do not have this problem.** linuxdeploy
over-bundles `libwayland-client.so.0`, which mismatches the host Mesa/compositor
on rolling distros and prevents startup. CI removes it after bundling (commit
`c9c8e1e`, the "Strip host-provided libwayland-client" step in `ci.yml`, which
fails the build if the library is still there), and every release is cut from
that CI artifact. Reported running fine on Fedora 45 (Kurrgan, 2026-12).

It can still happen with an AppImage **older than 1.6.2**, or one **you built
yourself** with `tauri build`: only CI strips the library. In that case, preload
the host copy:

```bash
env LD_PRELOAD="$(ldconfig -p | grep -m1 libwayland-client.so.0 | awk '{print $NF}')" \
  ./UT4-Community-Launcher-x86_64.AppImage
```

(Ubuntu/Debian are unaffected either way — the host provides a matching
`libwayland-client`.)
