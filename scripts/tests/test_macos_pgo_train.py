"""Unit tests for scripts/macos_pgo_train.py (macOS PGO harness & Mach-O verifier)."""

from __future__ import annotations

import os
import shutil
import sqlite3
import stat
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import macos_pgo_train as mpt  # noqa: E402


SAMPLE_OTOOL_L = """\
croft:
Load command 0
      cmd LC_SEGMENT_64
  cmdsize 72
  segname __PAGEZERO
   vmsize 0x0000000100000000
 filesize 0
Load command 1
      cmd LC_SEGMENT_64
  cmdsize 712
  segname __TEXT
   vmsize 0x00000001780000
 filesize 24641536
  sectname __text
   segname __TEXT
      size 0x00000000010d1000
  sectname __eh_frame
   segname __TEXT
      size 0x0000000000160000
Load command 4
      cmd LC_SEGMENT_64
  cmdsize 72
  segname __LINKEDIT
   vmsize 0x00000000034000
 filesize 203776
Load command 5
      cmd LC_DYLD_CHAINED_FIXUPS
  cmdsize 16
 datasize 6968
Load command 6
      cmd LC_DYLD_EXPORTS_TRIE
  cmdsize 16
 datasize 0
Load command 15
      cmd LC_CODE_SIGNATURE
  cmdsize 16
 datasize 50070
"""

SAMPLE_OTOOL_BIG_L = """\
croft:
\t/usr/lib/libobjc.A.dylib (compatibility version 1.0.0, current version 228.0.0)
\t/System/Library/Frameworks/AppKit.framework/Versions/C/AppKit (compatibility version 45.0.0)
\t/System/Library/Frameworks/Foundation.framework/Versions/C/Foundation (compatibility version 300.0.0)
\t/System/Library/Frameworks/Security.framework/Versions/A/Security (compatibility version 1.0.0)
\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)
"""


