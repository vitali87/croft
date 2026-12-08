"""Unit tests for scripts/build_release_macos.sh flag selection and safety guards."""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "build_release_macos.sh"


def parse_kv(stdout: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


class BuildReleaseMacosScript(unittest.TestCase):
    def run_print_flags(
        self,
        *args: str,
        extra_env: dict[str, str] | None = None,
    ) -> dict[str, str]:
        env = os.environ.copy()
        env.setdefault("HOST_TRIPLE_OVERRIDE", "aarch64-apple-darwin")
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

    def test_arm64_lld_flags_include_outliner_fixup_chains_and_keep_objc_dylibs(self) -> None:
        tmp = tempfile.mkdtemp(prefix="croft-fake-lld-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        fake_lld = Path(tmp) / "ld64.lld"
        fake_lld.write_text("#!/bin/sh\n", encoding="utf-8")
        os.chmod(fake_lld, stat.S_IRWXU)

        kv = self.run_print_flags(
            "--target",
            "aarch64-apple-darwin",
            extra_env={"LLD_PATH": str(fake_lld)},
        )
        self.assertEqual(kv["TARGET"], "aarch64-apple-darwin")
        self.assertEqual(kv["MACOSX_DEPLOYMENT_TARGET"], "11.0")
        self.assertEqual(kv["LINKER"], str(fake_lld))
        self.assertIn("-Cllvm-args=-pgo-temporal-instrumentation", kv["PGO_GEN_RUSTFLAGS"])

        use = kv["PGO_USE_RUSTFLAGS"]
        for expected in (
            "-Cllvm-args=-pgso=true",
            "-Cllvm-args=-enable-merge-functions=true",
            "-Cllvm-args=-enable-machine-outliner=always",
            f"-Clink-arg=--ld-path={fake_lld}",
            "-Clink-arg=-Wl,--icf=all",
            "-Clink-arg=-Wl,-dead_strip",
            "-Clink-arg=-Wl,-no_exported_symbols",
            "-Clink-arg=-Wl,--deduplicate-strings",
            "-Clink-arg=-Wl,--tail-merge-strings",
            "-Clink-arg=-Wl,--bp-startup-sort=function",
            "-Clink-arg=-Wl,--bp-compression-sort=both",
            "-Clink-arg=-Wl,-fixup_chains",
        ):
            self.assertIn(expected, use)
        # Never dead-strip dylibs: AppKit/Foundation are dynamically looked up via ObjC.
        self.assertNotIn("-dead_strip_dylibs", use)

    def test_x86_64_omits_arm64_only_outliner_and_fixup_chains(self) -> None:
        tmp = tempfile.mkdtemp(prefix="croft-fake-lld-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        fake_lld = Path(tmp) / "ld64.lld"
        fake_lld.write_text("#!/bin/sh\n", encoding="utf-8")
        os.chmod(fake_lld, stat.S_IRWXU)

        kv = self.run_print_flags(
            "--target",
            "x86_64-apple-darwin",
            extra_env={"LLD_PATH": str(fake_lld), "PGO_GEN_TARGET": "aarch64-apple-darwin"},
        )
        self.assertEqual(kv["TARGET"], "x86_64-apple-darwin")
        self.assertEqual(kv["MACOSX_DEPLOYMENT_TARGET"], "10.12")
        use = kv["PGO_USE_RUSTFLAGS"]
        self.assertNotIn("-enable-machine-outliner=always", use)
        self.assertNotIn("-fixup_chains", use)
        self.assertNotIn("-dead_strip_dylibs", use)
        self.assertIn("-Cllvm-args=-no-pgo-warn-mismatch", use)
        self.assertIn("-Clink-arg=-Wl,--no-pgo-warn-mismatch", use)

    def test_ld64_fallback_uses_exported_symbol_main(self) -> None:
        kv = self.run_print_flags(
            "--target",
            "aarch64-apple-darwin",
            extra_env={"LLD_PATH": "none"},
        )
        self.assertEqual(kv["LINKER"], "ld64")
        use = kv["PGO_USE_RUSTFLAGS"]
        self.assertIn("-Clink-arg=-Wl,-dead_strip", use)
        self.assertIn("-Clink-arg=-Wl,-exported_symbol,_main", use)
        self.assertNotIn("--ld-path", use)
        self.assertNotIn("-dead_strip_dylibs", use)

    def test_codesign_adds_timestamp_for_developer_id(self) -> None:
        adhoc = self.run_print_flags(
            "--target", "aarch64-apple-darwin", extra_env={"LLD_PATH": "none"}
        )
        self.assertEqual(adhoc["CODESIGN_ARGS"], "--force --options runtime --sign -")

        devid = self.run_print_flags(
            "--target",
            "aarch64-apple-darwin",
            extra_env={
                "LLD_PATH": "none",
                "CODESIGN_IDENTITY": "Developer ID Application: Example",
            },
        )
        self.assertIn("--options runtime", devid["CODESIGN_ARGS"])
        self.assertIn("--timestamp", devid["CODESIGN_ARGS"])
        self.assertIn("--sign Developer ID Application: Example", devid["CODESIGN_ARGS"])

    def test_rejects_non_macos_target(self) -> None:
        r = subprocess.run(
            ["bash", str(SCRIPT), "--print-flags", "--target", "x86_64-unknown-linux-musl"],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("unsupported macOS target", r.stderr)


class ReleaseWorkflowMacosIntegration(unittest.TestCase):
    def test_release_workflow_wires_macos_pgo_pipeline_and_codesign_checks(self) -> None:
        workflow = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
        self.assertIn("rustup component add llvm-tools", workflow)
        self.assertIn("scripts/build_release_macos.sh", workflow)
        self.assertIn('codesign --verify --deep --strict --verbose=2 "$bin"', workflow)
        self.assertIn("grep -q 'runtime'", workflow)


if __name__ == "__main__":
    unittest.main()
