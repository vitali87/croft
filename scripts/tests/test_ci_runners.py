"""Keep the optional Linux pool restricted to owner jobs and preserve hosted defaults."""

import re
import unittest
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[2] / ".github" / "workflows" / "ci.yml"


class CiRunners(unittest.TestCase):
    def setUp(self):
        jobs = WORKFLOW.read_text().split("\njobs:\n", 1)[1]
        self.jobs = dict(
            re.findall(
                r"^  ([\w-]+):\n(.*?)(?=^  [\w-]+:|\Z)", jobs, re.MULTILINE | re.DOTALL
            )
        )

    def test_both_hosted_images_use_the_same_opt_in_rules(self):
        def route(job, image):
            block = self.jobs[job].split("runs-on:", 1)[1].split("}}", 1)[0]
            expression = " ".join(block.split("${{", 1)[1].split())
            self.assertTrue(expression.endswith(f"|| '{image}'"))
            return expression.rsplit("||", 1)[0].strip()

        gate = route("release-hygiene", "ubuntu-latest")
        self.assertEqual(route("test", "ubuntu-24.04"), gate)
        self.assertIn(
            "vars.CI_LINUX_POOL == 'croft-aci' && github.actor == github.repository_owner &&",
            gate,
        )
        self.assertIn(
            "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository",
            gate,
        )
        self.assertIn(
            "format('croft-aci-{0}-{1}', github.run_id, github.run_attempt)", gate
        )

    def test_only_read_only_jobs_share_the_runner(self):
        self.assertIn("runs-on: &linux-runner", self.jobs["release-hygiene"])
        for name in ("doc-ownership", "cross-musl"):
            self.assertIn("runs-on: *linux-runner", self.jobs[name])
        for name in ("release-hygiene", "doc-ownership", "test", "cross-musl"):
            self.assertIn("persist-credentials: false", self.jobs[name])
            self.assertNotIn("secrets.", self.jobs[name])
            self.assertNotIn(": write", self.jobs[name])
        self.assertIn("runs-on: ubuntu-latest", self.jobs["android"])
