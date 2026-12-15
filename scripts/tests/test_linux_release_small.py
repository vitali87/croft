"""Unit tests for the Linux small-release pipeline scripts."""

from __future__ import annotations

import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import converge_tiers as ct  # noqa: E402

SCRIPT = ROOT / "scripts" / "build_release_small.sh"


def parse_kv(stdout: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


class LinuxReleaseSmallScript(unittest.TestCase):
    def test_bash_syntax_is_valid(self) -> None:
        r = subprocess.run(["bash", "-n", str(SCRIPT)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_scroll_keys_are_non_mutating_escape_sequences(self) -> None:
        self.assertGreaterEqual(len(ct.SCROLL_KEYS), 10)
        self.assertNotIn(b"j", ct.SCROLL_KEYS)
        for key in ct.SCROLL_KEYS:
            self.assertTrue(
                key.startswith(b"\x1b["),
                f"expected ANSI navigation escape sequence, got {key!r}",
            )

    def test_build_script_uses_shared_scroll_keys_and_not_printable_j(self) -> None:
        text = SCRIPT.read_text(encoding="utf-8")
        self.assertIn("ct.SCROLL_KEYS", text)
        self.assertNotIn('b"j"', text)
        self.assertNotIn("b'j'", text)

    def test_print_flags_includes_pgso_merge_functions_and_lld_icf(self) -> None:
        r = subprocess.run(
            ["bash", str(SCRIPT), "--print-flags"],
            capture_output=True,
            text=True,
            check=True,
        )
        kv = parse_kv(r.stdout)
        self.assertEqual(kv["TARGET"], "x86_64-unknown-linux-gnu")
        self.assertIn("-Cprofile-generate=", kv["PGO_GEN_RUSTFLAGS"])
        use = kv["PGO_USE_RUSTFLAGS"]
        self.assertIn("-Cllvm-args=-pgso=true", use)
        self.assertIn("-Cllvm-args=-enable-merge-functions=true", use)
        self.assertIn("-Clink-arg=-Wl,--icf=all", use)
        self.assertIn("-Clink-arg=-fuse-ld=lld", use)


if __name__ == "__main__":
    unittest.main()
