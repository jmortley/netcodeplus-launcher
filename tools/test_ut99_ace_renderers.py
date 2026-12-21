#!/usr/bin/env python3
"""Tests of tools/ut99-ace-renderers.py. Run: python3 tools/test_ut99_ace_renderers.py"""

import importlib.util
import pathlib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("ace", HERE / "ut99-ace-renderers.py")
ace = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ace)

# Exact lines of ACEFileList-OpenSSL.txt (tabs as in the list).
LINES = [
    "VULKANDRV.SO\t\t\t\t5019840\t\t\tCB1E95696102B1E7B2521CFDDCCA0D2F\t\tUT v469e Linux amd64\n",
    "OPENGLDRV.SO\t\t\t\t605000\t\t\t7E745D25303C725514A61A610B677AD5\t\tUT v469e Linux amd64\n",
    "XOPENGLDRV.SO\t\t\t\t545800\t\t\t36AB25D0553DCCE69FE3E95D0B866DAE\t\tUT v469d Linux amd64\n",
    "XOPENGLDRV.SO\t\t\t\t454768\t\t\t8E03F16C37D598FD8A98026D36FDEBC0\t\tUT v469c Linux amd64\n",
    "OPENGLDRV.SO\t\t\t\t1314312\t\t\tC188918C197C512BD58D9E4149FCA31C\t\tUT v469b Linux x86\n",
    "D3D11DRV.DLL\t\t\t\t337920\t\t\t616E57D115BA052F2FB64B2F309BBF65\t\tUT v469f - RC7 - 64-bit\n",
    "OPENGLDRV.SO\t\t\t\t642552\t\t\t75B40B28BFC7E3A11A9B3E4CDD09410E\t\tUT v469f - RC7 - Linux amd64\n",
    "D3D9DRV.DLL\t\t\t\t200000\t\t\t0123456789ABCDEF0123456789ABCDEF\t\tUT v469d Release\n",
    "OPENGLDRV.SO\t\t\t\t1\t\t\t0123456789ABCDEF0123456789ABCDEF\t\tUT v469a Linux x86\n",
    "IPDRV.SO\t\t\t\t1\t\t\t0123456789ABCDEF0123456789ABCDEF\t\tUT v469e Linux amd64\n",
]


def entries(lines):
    """(file, md5, ident, platform, arch, profile) per known build."""
    return [(f, md5, ident, p, a, prof) for _, f, _, md5, ident, p, a, prof in ace.rows(lines)]


class Table(unittest.TestCase):
    def test_linux_releases_without_the_word_release_are_kept(self):
        got = entries(LINES)
        self.assertIn(
            ("VULKANDRV.SO", "cb1e95696102b1e7b2521cfddcca0d2f", "UT v469e Linux amd64", "Linux", "X64", "Rc7"),
            got,
        )
        self.assertIn(
            ("OPENGLDRV.SO", "7e745d25303c725514a61a610b677ad5", "UT v469e Linux amd64", "Linux", "X64", "OpenGlPre469f"),
            got,
        )
        self.assertIn(
            ("OPENGLDRV.SO", "c188918c197c512bd58d9e4149fca31c", "UT v469b Linux x86", "Linux", "X86", "OpenGlPre469f"),
            got,
        )
        self.assertIn(
            ("XOPENGLDRV.SO", "36ab25d0553dcce69fe3e95d0b866dae", "UT v469d Linux amd64", "Linux", "X64", "Rc7"),
            got,
        )

    def test_restrictions_stay(self):
        idents = [e[2] for e in entries(LINES)]
        # XOpenGL of 469c, anything of 469a, and non-renderers stay out.
        self.assertNotIn("UT v469c Linux amd64", idents)
        self.assertNotIn("UT v469a Linux x86", idents)
        self.assertFalse(any(e[0] == "IPDRV.SO" for e in entries(LINES)))
        self.assertEqual(len(idents), 7)

    def test_profiles(self):
        got = {(e[0], e[2]): e[5] for e in entries(LINES)}
        self.assertEqual(got[("D3D9DRV.DLL", "UT v469d Release")], "D3d9Pre469e")
        self.assertEqual(got[("D3D11DRV.DLL", "UT v469f - RC7 - 64-bit")], "Rc7")

    def test_469f_release_candidates_only_up_to_the_newest_checked(self):
        lines = [
            "D3D11DRV.DLL\t\t\t337920\t\t\tC8CE59A966C79355BC5DBF4B19EB3049\t\tUT v469f - RC8 - 64-bit\n",
            "VULKANDRV.SO\t\t\t5071464\t\t\t0CA5FA2F6BFB4BBA3DC67957188A79B7\t\tUT v469f - RC8 - Linux amd64\n",
            "D3D11DRV.DLL\t\t\t1\t\t\t0123456789ABCDEF0123456789ABCDEF\t\tUT v469f - RC9 - 64-bit\n",
        ]
        got = {(e[0], e[2]): e[5] for e in entries(lines)}
        self.assertEqual(
            got,
            {
                ("D3D11DRV.DLL", "UT v469f - RC8 - 64-bit"): "Rc7",
                ("VULKANDRV.SO", "UT v469f - RC8 - Linux amd64"): "Rc7",
            },
        )

    def test_a_64_bit_windows_build_before_469f_is_refused(self):
        with self.assertRaises(ValueError):
            ace.table(["D3D9DRV.DLL\t1\t0123456789ABCDEF0123456789ABCDEF\tUT v469e - RC2 - 64-bit\n"])


if __name__ == "__main__":
    unittest.main()