class Fixtures(unittest.TestCase):
    def test_make_fixtures_creates_all_expected_workloads(self) -> None:
        tmp = tempfile.mkdtemp(prefix="croft-mpt-test-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        fx = mpt.make_fixtures(tmp, ROOT)

        expected = {
            "empty_ws",
            "large_rs",
            "large_cs",
            "large_cpp",
            "large_md",
            "sqlite",
            "csv",
            "svg",
            "tgz",
        }
        self.assertEqual(set(fx.keys()), expected)
        self.assertTrue(os.path.isdir(fx["empty_ws"]))
        # Reference files must be copied into tmp rather than pointing into repo
        for key in ("large_rs", "large_md"):
            self.assertTrue(fx[key].startswith(tmp), f"{key} should live inside temp dir")
            self.assertGreater(os.path.getsize(fx[key]), 1000)

        conn = sqlite3.connect(fx["sqlite"])
        try:
            count = conn.execute("SELECT COUNT(*) FROM items").fetchone()[0]
        finally:
            conn.close()
        self.assertEqual(count, 2000)

        with tarfile.open(fx["tgz"], "r:gz") as tf:
            self.assertEqual(len(tf.getnames()), 500)

    def test_scroll_keys_are_non_mutating_navigation_sequences(self) -> None:
        # Must not contain printable ASCII bytes like b"j" that edit buffers in
        # VS Code mode and block clean Ctrl+Q exit during PGO training.
        for key in mpt.SCROLL_KEYS:
            self.assertTrue(
                key.startswith(b"\x1b["),
                f"expected ANSI navigation sequence, got {key!r}",
            )


class MachoParsing(unittest.TestCase):
    def test_parse_macho_sections_and_export_trie(self) -> None:
        secs = mpt.parse_macho_sections(SAMPLE_OTOOL_L)
        self.assertEqual(secs["SEG:__TEXT"], 24641536)
        self.assertEqual(secs["__TEXT,__text"], 0x10D1000)
        self.assertEqual(secs["__TEXT,__eh_frame"], 0x160000)
        self.assertEqual(secs["SEG:__LINKEDIT"], 203776)
        self.assertEqual(secs["LINKEDIT:LC_DYLD_CHAINED_FIXUPS"], 6968)
        self.assertEqual(secs["LINKEDIT:LC_CODE_SIGNATURE"], 50070)
        self.assertEqual(mpt.export_trie_bytes(secs), 0)

    def test_export_trie_bytes_handles_classic_dyld_info(self) -> None:
        classic = "  cmd LC_DYLD_INFO_ONLY\n  export_size 1019392\n"
        secs = mpt.parse_macho_sections(classic)
        self.assertEqual(mpt.export_trie_bytes(secs), 1019392)

    def test_parse_linked_dylibs_and_required_frameworks(self) -> None:
        dylibs = mpt.parse_linked_dylibs(SAMPLE_OTOOL_BIG_L)
        self.assertEqual(len(dylibs), 5)
        self.assertEqual(
            mpt.check_required_frameworks(dylibs, ["AppKit", "Foundation"]), []
        )
        errs = mpt.check_required_frameworks(dylibs, ["AppKit", "CoreAudio"])
        self.assertEqual(len(errs), 1)
        self.assertIn("CoreAudio.framework", errs[0])

    def test_check_codesign_flags_enforces_hardened_runtime(self) -> None:
        good = "CodeDirectory v=20500 size=50070 flags=0x10002(adhoc,runtime) hashes=1558+2"
        self.assertEqual(mpt.check_codesign_flags(good, require_hardened_runtime=True), [])

        no_rt = "CodeDirectory v=20400 size=262904 flags=0x20002(adhoc,linker-signed) hashes=8212+0"
        self.assertEqual(mpt.check_codesign_flags(no_rt, require_hardened_runtime=False), [])
        errs = mpt.check_codesign_flags(no_rt, require_hardened_runtime=True)
        self.assertEqual(len(errs), 1)
        self.assertIn("Hardened Runtime", errs[0])

    def test_arch_patterns_distinguish_arm64_and_x86_64(self) -> None:
        arm_file = "croft: Mach-O 64-bit executable arm64"
        x64_file = "croft: Mach-O 64-bit executable x86_64"
        self.assertTrue(mpt.ARCH_FILE_PATTERNS["aarch64-apple-darwin"].search(arm_file))
        self.assertIsNone(mpt.ARCH_FILE_PATTERNS["aarch64-apple-darwin"].search(x64_file))
        self.assertTrue(mpt.ARCH_FILE_PATTERNS["x86_64-apple-darwin"].search(x64_file))
        self.assertIsNone(mpt.ARCH_FILE_PATTERNS["x86_64-apple-darwin"].search(arm_file))


class Helpers(unittest.TestCase):
    def test_safe_write_handles_closed_fd(self) -> None:
        r_fd, w_fd = os.pipe()
        os.close(r_fd)
        os.close(w_fd)
        self.assertFalse(mpt.safe_write(w_fd, b"\x11"))

    def test_find_llvm_profdata_prefers_explicit_executable(self) -> None:
        tmp = tempfile.mkdtemp(prefix="croft-profdata-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        fake = os.path.join(tmp, "llvm-profdata")
        Path(fake).write_text("#!/bin/sh\n", encoding="utf-8")
        os.chmod(fake, stat.S_IRWXU)
        self.assertEqual(mpt.find_llvm_profdata(explicit=fake), fake)

    def test_find_llvm_profdata_falls_back_to_xcrun(self) -> None:
        tmp = tempfile.mkdtemp(prefix="croft-xcrun-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        fake = os.path.join(tmp, "llvm-profdata")
        Path(fake).write_text("#!/bin/sh\n", encoding="utf-8")
        os.chmod(fake, stat.S_IRWXU)

        def fake_check_output(cmd, **kwargs):
            if cmd[0] == "rustc":
                raise OSError("no rustc")
            if cmd[:2] == ["xcrun", "--find"]:
                return fake + "\n"
            raise AssertionError(f"unexpected cmd: {cmd}")

        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("LLVM_PROFDATA", None)
            with mock.patch.object(mpt.subprocess, "check_output", side_effect=fake_check_output):
                self.assertEqual(mpt.find_llvm_profdata(), fake)


if __name__ == "__main__":
    unittest.main()
