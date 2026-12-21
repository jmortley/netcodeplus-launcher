#!/usr/bin/env python3
"""Turn an ACE file list into the launcher's table of known UT99 renderer builds.

The UT99 settings import reads the picture settings of an old install only when
the binary of its active renderer is one whose formulas the launcher knows. ACE's
file list (https://github.com/stijn-volckaert/ACE_Lists, `ACEFileList-OpenSSL.txt`)
names every OldUnreal build of every renderer with its size and MD5. This script
keeps the renderers the launcher offers (Direct3D 11, Vulkan, ICBIND, OpenGL,
XOpenGL, Direct3D 9) of the builds it supports (469b to 469e, their release
candidates, and the 469f release candidates up to the newest one whose sources
were checked), and writes them as a Rust table.

Usage: tools/ut99-ace-renderers.py ACEFileList-OpenSSL.txt \
           > crates/host/src/ut99/import/look/builds.rs

Line format of the list: `<FILENAME><TAB>+<size><TAB>+<MD5><TAB>+<identifier>`,
optionally followed by `<TAB>+<hacked>`; `#` starts a comment.
"""

import io
import re
import sys

RENDERERS = {
    "D3D11DRV": "D3d11",
    "VULKANDRV": "Vulkan",
    "ICBINDX11DRV": "Icbind",
    "OPENGLDRV": "OpenGl",
    "XOPENGLDRV": "XOpenGl",
    "D3D9DRV": "D3d9",
}

# `UT v469e Release`, `UT v469e - RC4`, `UT v469f - RC7 - 64-bit`,
# `UT v469f RC6 - Linux amd64`, `UT v469d Release - WinXP`, and a Linux
# release without the word: `UT v469e Linux amd64`.
IDENT = re.compile(
    r"^UT v469(?P<letter>[b-f])"
    r"(?:"
    r"(?: Release| -? ?RC(?P<rc>\d+))"
    r"(?: - (?P<variant>64-bit|WinXP|Linux (?P<linux>x86|amd64|arm64)))?"
    r"| Linux (?P<linux_release>x86|amd64|arm64)"
    r")$"
)

# The newest 469f release candidate whose renderer sources were compared with
# RC7's for every key, default and formula the import reads or writes (RC8:
# none of them changed in any of the six renderers). A later release
# candidate is left out until its sources are compared and this number moves.
NEWEST_CHECKED_469F_RC = 8


def profile(renderer: str, letter: str, rc: int | None) -> str | None:
    """The formula profile of a build, or None when the launcher can't read it.

    - XOpenGL before 469d applied gamma to an intermediate colour with another
      multiplier (XOpenGLDrv 8716d77/70da3c3, 2023-07-22; 469c has no
      ActorXBlending): not supported.
    - Direct3D 11 and Vulkan first shipped in 469e. The clamp of the incoming
      colour in the XOpenGL gamma mode (UT99VulkanDrv 786f62d, 2024-03-23) is
      in the shader text of 469e RC4 and later; RC1 to RC3 are not available to
      check, so their XOpenGL gamma mode is not read.
    - OpenGL before 469f has `UseAA` instead of `AntiAliasingMode`.
    - Direct3D 9 got shader gamma in 469e (release notes; `UseShaderGamma`
      is in the 469e DLLs, not in those of 469b, 469c and 469d).
    - A 469f release candidate after `NEWEST_CHECKED_469F_RC`: not checked.
    """
    if letter == "f" and rc is not None and rc > NEWEST_CHECKED_469F_RC:
        return None
    if renderer == "XOpenGl" and letter in "bc":
        return None
    if renderer in ("D3d11", "Vulkan"):
        if letter < "e":
            return None
        if letter == "e" and rc is not None and rc < 4:
            return "Rc7NoClampProof"
    if renderer == "OpenGl" and letter < "f":
        return "OpenGlPre469f"
    if renderer == "D3d9" and letter < "e":
        return "D3d9Pre469e"
    return "Rc7"


def main() -> None:
    with open(sys.argv[1], encoding="utf-8", errors="replace") as f:
        sys.stdout.write(table(f))


