#!/usr/bin/env python3
"""List the files in the season's packages, for the `targets` of a version 2
release (docs/SEASON-DOWNLOADS.md).

Usage: python tools/season-inventory.py --windows UT4-Season6.zip \
           --linux UT4-Season6-Linux.tar > targets.json

Give it the final archives: changing one afterwards, or packing it again, makes
its entry wrong. One of the two is enough for a release for one system. The
archives are only read, from start to end, and nothing is unpacked to the drive.

Paths are written without the package's own folder. `size_bytes` is the length
of the archive as a file, `unpacked_bytes` the length of one file once it is
unpacked, whatever it takes up in the archive or on a drive, and
`unpacked_size_bytes` the sum of those. Files are in the order of their paths,
so the same archives always give the same text.

It stops at what the launcher would refuse. The launcher checks everything again
on its own; this only saves a signature.
"""

import argparse
import hashlib
import json
import re
import stat
import sys
import tarfile
import zipfile

CHUNK = 1024 * 1024
MAX_PATH = 240
MAX_TOTAL = 1 << 40

PAKS = "UnrealTournament/Content/Paks/UnrealTournament"
# What `Target` in crates/manifest/src/season.rs says about each system.
TARGETS = {
    "windows-x86_64": {
        "format": "zip",
        "root": "UT4-Season6",
        "needs": ["UnrealTournament/Binaries/Win64/UnrealTournament-Win64-Shipping.exe"],
        "paks": [f"{PAKS}-WindowsNoEditor.pak", f"{PAKS}-Season6-WindowsNoEditor.pak"],
    },
    "linux-x86_64": {
        "format": "tar",
        "root": "UT4-Season6-Linux",
        "needs": [
            "UnrealTournament/Binaries/Linux/UnrealTournament-Linux-Shipping",
            "Play.sh",
            "Engine/Binaries/Linux/UnrealCEFSubProcess",
        ],
        "paks": [f"{PAKS}-LinuxNoEditor.pak", f"{PAKS}-Season6-LinuxNoEditor.pak"],
    },
}
# A name that means the same on every system: `is_plain_name` over there.
NAME = re.compile(r'(?! )[ -~]*(?<![ .])')
BAD_NAME = re.compile(r'[\\:<>"|?*]|~[0-9]')
DEVICE = re.compile(r"(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|CLOCK\$|(COM|LPT)[0-9]) *(\..*)?", re.I)
# What the launcher lets an extended TAR header say.
PAX = {"path", "size", "mtime", "atime", "ctime", "uid", "gid", "uname", "gname"}


class Refused(Exception):
    """The launcher would not install this."""


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--windows", metavar="ZIP")
    parser.add_argument("--linux", metavar="TAR")
    args = parser.parse_args()
    archives = {"windows-x86_64": args.windows, "linux-x86_64": args.linux}
    archives = {target: path for target, path in archives.items() if path}
    if not archives:
        parser.error("name at least one archive")
    try:
        found = {target: package(target, path) for target, path in archives.items()}
    except (Refused, OSError, tarfile.TarError, zipfile.BadZipFile) as error:
        sys.exit(f"season-inventory: {error}")
    json.dump({"targets": found}, sys.stdout, indent=2)
    print()


def package(target: str, path: str) -> dict:
    """What a release says about one system's package."""
    rules = TARGETS[target]
    digest, size = hash_all(open(path, "rb"))
    read = read_zip if rules["format"] == "zip" else read_tar
    files, folders = [], []
    for name, content_digest, length in read(path):
        if content_digest is None:
            folders.append(name.removesuffix("/"))
        else:
            files.append({
                "path": inside(name, rules["root"]),
                "content_sha256": content_digest,
                "unpacked_bytes": length,
            })
    files.sort(key=lambda file: file["path"])
    check(target, files, folders)
    return {
        "archive_format": rules["format"],
        "sha256": digest,
        "size_bytes": size,
        "unpacked_size_bytes": sum(file["unpacked_bytes"] for file in files),
        "files": files,
    }


