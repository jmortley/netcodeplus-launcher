#!/usr/bin/env python3
"""Tests of tools/ut99-igplus-settings.py. Run: python3 tools/test_ut99_igplus_settings.py

With FRAGMATH_PRESET_DIR set to a FragMath checkout's launcher/ut99/preset, the
committed table is also checked against the list there."""

import importlib.util
import os
import pathlib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("igplus", HERE / "ut99-igplus-settings.py")
igplus = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(igplus)
TABLE = HERE.parent / "crates" / "host" / "src" / "ut99" / "import" / "igplus.rs"

OLD = "master-de5f9fd2"
NEW = "next-netcode-446c3973"
# Lines of FragMath's igplus-client-settings.txt as its preset tool writes them.
LINES = [
    "# InstaGibPlus client settings: every config variable of ClientSettings, which InstaGibPlus\n",
    "\n",
    f"build {OLD} de5f9fd20e08ba8e123aac5a1cf8f24feeba4150\n",
    f"build {NEW} 446c3973b7ba93869e1d50dc09cdd0bf52eca6fc\n",
    "\n",
    f"{OLD},{NEW} bool bInitialized=False\n",
    f"{OLD},{NEW} EHitSoundSource(HSSRC_Server,HSSRC_Client) HitSoundSource=HSSRC_Server\n",
    f"{NEW} EHeadshotSource(HDSRC_Server,HDSRC_Client) HeadshotSource=HDSRC_Server\n",
    f"{OLD},{NEW} string sHitSound[0]=\n",
    f"{OLD},{NEW} string sHitSound[1]=\n",
    f"{NEW} CrosshairLayerDescr CrosshairLayers[0]=(Texture=\"\",bUse=False,Shape=0)\n",
    f"{OLD} CrosshairLayerDescr CrosshairLayers[0]=(Texture=\"\",bUse=False)\n",
    f"{NEW} CrosshairLayerDescr CrosshairLayers[1]=(Texture=\"\",bUse=False,Shape=0)\n",
    f"{NEW} CrosshairLayerDescr CrosshairLayers[2]=(Texture=\"\",bUse=False,Shape=0)\n",
    f"{OLD} CrosshairLayerDescr CrosshairLayers[1]=(Texture=\"\",bUse=False)\n",
    f"{OLD} EFraggerScopeChoice(FSC_None,FSC_Moveable,FSC_Static) FraggerScopeChoice=FSC_Moveable\n",
    f"{OLD} string DemoMask=%l_[%y_%m_%d_%t]_[%c]_%e\n",
]
S = igplus.Setting


class Rows(unittest.TestCase):
    def test_builds_keys_counts_and_members(self):
        builds, settings = igplus.rows(LINES)
        self.assertEqual(
            builds,
            [(OLD, "de5f9fd20e08ba8e123aac5a1cf8f24feeba4150"), (NEW, "446c3973b7ba93869e1d50dc09cdd0bf52eca6fc")],
        )
        self.assertEqual(
            settings,
            [
                S("bInitialized", (OLD, NEW), 1, ()),
                S("HitSoundSource", (OLD, NEW), 1, ("HSSRC_Server", "HSSRC_Client")),
                S("HeadshotSource", (NEW,), 1, ("HDSRC_Server", "HDSRC_Client")),
                S("sHitSound", (OLD, NEW), 2, ()),
                S("CrosshairLayers", (OLD,), 2, ()),
                S("CrosshairLayers", (NEW,), 3, ()),
                S("FraggerScopeChoice", (OLD,), 1, ("FSC_None", "FSC_Moveable", "FSC_Static")),
                S("DemoMask", (OLD,), 1, ()),
            ],
        )

    def test_members_that_differ_between_builds_are_two_variants(self):
        _, settings = igplus.rows(
            LINES[:4] + [f"{OLD} EMode(A,B) Mode=A\n", f"{NEW} EMode(A,B,C) Mode=A\n"]
        )
        self.assertEqual(settings, [S("Mode", (OLD,), 1, ("A", "B")), S("Mode", (NEW,), 1, ("A", "B", "C"))])

    def test_refusals(self):
        head = LINES[:4]
        cases = [
            (head + [f"{OLD} EHitSoundSource HitSoundSource=HSSRC_Server\n"], "names no enum members"),
            (head[2:3] + head[2:3], "once per build"),
            (["build x 123\n"], "once per build"),
            (head + ["nobuild bool b=False\n"], "not named on a 'build' line"),
            (head + [f"{OLD} bool\n"], "expected '<builds> <type> <key>=<default>'"),
            (head + [f"{OLD} EBad(A,) Bad=A\n"], "expected an enum type"),
            (head + [f"{OLD} bool b=False\n", f"{OLD} bool b=True\n"], "does not match"),
            (head + [f"{OLD} int a[0]=0\n", f"{OLD} int a=0\n"], "does not match"),
            (head + [f"{OLD} int a[0]=0\n", f"{OLD} int a[2]=0\n"], "not 0 to 1"),
            (head + [f"{OLD} bool b=False\n", f"{NEW} bool B=False\n"], "spelled b above"),
            (["# only a comment\n"], "names no build"),
        ]
        for lines, message in cases:
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                igplus.rows(lines)

    def test_long_member_lists_are_one_per_line(self):
        long = [f"{OLD},{NEW} E(" + ",".join(f"MEMBER_NUMBER_{i}" for i in range(8)) + ") Long=MEMBER_NUMBER_0\n"]
        text = igplus.table(LINES[:4] + long)
        self.assertTrue(all(len(line) <= igplus.MAX_WIDTH for line in text.splitlines()))
        self.assertIn('        members: &[\n            "MEMBER_NUMBER_0",\n', text)

    @unittest.skipUnless(os.environ.get("FRAGMATH_PRESET_DIR"), "needs FRAGMATH_PRESET_DIR")
    def test_the_committed_table_is_the_one_of_fragmaths_list(self):
        listed = pathlib.Path(os.environ["FRAGMATH_PRESET_DIR"]) / "igplus-client-settings.txt"
        with open(listed, encoding="ascii") as f:
            self.assertEqual(TABLE.read_text(encoding="ascii"), igplus.table(f))


if __name__ == "__main__":
    unittest.main()
