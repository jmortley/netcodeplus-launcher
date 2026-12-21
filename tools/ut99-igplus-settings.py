#!/usr/bin/env python3
"""Turn FragMath's InstaGibPlus client settings list into the launcher's table.

The UT99 settings import takes a value of an InstaGibPlus enum setting only
when it is a member in the builds PG's servers run, and reads as many
elements of an array setting as those builds have. FragMath's
`launcher/ut99/preset/igplus-client-settings.txt` lists every client setting
of each build, read by `just launcher-preset-build --igplus-list` from the
build's compiled package `InstaGibPlus_<build>.u`. This script writes the
builds, and per key the builds that have it, its element count and its enum
members, as a Rust table.

Usage: tools/ut99-igplus-settings.py igplus-client-settings.txt \
           > crates/host/src/ut99/import/igplus.rs

Line format of the list: `build <name> <40-hex commit>`, then one line per
ini key, `<builds, comma-separated> <type> <key>=<default>`; a static array
has one key per element (`Key[3]`); an enum type is followed by its members,
`EName(First,Second)`; `#` starts a comment line.
"""

import io
import re
import sys
from dataclasses import dataclass

BUILD = re.compile(r"build (\S+) ([0-9a-f]{40})")
SETTING = re.compile(r"(\S+) (\S+) ([A-Za-z_][A-Za-z0-9_]*)(?:\[(\d+)\])?=(.*)")
ENUM = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\(([A-Za-z_][A-Za-z0-9_]*(?:,[A-Za-z_][A-Za-z0-9_]*)*)\)")
MAX_WIDTH = 100  # rustfmt.toml; the tables are not reformatted (rustfmt::skip)


@dataclass(frozen=True)
class Setting:
    key: str  # a static array's name without the index
    builds: tuple[str, ...]  # the builds that declare it with this count and these members
    len: int  # 1, or the static array's element count
    members: tuple[str, ...]  # an enum's members in order; empty for any other type


def main() -> None:
    with open(sys.argv[1], encoding="ascii") as f:
        sys.stdout.write(table(f))


def rows(lines) -> tuple[list[tuple[str, str]], list[Setting]]:
    """The builds (name, commit) and the settings of the list `lines`, keys in
    list order; a key whose count or members differ between builds gets one
    setting per variant."""
    builds: list[tuple[str, str]] = []
    # per lower-case key: its spelling, then per build (elements seen, members)
    keys: dict[str, tuple[str, dict[str, tuple[set[int], tuple[str, ...]]]]] = {}
    for n, line in enumerate(lines, 1):
        line = line.rstrip("\r\n")
        if not line.strip() or line.startswith("#"):
            continue
        if line.startswith("build "):
            b = BUILD.fullmatch(line)
            if b is None or any(name == b.group(1) for name, _ in builds):
                raise ValueError(f"line {n}: expected 'build <name> <40-hex commit>' once per build: {line!r}")
            builds.append((b.group(1), b.group(2)))
            continue
        s = SETTING.fullmatch(line)
        if s is None:
            raise ValueError(f"line {n}: expected '<builds> <type> <key>=<default>': {line!r}")
        on, type_, key, index = s.group(1).split(","), s.group(2), s.group(3), s.group(4)
        e = ENUM.fullmatch(type_)
        if e is None and "(" in type_:
            raise ValueError(f"line {n}: expected an enum type as EName(First,Second): {type_!r}")
        members = tuple(e.group(1).split(",")) if e else ()
        spelled, per_build = keys.setdefault(key.lower(), (key, {}))
        if spelled != key:
            raise ValueError(f"line {n}: {key} is spelled {spelled} above")
        for build in on:
            if build not in (name for name, _ in builds):
                raise ValueError(f"line {n}: build {build} is not named on a 'build' line above")
            seen, had = per_build.setdefault(build, (set(), members))
            element = int(index) if index is not None else -1
            if element in seen or had != members or (seen and (-1 in seen) != (element == -1)):
                raise ValueError(f"line {n}: {key} of build {build} does not match its lines above")
            seen.add(element)
    if not builds:
        raise ValueError("the list names no build")
    settings = []
    for key, per_build in keys.values():
        variants: dict[tuple[int, tuple[str, ...]], list[str]] = {}
        for name, _ in builds:
            if name not in per_build:
                continue
            seen, members = per_build[name]
            count = 1 if seen == {-1} else len(seen)
            if seen != {-1} and seen != set(range(count)):
                raise ValueError(f"{key} of build {name}: the elements are not 0 to {count - 1}")
            variants.setdefault((count, members), []).append(name)
        settings += [Setting(key, tuple(names), count, members) for (count, members), names in variants.items()]
    if not any(s.members for s in settings):
        raise ValueError("the list names no enum members: it was made before FragMath's list carried them")
    return builds, settings


