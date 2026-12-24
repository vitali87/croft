"""Unit tests for scripts/macos_pgo_train.py (macOS PGO harness & Mach-O verifier)."""

from __future__ import annotations

import argparse
import os
import shutil
import sqlite3
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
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
            "workspace_ws",
            "large_rs",
            "large_cs",
            "large_cpp",
            "large_py",
            "large_ts",
            "large_json",
            "large_go",
            "large_md",
            "sqlite",
            "csv",
            "svg",
            "tgz",
        }
        self.assertEqual(set(fx.keys()), expected)
        self.assertTrue(os.path.isdir(fx["empty_ws"]))
        self.assertTrue(os.path.isdir(fx["workspace_ws"]))
        self.assertTrue(os.path.isfile(os.path.join(fx["workspace_ws"], "src", "app.py")))
        # Reference files must be copied into tmp rather than pointing into repo
        for key in ("large_rs", "large_md", "large_py", "large_ts", "large_json", "large_go"):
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

    def test_edit_and_undo_and_workspace_keys_have_clean_exit_guards(self) -> None:
        # Never place bare Esc immediately before an ANSI escape sequence:
        # under slow frames `b"\x1b"` + `b"\x1b[6~"` coalesces into Alt+Esc
        # followed by literal `[6~`, dirtying the buffer and blocking Ctrl+Q.
        for name, seq in (
            ("INTERACTIVE_KEYS", mpt.INTERACTIVE_KEYS),
            ("EDIT_AND_UNDO_KEYS", mpt.EDIT_AND_UNDO_KEYS),
            ("WORKSPACE_KEYS", mpt.WORKSPACE_KEYS),
        ):
            for prev, nxt in zip(seq, seq[1:]):
                self.assertFalse(
                    prev == b"\x1b" and nxt.startswith(b"\x1b"),
                    f"{name} has bare Esc directly before {nxt!r}",
                )
        # Undo burst must exceed the number of typed edit characters so the
        # buffer returns to clean/unmodified even without undo coalescing.
        self.assertGreaterEqual(mpt.EDIT_AND_UNDO_KEYS.count(b"\x1a"), 5)
        self.assertEqual(mpt.EDIT_AND_UNDO_KEYS[-1], b"\x1b")
        self.assertEqual(mpt.WORKSPACE_KEYS.count(b"\x0a"), 3)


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


