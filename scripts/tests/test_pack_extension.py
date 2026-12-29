"""Unit tests for scripts/pack_extension.py and the workflow that runs it."""

from __future__ import annotations

import hashlib
import re
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import homebrew_formula  # noqa: E402
import pack_extension  # noqa: E402

SQLITE = ROOT / "extensions" / "sqlite"
MUSL = "x86_64-unknown-linux-musl"


class PackExtension(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.program = self.tmp / "program"
        self.program.write_bytes(b"built")

    def pack(self, target: str = MUSL, out: str = "out") -> Path:
        return pack_extension.pack(SQLITE, self.program, target, self.tmp / out)

    def test_the_same_program_gives_the_same_archive(self) -> None:
        self.assertEqual(self.pack().read_bytes(), self.pack(out="again").read_bytes())

    def test_the_index_has_each_target_with_its_sum(self) -> None:
        archives = {t: self.pack(t) for t in (MUSL, "aarch64-apple-darwin")}
        version = tomllib.loads((SQLITE / "extension.toml").read_text())["version"]
        row = pack_extension.index("https://example.com/v1/", self.tmp / "out")["sqlite"]
        self.assertEqual(row["version"], version)
        self.assertEqual(set(row["payloads"]), set(archives))
        for target, archive in archives.items():
            body, payload = archive.read_bytes(), row["payloads"][target]
            self.assertEqual(payload["url"], f"https://example.com/v1/{archive.name}")
            self.assertEqual(payload["size"], len(body))
            self.assertEqual(payload["sha256"], hashlib.sha256(body).hexdigest())
            sums = archive.with_name(archive.name.replace(".tar.xz", ".sha256")).read_text()
            self.assertEqual(sums, f"{payload['sha256']}  {archive.name}\n")

    def test_two_versions_of_one_extension_are_refused(self) -> None:
        archive = self.pack()
        archive.with_name(f"ext-sqlite-9.9.9-{MUSL}.tar.xz").write_bytes(b"")
        with self.assertRaises(pack_extension.PackError):
            pack_extension.index("https://example.com", self.tmp / "out")


class Workflow(unittest.TestCase):
    """extensions.yml builds every extension here for croft's own targets."""

    text = (ROOT / ".github" / "workflows" / "extensions.yml").read_text()

    def test_it_builds_the_targets_croft_is_released_for(self) -> None:
        targets = set(re.findall(r"- target: (\S+)", self.text))
        self.assertEqual(targets, {t for *_, t in homebrew_formula.PLATFORMS})

    def test_it_builds_every_extension(self) -> None:
        for manifest in (ROOT / "extensions").glob("*/extension.toml"):
            program = Path(tomllib.loads(manifest.read_text())["runtime"]["program"]).name
            self.assertIn(f"extensions/{manifest.parent.name} ", self.text)
            self.assertIn(f"--example {program}", self.text)


if __name__ == "__main__":
    unittest.main()
