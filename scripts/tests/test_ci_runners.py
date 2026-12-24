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

    def test_sonar_upload_uses_oidc_only_after_the_unprivileged_report(self):
        workflow = WORKFLOW.with_name("sonarcloud.yml").read_text()
        clippy, scan = workflow.split("\n  sonarcloud:\n")
        gate = self.jobs["release-hygiene"].split("runs-on: &linux-runner ", 1)[1]
        self.assertIn("runs-on: " + gate.split("}}", 1)[0] + "}}", clippy)
        self.assertNotIn("id-token:", clippy)
        self.assertNotIn("secrets.", workflow)
        self.assertNotIn("|| true", clippy)
        self.assertIn("cargo clippy --workspace --locked --all-targets", clippy)
        self.assertIn("path: clippy-report.json", clippy)
        self.assertIn("if-no-files-found: error", clippy)
        self.assertIn("name: sonar-clippy", clippy)
        self.assertIn("name: sonar-clippy", scan)
        self.assertIn("needs: clippy", scan)
        self.assertIn(
            "github.event.pull_request.head.repo.full_name == github.repository", scan
        )
        self.assertIn("runs-on: ubuntu-24.04-arm", scan)
        self.assertIn("id-token: write", scan)
        self.assertIn("project-key: vitali87_croft", scan)
        self.assertNotIn("cargo ", scan)
        self.assertNotIn("continue-on-error", workflow)
        self.assertLess(
            scan.index("actions/download-artifact@"), scan.index("sonarqube-auth-action@")
        )
        self.assertLess(
            scan.index("sonarqube-auth-action@"), scan.index("sonarqube-scan-action@")
        )
        self.assertIn("sonar.qualitygate.wait=true", scan)