def strings(field: str, values: tuple[str, ...], indent: str) -> str:
    """`field: &[...],` as rustfmt writes it: on one line when it fits."""
    one = f'{indent}{field}: &[{", ".join(f"{chr(34)}{v}{chr(34)}" for v in values)}],\n'
    if len(one) - 1 <= MAX_WIDTH:
        return one
    inner = "".join(f'{indent}    "{v}",\n' for v in values)
    return f"{indent}{field}: &[\n{inner}{indent}],\n"


def table(lines) -> str:
    """The Rust table for the list `lines`."""
    builds, settings = rows(lines)
    out = io.StringIO()
    out.write("//! The InstaGibPlus builds PG's servers run and the client settings of each.\n")
    out.write("//!\n")
    out.write("//! Generated by `tools/ut99-igplus-settings.py` from FragMath's\n")
    out.write("//! `launcher/ut99/preset/igplus-client-settings.txt`, which FragMath's\n")
    out.write("//! `just launcher-preset-build --igplus-list` reads from each build's\n")
    out.write("//! compiled package `InstaGibPlus_<build>.u`.\n")
    out.write("//! Do not edit by hand; run the script again.\n\n")
    out.write("/// One InstaGibPlus build.\n")
    out.write("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n")
    out.write("pub struct Build {\n")
    out.write("    /// Its package suffix (`InstaGibPlus_<name>.u`).\n    pub name: &'static str,\n")
    out.write("    /// Its commit.\n    pub commit: &'static str,\n")
    out.write("}\n\n")
    out.write("/// A client setting of `[ClientSettings]` in `InstaGibPlus.ini` as some builds declare it.\n")
    out.write("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n")
    out.write("pub struct Setting {\n")
    out.write("    /// The key; a static array's name without the index.\n    pub key: &'static str,\n")
    out.write("    /// The builds that declare it with this count and these members.\n")
    out.write("    pub builds: &'static [&'static str],\n")
    out.write("    /// 1, or the static array's element count.\n    pub len: usize,\n")
    out.write("    /// An enum's members in order; empty for any other type.\n")
    out.write("    pub members: &'static [&'static str],\n")
    out.write("}\n\n")
    out.write("/// The builds PG's servers run.\n")
    out.write("#[rustfmt::skip]\n")
    out.write("pub const BUILDS: &[Build] = &[\n")
    for name, commit in builds:
        out.write("    Build {\n")
        out.write(f'        name: "{name}",\n')
        out.write(f'        commit: "{commit}",\n')
        out.write("    },\n")
    out.write("];\n\n")
    out.write("/// Every client setting of those builds.\n")
    out.write("#[rustfmt::skip]\n")
    out.write("pub const SETTINGS: &[Setting] = &[\n")
    for s in settings:
        out.write("    Setting {\n")
        out.write(f'        key: "{s.key}",\n')
        out.write(strings("builds", s.builds, "        "))
        out.write(f"        len: {s.len},\n")
        out.write(strings("members", s.members, "        "))
        out.write("    },\n")
    out.write("];\n")
    return out.getvalue()


if __name__ == "__main__":
    main()