def rows(lines) -> list[tuple[str, str, int, str, str, str, str, str]]:
    """The known builds of the ACE list `lines`, sorted, as (renderer, file,
    size, md5, ident, platform, arch, profile)."""
    found = []
    for line in lines:
        line = line.split("#", 1)[0].rstrip("\r\n")
        if not line.strip():
            continue
        fields = [f for f in re.split(r"\t+", line) if f != ""]
        if len(fields) < 4:
            continue
        name, size, md5, ident = fields[0].strip(), fields[1].strip(), fields[2].strip(), fields[3].strip()
        hacked = len(fields) > 4 and fields[4].strip() not in ("", "0", "False", "false")
        stem, _, ext = name.upper().rpartition(".")
        renderer = RENDERERS.get(stem)
        if renderer is None or ext not in ("DLL", "SO") or hacked:
            continue
        m = IDENT.match(ident)
        if not m:
            continue
        if not re.fullmatch(r"[0-9A-Fa-f]{32}", md5) or not size.isdigit():
            continue
        letter = m.group("letter")
        rc = int(m.group("rc")) if m.group("rc") else None
        if letter == "f" and rc is None:
            continue  # 469f has no release yet; only its release candidates are known
        variant = m.group("variant") or ""
        linux = m.group("linux") or m.group("linux_release")
        platform = "Linux" if linux else "Windows"
        if ext == "SO" and not linux or ext == "DLL" and linux:
            continue
        arch = {"x86": "X86", "amd64": "X64", "arm64": "Arm64"}.get(linux or "", None)
        if arch is None:
            arch = "X64" if variant == "64-bit" else "X86"
        if arch != "X86" and letter < "f" and platform == "Windows":
            raise ValueError(f"{ident}: a 64-bit Windows build before 469f")
        prof = profile(renderer, letter, rc)
        if prof is None:
            continue
        found.append((renderer, name.upper(), int(size), md5.lower(), ident, platform, arch, prof))
    found.sort(key=lambda r: (r[0], r[4], r[3]))
    return found


def table(lines) -> str:
    """The Rust table for the ACE list `lines`."""
    out = io.StringIO()
    out.write("//! Renderer builds whose picture formulas the import knows.\n")
    out.write("//!\n")
    out.write("//! Generated by `tools/ut99-ace-renderers.py` from ACE's file list\n")
    out.write("//! (`ACEFileList-OpenSSL.txt` of github.com/stijn-volckaert/ACE_Lists).\n")
    out.write("//! Do not edit by hand; run the script again.\n\n")
    out.write("use super::model::{Arch, Platform, Profile, Renderer};\n\n")
    out.write("/// One known renderer binary.\n")
    out.write("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n")
    out.write("pub struct Build {\n")
    out.write("    /// The renderer.\n    pub renderer: Renderer,\n")
    out.write("    /// The file name, upper case.\n    pub file: &'static str,\n")
    out.write("    /// Its size in bytes.\n    pub size: u64,\n")
    out.write("    /// Its MD5, lower-case hex.\n    pub md5: &'static str,\n")
    out.write("    /// ACE's name of the build.\n    pub ident: &'static str,\n")
    out.write("    /// The system it runs on.\n    pub platform: Platform,\n")
    out.write("    /// Its processor.\n    pub arch: Arch,\n")
    out.write("    /// The formulas it uses.\n    pub profile: Profile,\n")
    out.write("}\n\n")
    out.write("/// Every known build, by renderer and name.\n")
    out.write("pub const BUILDS: &[Build] = &[\n")
    for renderer, name, size, md5, ident, platform, arch, prof in rows(lines):
        out.write("    Build {\n")
        out.write(f"        renderer: Renderer::{renderer},\n")
        out.write(f"        file: \"{name}\",\n")
        out.write(f"        size: {size},\n")
        out.write(f"        md5: \"{md5}\",\n")
        out.write(f"        ident: \"{ident}\",\n")
        out.write(f"        platform: Platform::{platform},\n")
        out.write(f"        arch: Arch::{arch},\n")
        out.write(f"        profile: Profile::{prof},\n")
        out.write("    },\n")
    out.write("];\n")
    return out.getvalue()


if __name__ == "__main__":
    main()