class TrainValidation(unittest.TestCase):
    def _make_train_env(self) -> tuple[str, argparse.Namespace, str]:
        tmp = tempfile.mkdtemp(prefix="croft-train-val-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        fake_bin = os.path.join(tmp, "croft")
        Path(fake_bin).write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        os.chmod(fake_bin, stat.S_IRWXU)
        fake_profdata = os.path.join(tmp, "llvm-profdata")
        Path(fake_profdata).write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        os.chmod(fake_profdata, stat.S_IRWXU)
        out_path = os.path.join(tmp, "out", "merged.profdata")
        args = argparse.Namespace(
            binary=fake_bin,
            output=out_path,
            cli_output=None,
            work_dir=os.path.join(tmp, "work"),
            repo_root=str(ROOT),
            llvm_profdata=fake_profdata,
        )
        return tmp, args, fake_profdata

    def test_cmd_train_fails_on_nonzero_tui_exit_without_merging(self) -> None:
        _, args, _ = self._make_train_env()
        tui_calls = 0

        def fake_cli(binary, argv, prof_dir, stdin_bytes=None):
            Path(prof_dir, "cli-1-1.profraw").write_bytes(b"cli-prof")

        def fake_tui(binary, target, extra_args, prof_dir, keys=None, timeout_s=12.0):
            nonlocal tui_calls
            tui_calls += 1
            Path(prof_dir, f"tui-{tui_calls}.profraw").write_bytes(b"tui-prof")
            # First workload succeeds; second fails with non-zero exit.
            return 0 if tui_calls == 1 else -15

        with (
            mock.patch.object(mpt, "run_cli_workload", side_effect=fake_cli),
            mock.patch.object(mpt, "run_tui_workload", side_effect=fake_tui),
            mock.patch.object(mpt.subprocess, "run") as mock_run,
        ):
            rc = mpt.cmd_train(args)

        self.assertEqual(rc, 1)
        mock_run.assert_not_called()

    def test_cmd_train_fails_when_any_tui_workload_misses_profraw(self) -> None:
        _, args, _ = self._make_train_env()
        tui_calls = 0

        def fake_cli(binary, argv, prof_dir, stdin_bytes=None):
            Path(prof_dir, "cli-1-1.profraw").write_bytes(b"cli-prof")

        def fake_tui(binary, target, extra_args, prof_dir, keys=None, timeout_s=12.0):
            nonlocal tui_calls
            tui_calls += 1
            if tui_calls == 1:
                Path(prof_dir, "tui-1.profraw").write_bytes(b"tui-prof")
            else:
                # Second workload writes only an empty profraw file.
                Path(prof_dir, "tui-2.profraw").write_bytes(b"")
            return 0

        with (
            mock.patch.object(mpt, "run_cli_workload", side_effect=fake_cli),
            mock.patch.object(mpt, "run_tui_workload", side_effect=fake_tui),
            mock.patch.object(mpt.subprocess, "run") as mock_run,
        ):
            rc = mpt.cmd_train(args)

        self.assertEqual(rc, 1)
        mock_run.assert_not_called()

    def test_cmd_train_fails_on_cli_error(self) -> None:
        _, args, _ = self._make_train_env()

        def fake_cli(binary, argv, prof_dir, stdin_bytes=None):
            raise subprocess.CalledProcessError(2, [binary, *argv])

        with (
            mock.patch.object(mpt, "run_cli_workload", side_effect=fake_cli),
            mock.patch.object(mpt.subprocess, "run") as mock_run,
        ):
            rc = mpt.cmd_train(args)

        self.assertEqual(rc, 1)
        mock_run.assert_not_called()

    def test_cmd_train_succeeds_and_merges_all_workloads(self) -> None:
        _, args, fake_profdata = self._make_train_env()

        def fake_cli(binary, argv, prof_dir, stdin_bytes=None):
            Path(prof_dir, "cli.profraw").write_bytes(b"cli-prof")

        def fake_tui(binary, target, extra_args, prof_dir, keys=None, timeout_s=12.0):
            Path(prof_dir, "tui.profraw").write_bytes(b"tui-prof")
            return 0

        def fake_merge(cmd, check=False):
            self.assertEqual(cmd[0], fake_profdata)
            self.assertEqual(cmd[1:3], ["merge", "-o"])
            # 5 CLI + 15 TUI profraw inputs
            self.assertEqual(len(cmd) - 4, 20)
            Path(cmd[3]).write_bytes(b"merged-profdata")
            return subprocess.CompletedProcess(cmd, 0)

        with (
            mock.patch.object(mpt, "run_cli_workload", side_effect=fake_cli),
            mock.patch.object(mpt, "run_tui_workload", side_effect=fake_tui),
            mock.patch.object(mpt.subprocess, "run", side_effect=fake_merge),
        ):
            rc = mpt.cmd_train(args)

        self.assertEqual(rc, 0)
        self.assertTrue(os.path.isfile(args.output))

    def test_run_tui_workload_exits_quiet_tui_without_hitting_timeout(self) -> None:
        tmp = tempfile.mkdtemp(prefix="croft-quiet-tui-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        prof_dir = os.path.join(tmp, "prof")
        os.makedirs(prof_dir, exist_ok=True)
        fake_tui = os.path.join(tmp, "quiet-tui")
        # Mimic a TUI that paints its initial frame (>512 bytes) in <0.35s,
        # goes quiet, swallows the first Ctrl+Q to dismiss a first-run message
        # card (like UNSUPPORTED TERMINAL under xterm-256color), and exits
        # cleanly on the follow-up Ctrl+Q.
        Path(fake_tui).write_text(
            "#!/usr/bin/env python3\n"
            "import sys, termios, tty\n"
            "fd = sys.stdin.fileno()\n"
            "old = termios.tcgetattr(fd)\n"
            "try:\n"
            "    tty.setraw(fd)\n"
            "    sys.stdout.buffer.write(b'X' * 1024)\n"
            "    sys.stdout.buffer.flush()\n"
            "    ctrl_q = 0\n"
            "    while True:\n"
            "        ch = sys.stdin.buffer.read(1)\n"
            "        if not ch:\n"
            "            break\n"
            "        if ch == b'\\x11':\n"
            "            ctrl_q += 1\n"
            "            if ctrl_q >= 2:\n"
            "                break\n"
            "finally:\n"
            "    termios.tcsetattr(fd, termios.TCSADRAIN, old)\n",
            encoding="utf-8",
        )
        os.chmod(fake_tui, stat.S_IRWXU)

        t0 = time.monotonic()
        rc = mpt.run_tui_workload(
            fake_tui,
            tmp,
            [],
            prof_dir,
            keys=None,
            timeout_s=8.0,
        )
        elapsed = time.monotonic() - t0
        self.assertEqual(rc, 0)
        self.assertLess(
            elapsed,
            3.0,
            f"quiet TUI stalled until timeout ({elapsed:.2f}s)",
        )


if __name__ == "__main__":
    unittest.main()
