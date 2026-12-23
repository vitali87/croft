"""Unit tests for scripts/build_release_linux_musl.sh and release.yml musl PGO wiring."""

from __future__ import annotations

import os
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "build_release_linux_musl.sh"


def parse_kv(stdout: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


class BuildReleaseLinuxMuslScript(unittest.TestCase):
    def run_print_flags(
        self,
        *args: str,
        extra_env: dict[str, str] | None = None,
    ) -> dict[str, str]:
        env = os.environ.copy()
        env.setdefault("HOST_TRIPLE_OVERRIDE", "x86_64-unknown-linux-gnu")
        if extra_env:
            env.update(extra_env)
        r = subprocess.run(
            ["bash", str(SCRIPT), "--print-flags", *args],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        return parse_kv(r.stdout)

    def test_bash_syntax_is_valid(self) -> None:
        r = subprocess.run(["bash", "-n", str(SCRIPT)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_x86_64_musl_flags_include_pgo_pgso_and_merge_functions(self) -> None:
        kv = self.run_print_flags("--target", "x86_64-unknown-linux-musl")
        self.assertEqual(kv["TARGET"], "x86_64-unknown-linux-musl")
        self.assertEqual(kv["HOST_TRIPLE"], "x86_64-unknown-linux-gnu")
        self.assertIn("-Cprofile-generate=", kv["PGO_GEN_RUSTFLAGS"])

        use = kv["PGO_USE_RUSTFLAGS"]
        for expected in (
            "-Cprofile-use=",
            "-Cllvm-args=-no-pgo-warn-mismatch",
            "-Cllvm-args=-pgso=true",
            "-Cllvm-args=-pgso-cutoff-instr-prof=990000",
            "-Cllvm-args=-hot-callsite-threshold=400",
            "-Cllvm-args=-locally-hot-callsite-threshold=225",
            "-Cllvm-args=-inline-threshold=100",
            "-Cllvm-args=-inlinehint-threshold=175",
            "-Cllvm-args=-enable-merge-functions=true",
        ):
            self.assertIn(expected, use)

    def test_aarch64_musl_target_is_accepted(self) -> None:
        kv = self.run_print_flags("--target", "aarch64-unknown-linux-musl")
        self.assertEqual(kv["TARGET"], "aarch64-unknown-linux-musl")
        self.assertIn("-Cllvm-args=-no-pgo-warn-mismatch", kv["PGO_USE_RUSTFLAGS"])

    def test_rejects_non_musl_target(self) -> None:
        r = subprocess.run(
            ["bash", str(SCRIPT), "--print-flags", "--target", "x86_64-unknown-linux-gnu"],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("unsupported Linux musl target", r.stderr)


class ReleaseWorkflowLinuxMuslIntegration(unittest.TestCase):
    def test_release_workflow_wires_linux_musl_pgo_pipeline(self) -> None:
        workflow = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
        self.assertIn("x86_64-unknown-linux-musl", workflow)
        self.assertIn("rustup component add llvm-tools", workflow)
        self.assertIn("scripts/build_release_linux_musl.sh", workflow)


if __name__ == "__main__":
    unittest.main()