def hash_all(source) -> tuple[str, int]:
    digest, size = hashlib.sha256(), 0
    with source:
        while chunk := source.read(CHUNK):
            digest.update(chunk)
            size += len(chunk)
    return digest.hexdigest(), size


def read_zip(path: str):
    with zipfile.ZipFile(path) as archive:
        for entry in archive.infolist():
            kind = stat.S_IFMT(entry.external_attr >> 16)
            if entry.is_dir():
                if kind not in (0, stat.S_IFDIR) or entry.external_attr & 0x400 or entry.file_size:
                    raise Refused(f"not a plain folder: {entry.filename!r}")
                yield entry.filename, None, 0
                continue
            if kind not in (0, stat.S_IFREG) or entry.external_attr & 0x410:
                raise Refused(f"not a plain file: {entry.filename!r}")
            if entry.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                raise Refused(f"packed in a way the launcher can't read: {entry.filename!r}")
            digest, size = hash_all(archive.open(entry))
            yield entry.filename, digest, size


def read_tar(path: str):
    # "r:" takes no compressed TAR; neither does the launcher.
    with tarfile.open(path, "r:") as archive:
        for entry in archive:
            if unknown := set(entry.pax_headers) - PAX:
                raise Refused(f"unknown records {sorted(unknown)}: {entry.name!r}")
            if entry.isdir():
                if entry.size:
                    raise Refused(f"not a plain folder: {entry.name!r}")
                yield entry.name, None, 0
                continue
            if entry.type not in (tarfile.REGTYPE, tarfile.AREGTYPE):
                raise Refused(f"not a plain file: {entry.name!r}")
            digest, size = hash_all(archive.extractfile(entry))
            yield entry.name, digest, size


def inside(name: str, root: str) -> str:
    """`name` without the package's own folder."""
    if not name.startswith(root + "/"):
        raise Refused(f"not in the folder {root}: {name!r}")
    return name[len(root) + 1 :]


def check(target: str, files: list[dict], folders=()) -> None:
    rules = TARGETS[target]
    sizes = {file["path"]: file["unpacked_bytes"] for file in files}
    spelled = {}
    for path in (file["path"] for file in files):
        if len(path) > MAX_PATH or not all(map(is_plain, path.split("/"))):
            raise Refused(f"not a path the launcher takes: {path!r}")
        parts = path.split("/")
        for end in range(1, len(parts) + 1):
            entry = ("/".join(parts[:end]), end == len(parts))
            before = spelled.setdefault(entry[0].lower(), entry)
            if before != entry or (entry[1] and before is not entry):
                raise Refused(f"the same on Windows: {before[0]!r} and {entry[0]!r}")
        pak = path.lower()
        if pak.endswith(".pak") and not pak.startswith("engine/binaries/") and path not in rules["paks"]:
            raise Refused(f"game content of another kind: {path!r}")
    # Match unpack.rs Matcher::folder. Directory entries are optional, but
    # each must be the root or an exact ancestor of a listed file, once.
    root = rules["root"]
    allowed = {root}
    allowed.update(f"{root}/{path}" for path, is_file in spelled.values() if not is_file)
    for folder in folders:
        if folder not in allowed:
            raise Refused(f"unexpected or duplicate folder: {folder!r}")
        allowed.remove(folder)
    for path in rules["needs"] + rules["paks"]:
        if not sizes.get(path):
            raise Refused(f"missing or empty: {path!r}")
    if sum(sizes.values()) > MAX_TOTAL:
        raise Refused("larger than any release can be")


def is_plain(name: str) -> bool:
    return bool(name) and bool(NAME.fullmatch(name)) and not BAD_NAME.search(name) and not DEVICE.fullmatch(name)


if __name__ == "__main__":
    main()
