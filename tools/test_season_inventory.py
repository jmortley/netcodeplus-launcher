#!/usr/bin/env python3
"""Tests of tools/season-inventory.py. Run: python tools/test_season_inventory.py"""

import hashlib
import importlib.util
import io
import json
import pathlib
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile

HERE = pathlib.Path(__file__).resolve().parent
TOOL = HERE / "season-inventory.py"
SPEC = importlib.util.spec_from_file_location("inventory", TOOL)
inventory = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(inventory)

WINDOWS, LINUX = inventory.TARGETS


def game(target: str) -> dict[str, bytes]:
    rules = inventory.TARGETS[target]
    names = [*rules["needs"], *rules["paks"], "Engine/Binaries/ThirdParty/CEF3/en-US.pak"]
    files = {name: f"{name} {target}".encode() * 50 for name in names}
    return files | {"With a space/empty.txt": b"", "Engine/" + "long" * 40 + ".txt": b"x"}


def pack(target: str, files: dict[str, bytes], path: pathlib.Path, folders=()) -> str:
    root = inventory.TARGETS[target]["root"]
    if target == WINDOWS:
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for name in folders:
                archive.writestr(name + "/", b"")
            for name, content in files.items():
                archive.writestr(f"{root}/{name}", content)
    else:
        with tarfile.open(path, "w", format=tarfile.PAX_FORMAT) as archive:
            for name in folders:
                folder = tarfile.TarInfo(name)
                folder.type = tarfile.DIRTYPE
                archive.addfile(folder)
            for name, content in files.items():
                entry = tarfile.TarInfo(f"{root}/{name}")
                entry.size = len(content)
                archive.addfile(entry, io.BytesIO(content))
    return str(path)


class Inventory(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = pathlib.Path(folder.name)

    def of(self, target, files, **more):
        return inventory.package(target, pack(target, files, self.folder / "archive", **more))

    def refused(self, target, files):
        with self.assertRaises(inventory.Refused):
            self.of(target, files)

    def test_every_file_is_listed_as_it_will_be_on_the_drive(self):
        for target in (WINDOWS, LINUX):
            root = inventory.TARGETS[target]["root"]
            for folders in ((), (root, root + "/Engine", root + "/Engine/Binaries")):
                files = game(target)
                found = self.of(target, files, folders=folders)
                archive = (self.folder / "archive").read_bytes()
                self.assertEqual(found["sha256"], hashlib.sha256(archive).hexdigest())
                self.assertEqual(found["size_bytes"], len(archive))
                self.assertEqual(found["unpacked_size_bytes"], sum(map(len, files.values())))
                listed = {f["path"]: (f["content_sha256"], f["unpacked_bytes"]) for f in found["files"]}
                expected = {n: (hashlib.sha256(c).hexdigest(), len(c)) for n, c in files.items()}
                self.assertEqual(listed, expected)
                self.assertEqual([f["path"] for f in found["files"]], sorted(files))
                # Nothing but the archive may look like something to download.
                for file in found["files"]:
                    self.assertEqual(set(file), {"path", "content_sha256", "unpacked_bytes"})

    def test_explicit_folders_must_match_the_launcher_file_tree(self):
        for target in (WINDOWS, LINUX):
            root = inventory.TARGETS[target]["root"]
            for folder in ("AnotherRoot", root + "/Empty", root + "/engine", root + "/With a space/empty.txt"):
                with self.subTest(target=target, folder=folder), self.assertRaises(inventory.Refused):
                    self.of(target, game(target), folders=(folder,))
        linux_root = inventory.TARGETS[LINUX]["root"]
        with self.assertRaises(inventory.Refused):
            self.of(LINUX, game(LINUX), folders=(linux_root, linux_root))

    def test_folder_entries_must_be_empty_directories(self):
        path = self.folder / "archive"
        for target in (WINDOWS, LINUX):
            pack(target, game(target), path)
            folder = inventory.TARGETS[target]["root"] + "/Engine/"
            if target == WINDOWS:
                with zipfile.ZipFile(path, "a") as archive:
                    archive.writestr(folder, b"x")
            else:
                with tarfile.open(path, "a") as archive:
                    entry = tarfile.TarInfo(folder)
                    entry.type, entry.size = tarfile.DIRTYPE, 1
                    archive.addfile(entry, io.BytesIO(b"x"))
            with self.subTest(target=target), self.assertRaises(inventory.Refused):
                inventory.package(target, str(path))

    def test_what_the_launcher_would_refuse(self):
        for target in (WINDOWS, LINUX):
            for needed in inventory.TARGETS[target]["needs"] + inventory.TARGETS[target]["paks"]:
                files = game(target)
                self.refused(target, files | {needed: b""})
                del files[needed]
                self.refused(target, files)
            for name in [
                "../up.txt", "a//b", "a/./b", "C:/a", "a:b", "nul", "Com1.txt", "a./b", " a", "a ",
                "LONGNA~1.TXT", "a\u00e9", "a/" + "b" * 239, "engine/other.txt", "PLAY.SH", "Play.sh/a",
                "UnrealTournament/Content/Paks/other.PAK",
            ]:
                with self.subTest(target=target, name=name):
                    self.refused(target, {"Play.sh": b"x"} | game(target) | {name: b"x"})

    def test_other_archives(self):
        path = self.folder / "archive"
        with tarfile.open(path, "w") as archive:
            link = tarfile.TarInfo("UT4-Season6-Linux/a")
            link.type, link.linkname = tarfile.SYMTYPE, "b"
            archive.addfile(link)
        with self.assertRaises(inventory.Refused):
            inventory.package(LINUX, str(path))
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("Another-Folder/a", b"x")
        with self.assertRaises(inventory.Refused):
            inventory.package(WINDOWS, str(path))

    def test_the_command(self):
        archives = {}
        for target in (WINDOWS, LINUX):
            archives[target] = pack(target, game(target), self.folder / target)
        def run(*arguments):
            return subprocess.run([sys.executable, str(TOOL), *arguments], capture_output=True, text=True)
        both = run("--linux", archives[LINUX], "--windows", archives[WINDOWS])
        self.assertEqual((both.returncode, both.stderr), (0, ""))
        found = json.loads(both.stdout)["targets"]
        self.assertEqual(list(found), [WINDOWS, LINUX])
        self.assertEqual(list(json.loads(run("--linux", archives[LINUX]).stdout)["targets"]), [LINUX])
        for bad in ([], ["--windows", archives[LINUX]], ["--linux", archives[WINDOWS]], ["--linux", "no"]):
            result = run(*bad)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
