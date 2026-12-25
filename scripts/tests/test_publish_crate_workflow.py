"""publish-crate.yml must wire scripts/publish_cadence.py up the way the
cadence promises.

A cadence nothing enforces is a suggestion, so this reads the workflow
itself: it runs on every push to main, publishes every 50 bumps, gates its
publish job on the script's verdict, hands the one write-capable token only
to that job, and dispatches release.yml on the tag, which release.yml must
therefore accept. It is the only workflow that starts a release, so crates.io
and the GitHub releases hold the same versions (#1579), and it uploads to
crates.io only once that release is out, because binstall takes the version
from crates.io and the archive from the release.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github" / "workflows" / "publish-crate.yml"
RELEASE = ROOT / ".github" / "workflows" / "release.yml"
TAG = ROOT / ".github" / "workflows" / "tag.yml"


class WorkflowContract(unittest.TestCase):
    def setUp(self):
        self.text = WORKFLOW.read_text()

    def test_cadence_is_fifty(self):
        self.assertRegex(self.text, r"(?m)^\s*PUBLISH_EVERY:\s*50\s*$")

    def test_runs_on_every_push_to_main_and_release_workflow_completion(self):
        self.assertRegex(self.text, r"(?s)on:\s*\n\s*push:\s*\n\s*branches:\s*\n\s*- main")
        self.assertRegex(
            self.text,
            r"(?s)workflow_run:\s*\n\s*workflows:\s*\n\s*- release\s*\n\s*types:\s*\n\s*- completed",
        )

    def test_publish_job_is_gated_on_the_script_verdict(self):
        self.assertIn("if: needs.decide.outputs.publish == 'true'", self.text)
        self.assertIn("scripts/publish_cadence.py", self.text)

    def test_only_the_publish_job_can_mint_a_token_or_write(self):
        # Job headers sit at two-space indent on their own line; a bare
        # substring split would also match the `publish:` output name
        # inside the decide job.
        top, rest = re.split(r"(?m)^jobs:$", self.text)
        decide, publish = re.split(r"(?m)^  publish:$", rest)
        self.assertRegex(decide, r"(?m)^  decide:$")
        self.assertIn("contents: read", top)
        self.assertNotIn("id-token", top)
        self.assertNotIn("id-token", decide)
        self.assertNotIn("contents: write", decide)
        self.assertIn("id-token: write", publish)

    def test_a_release_now_label_only_brings_a_publish_forward(self):
        # The verdict is the count's or the label's (deferred only when another
        # release.yml run is already in flight), and the label is asked only
        # when the count says wait and not on workflow_run.
        _, rest = re.split(r"(?m)^jobs:$", self.text)
        decide, _ = re.split(r"(?m)^  publish:$", rest)
        self.assertIn(
            "publish: ${{ (steps.cadence.outputs.publish == 'true'"
            " || steps.label.outputs.release_now == 'true')"
            " && steps.inflight.outputs.defer != 'true' }}",
            decide,
        )
        step = decide[decide.index("id: label") :]
        self.assertLess(decide.index("id: cadence"), decide.index("id: label"))
        self.assertIn(
            "if: steps.cadence.outputs.publish == 'false' && github.event_name != 'workflow_run'",
            step,
        )
        self.assertIn("LATEST: ${{ steps.cadence.outputs.latest_published }}", step)
        # pipefail: without it tee hides the script's refusal, and a failed
        # lookup reads as "nobody asked".
        self.assertIn("set -euo pipefail", step)
        self.assertIn('python3 scripts/release_now.py "$LATEST" | tee -a "$GITHUB_OUTPUT"', step)

    def test_decide_reads_labels_and_writes_nothing(self):
        _, rest = re.split(r"(?m)^jobs:$", self.text)
        decide, _ = re.split(r"(?m)^  publish:$", rest)
        permissions = re.search(r"(?m)^    permissions:\n((?:      .*\n)+)", decide)
        self.assertIsNotNone(permissions)
        granted = re.findall(r"(?m)^      ([a-z-]+): (\w+)$", permissions.group(1))
        self.assertEqual(
            sorted(granted),
            [
                ("actions", "read"),
                ("contents", "read"),
                ("issues", "read"),
                ("pull-requests", "read"),
            ],
        )

    def test_decide_refuses_a_ref_other_than_main(self):
        # A manual dispatch can name any branch; a forced run there would
        # publish that branch's code under the crate's identity.
        self.assertIn("if: github.ref != 'refs/heads/main'", self.text)

    def test_decide_tells_the_script_which_releases_exist_and_guards_workflow_run(self):
        # Non-draft GitHub releases (not tags: tag.yml tags every version) let
        # publish_cadence.py finish uploading any GitHub release missing from
        # crates.io, even after later commits land on main. On workflow_run,
        # --released-only prevents a failed release build from retrying itself.
        self.assertIn("gh release list --exclude-drafts", self.text)
        self.assertIn('--released-file "$RUNNER_TEMP/released.txt"', self.text)
        self.assertIn('--released-only', self.text)
        self.assertIn('"${flags[@]}"', self.text)
        self.assertNotIn("--tagged", self.text)

    def test_upload_is_skipped_on_a_fresh_index_check(self):
        # decide's already_published goes stale when only the publish job is
        # re-run after an upload that landed, so the upload asks again. The
        # dry run, the token and the upload all hang on that answer.
        _, publish = re.split(r"(?m)^  publish:$", self.text)
        self.assertIn("pc.fetch_index(pc.CRATE)", publish)
        self.assertEqual(
            publish.count("steps.index.outputs.uploaded != 'true'"), 3
        )
        self.assertEqual(
            publish.count("steps.release.outputs.released == 'true'"), 2
        )
        self.assertNotIn("needs.decide.outputs.already_published", publish)

    def test_an_existing_tag_must_name_the_published_commit(self):
        # release.yml builds what the tag points at; a stale tag at another
        # commit would ship binaries that are not the crate just published.
        self.assertIn('"refs/tags/$tag^{}"', self.text)
        self.assertIn('if [ "$target" != "$commit" ]; then', self.text)

    def test_the_commit_that_set_the_version_is_published_and_tagged(self):
        # The run's own commit can be a merge that landed after the version
        # was cut, whose code is not that version yet. tag.yml tags the
        # release commit, so publishing anything else would put code on
        # crates.io that the tag, and the binaries built from it, do not
        # have, and the tag step would then refuse the mismatch after the
        # upload.
        # scripts/tests/test_release.py runs the lookup step itself.
        _, publish = re.split(r"(?m)^  publish:$", self.text)
        self.assertIn("fetch-depth: 0", publish)
        lookup = publish.index('python3 scripts/release.py commit "$VERSION"')
        checkout = publish.index('git checkout -q --detach "$commit"')
        dry_run = publish.index("run: cargo publish --workspace --locked --dry-run")
        upload = publish.index("cargo publish --workspace --locked --no-verify")
        self.assertLess(lookup, checkout)
        self.assertLess(checkout, dry_run)
        self.assertLess(checkout, upload)
        self.assertIn("COMMIT: ${{ steps.source.outputs.commit }}", publish)
        self.assertIn('git tag -a "$tag" -m "croft $VERSION" "$commit"', publish)
        self.assertNotIn("GITHUB_SHA", publish)

    def test_crates_io_goes_last(self):
        # binstall asks crates.io for the newest version, then downloads that
        # version's archive from its GitHub release. The dry run still runs
        # before tagging and dispatching release.yml, and crates.io auth/upload
        # only run once the Release on GitHub step confirms HTTP 200
        # (released=true), without holding a runner idle in a polling loop.
        _, publish = re.split(r"(?m)^  publish:$", self.text)
        order = [
            "run: cargo publish --workspace --locked --dry-run",
            'git push origin "refs/tags/$tag"',
            'gh workflow run release.yml --ref "$tag"',
            "uses: rust-lang/crates-io-auth-action@",
            "cargo publish --workspace --locked --no-verify",
        ]
        at = [publish.index(marker) for marker in order]
        self.assertEqual(at, sorted(at), order)
        self.assertEqual(publish.count("cargo publish"), 2)
        self.assertNotIn('until [ "$(release)" = 200 ]; do', publish)

    def test_a_dispatched_release_leaves_crates_io_to_this_workflow(self):
        # release.yml's own upload is for a tag pushed by hand. On a dispatch
        # from here it would race the upload that follows the release.
        release = RELEASE.read_text()
        crates = release[release.index("\n  crates:\n") :]
        crates = crates[: crates.index("\n  homebrew:\n")]
        self.assertIn(
            "if: startsWith(github.ref, 'refs/tags/v') && github.event_name == 'push'",
            crates,
        )

    def test_tag_yml_tags_but_starts_no_release(self):
        # When tag.yml also dispatched release.yml, every version got a
        # GitHub release and only every fiftieth reached crates.io (#1579).
        tag = TAG.read_text()
        self.assertIn("refs/tags/$tag", tag)
        self.assertNotIn("release.yml/dispatches", tag)
        self.assertNotIn("workflow run", tag)
        self.assertNotIn("actions: write", tag)

    def test_queued_tag_runs_are_kept(self):
        # A group keeps one pending run by default and a newer one replaces
        # it, so a release commit's tag run could be cancelled and its
        # version left untagged.
        self.assertRegex(TAG.read_text(), r"(?m)^concurrency:\n(  .*\n)*  queue: max$")

    def test_the_release_body_covers_every_version_since_the_last_release(self):
        # One release per 50 versions: its body must carry all of their
        # notes, not only the released version's own.
        release = RELEASE.read_text()
        self.assertIn("gh release list", release)
        self.assertIn('python3 scripts/release.py notes "$version"', release)

    def test_release_workflow_can_be_dispatched_on_the_tag(self):
        # The tag is pushed with the workflow token, which never triggers
        # another workflow, so release.yml is dispatched by name on the tag
        # ref instead and must accept a dispatch.
        self.assertIn("gh workflow run release.yml --ref", self.text)
        self.assertRegex(RELEASE.read_text(), r"(?m)^\s*workflow_dispatch:")

    def test_inflight_deduplication_ignores_branch_only_validation_runs(self):
        # Branch-only dispatches of release.yml build the matrix without
        # creating a GitHub release, so they must never defer or suppress a
        # real release in either decide or publish.
        _, rest = re.split(r"(?m)^jobs:$", self.text)
        decide, publish = re.split(r"(?m)^  publish:$", rest)
        self.assertIn(EXPECTED_INFLIGHT_JQ, decide)
        self.assertIn(EXPECTED_INFLIGHT_JQ, publish)


# Stands in for the runner's `gh` in tag.yml's step: serves Cargo.toml and
# first parents per commit and the tag refs from a JSON state file, and
# records a created tag there. It answers only the calls the step makes, with
# the --jq each one names, so a changed call fails here rather than passing.
FAKE_GH = """\
import json, os, sys

state_path = os.environ["FAKE_GH_STATE"]
with open(state_path) as f:
    state = json.load(f)
args = sys.argv[1:]
assert args[0] == "api", args
endpoint, fields, jq, i = None, {}, None, 1
while i < len(args):
    if args[i] == "-H":
        i += 2
    elif args[i] == "-f":
        key, value = args[i + 1].split("=", 1)
        fields[key] = value
        i += 2
    elif args[i] == "--jq":
        jq = args[i + 1]
        i += 2
    else:
        endpoint = args[i]
        i += 1
prefix = "repos/" + os.environ["GITHUB_REPOSITORY"] + "/"
assert endpoint.startswith(prefix), endpoint
path = endpoint[len(prefix):]
if path.startswith("contents/Cargo.toml?ref="):
    sys.stdout.write(state["tomls"][path.split("=", 1)[1]])
elif path.startswith("git/commits/"):
    assert jq == '.parents[0].sha // ""', jq
    parents = state["parents"][path.rsplit("/", 1)[1]]
    print(parents[0] if parents else "")
elif path.startswith("git/ref/tags/"):
    assert jq == ".object.sha", jq
    tag = path.rsplit("/", 1)[1]
    if tag not in state["tags"]:
        sys.exit("gh: Not Found (HTTP 404)")
    print(state["tags"][tag])
elif path == "git/refs":
    state["tags"][fields["ref"].removeprefix("refs/tags/")] = fields["sha"]
    with open(state_path, "w") as f:
        json.dump(state, f)
else:
    sys.exit("unexpected call: " + endpoint)
"""

TOML = '[package]\nname = "croft-software"\nversion = "{}"\n'


def tag_step() -> str:
    """tag.yml's one `run:` block, dedented."""
    return run_block(TAG.read_text().splitlines(), 0)


def publish_step(name: str) -> str:
    """The `run:` block of publish-crate.yml's step called `name`, dedented."""
    lines = WORKFLOW.read_text().splitlines()
    return run_block(lines, lines.index(f"      - name: {name}"))


def run_block(lines: list[str], start: int) -> str:
    """The first `run: |` block at or after line `start`, dedented."""
    at = next(i for i in range(start, len(lines)) if lines[i].strip() == "run: |")
    indent = len(lines[at]) - len(lines[at].lstrip())
    body = []
    for line in lines[at + 1 :]:
        if line.strip() and len(line) - len(line.lstrip()) <= indent:
            break
        body.append(line)
    cut = min(len(line) - len(line.lstrip()) for line in body if line.strip())
    return "\n".join(line[cut:] for line in body)


@unittest.skipUnless(shutil.which("bash"), "needs bash")
class TagRun(unittest.TestCase):
    """tag.yml's step, run against a fake `gh`. It tags only the commit that
    set a version, the one publish-crate.yml publishes (`release.py commit`),
    so a later merge whose run executes first cannot take the tag and make
    publish-crate.yml refuse it after the upload."""

    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        bin_dir = self.dir / "bin"
        bin_dir.mkdir()
        gh = bin_dir / "gh"
        gh.write_text(f"#!{sys.executable}\n{FAKE_GH}")
        gh.chmod(0o755)
        self.path = f"{bin_dir}{os.pathsep}{os.environ['PATH']}"
        self.state = self.dir / "state.json"
        # main: B (0.2.11) <- R, the release commit (0.2.12) <- M, a merge.
        self.write_state(
            {
                "tomls": {"B": TOML.format("0.2.11"), "R": TOML.format("0.2.12"), "M": TOML.format("0.2.12")},
                "parents": {"B": [], "R": ["B"], "M": ["R", "pr"]},
                "tags": {"v0.2.11": "B"},
            }
        )

    def write_state(self, state):
        self.state.write_text(json.dumps(state))

    def tags(self):
        return json.loads(self.state.read_text())["tags"]

    def run_for(self, sha: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", "-c", tag_step()],
            env={
                **os.environ,
                "PATH": self.path,
                "FAKE_GH_STATE": str(self.state),
                "GITHUB_REPOSITORY": "vitali87/croft",
                "GITHUB_SHA": sha,
                "GH_TOKEN": "unused",
            },
            capture_output=True,
            text=True,
            check=False,
        )

    def test_the_release_commit_is_tagged(self):
        out = self.run_for("R")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.tags(), {"v0.2.11": "B", "v0.2.12": "R"})

    def test_a_later_merge_whose_run_executes_first_does_not_take_the_tag(self):
        out = self.run_for("M")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("did not set version 0.2.12", out.stdout)
        self.assertEqual(self.tags(), {"v0.2.11": "B"})
        out = self.run_for("R")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.tags(), {"v0.2.11": "B", "v0.2.12": "R"})

    def test_an_existing_tag_is_never_moved(self):
        self.write_state({**json.loads(self.state.read_text()), "tags": {"v0.2.12": "elsewhere"}})
        out = self.run_for("R")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("never moved", out.stdout)
        self.assertEqual(self.tags(), {"v0.2.12": "elsewhere"})

    def test_a_failed_parent_lookup_stops_rather_than_tags(self):
        # Reading no version for the parent must not pass for "it differs".
        state = json.loads(self.state.read_text())
        del state["tomls"]["R"]
        self.write_state(state)
        out = self.run_for("M")
        self.assertNotEqual(out.returncode, 0, out.stdout)
        self.assertEqual(self.tags(), {"v0.2.11": "B"})


EXPECTED_INFLIGHT_JQ = (
    '[.[] | select(.status != "completed" and ((.headBranch // "") | '
    'test("^v[0-9]+\\\\.[0-9]+\\\\.[0-9]+$")))] | '
    'map("\\(.databaseId)(\\(.headBranch):\\(.status))") | join(", ")'
)

# Stand-ins for `gh` and `curl` in publish-crate.yml's async release and
# in-flight deferral steps, sharing one JSON state file. `curl` returns `code`
# for the release lookup, `gh run list` filters `runs` through the workflow's
# actual `--jq` expression (via real `jq` when installed), and `gh workflow
# run` records dispatches.
FAKE_RELEASE_GH = """\
import json, os, re, shutil, subprocess, sys

path = os.environ["FAKE_STATE"]
with open(path) as f:
    state = json.load(f)
args = sys.argv[1:]
if args[:4] == ["run", "list", "--workflow", "release.yml"] and "--jq" in args:
    jq_expr = args[args.index("--jq") + 1]
    runs = state.get("runs", [])
    jq_bin = shutil.which("jq")
    if jq_bin:
        res = subprocess.run(
            [jq_bin, "-r", jq_expr],
            input=json.dumps(runs),
            capture_output=True,
            text=True,
            check=True,
        )
        sys.stdout.write(res.stdout)
    else:
        assert jq_expr == os.environ["EXPECTED_INFLIGHT_JQ"], jq_expr
        matches = [
            f'{r["databaseId"]}({r["headBranch"]}:{r["status"]})'
            for r in runs
            if r.get("status") != "completed"
            and re.fullmatch(r"v[0-9]+\\.[0-9]+\\.[0-9]+", r.get("headBranch") or "")
        ]
        print(", ".join(matches))
elif args[:3] == ["workflow", "run", "release.yml"]:
    tag = "v" + os.environ["VERSION"]
    assert args == ["workflow", "run", "release.yml", "--ref", tag], args
    state["dispatches"] += 1
else:
    sys.exit("unexpected gh call: " + repr(args))
with open(path, "w") as f:
    json.dump(state, f)
"""

FAKE_RELEASE_CURL = """\
import json, os, sys

path = os.environ["FAKE_STATE"]
with open(path) as f:
    state = json.load(f)
url = "{}/repos/{}/releases/tags/v{}".format(
    os.environ["GITHUB_API_URL"], os.environ["GITHUB_REPOSITORY"], os.environ["VERSION"])
assert sys.argv[1:6] == ["-sS", "-o", "/dev/null", "-w", "%{http_code}"], sys.argv
assert sys.argv[-1] == url, sys.argv
sys.stdout.write(str(state["code"]))
"""


@unittest.skipUnless(shutil.which("bash"), "needs bash")
class ReleaseFirstRun(unittest.TestCase):
    """publish-crate.yml's Release on GitHub step, run against fake `gh` and
    `curl`. It emits `released=true` only when GitHub returns HTTP 200 (so
    crates.io upload runs); otherwise it dispatches release.yml once (if no
    run is already in flight) and exits immediately with `released=false`."""

    STEP = "Release on GitHub"

    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        bin_dir = self.dir / "bin"
        bin_dir.mkdir()
        for name, body in (
            ("gh", FAKE_RELEASE_GH),
            ("curl", FAKE_RELEASE_CURL),
        ):
            tool = bin_dir / name
            tool.write_text(f"#!{sys.executable}\n{body}")
            tool.chmod(0o755)
        self.path = f"{bin_dir}{os.pathsep}{os.environ['PATH']}"
        self.state = self.dir / "state.json"
        self.summary = self.dir / "summary.md"
        self.output = self.dir / "output.txt"
        self.summary.write_text("")
        self.output.write_text("")

    def run_step(self, code=404, runs=()):
        self.state.write_text(json.dumps({
            "code": code, "runs": list(runs), "dispatches": 0,
        }))
        self.summary.write_text("")
        self.output.write_text("")
        return subprocess.run(
            ["bash", "-c", publish_step(self.STEP)],
            env={
                **os.environ,
                "PATH": self.path,
                "FAKE_STATE": str(self.state),
                "EXPECTED_INFLIGHT_JQ": EXPECTED_INFLIGHT_JQ,
                "GITHUB_API_URL": "https://api.github.com",
                "GITHUB_REPOSITORY": "vitali87/croft",
                "GITHUB_STEP_SUMMARY": str(self.summary),
                "GITHUB_OUTPUT": str(self.output),
                "GH_TOKEN": "unused",
                "VERSION": "0.2.82",
            },
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )

    def result(self):
        return json.loads(self.state.read_text())

    def test_dispatches_release_and_exits_async_without_polling(self):
        out = self.run_step(code=404)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.result()["dispatches"], 1)
        self.assertIn("released=false\n", self.output.read_text())
        self.assertIn("dispatched **release.yml** for `v0.2.82`", self.summary.read_text())

    def test_a_release_already_out_dispatches_nothing_and_allows_crates_upload(self):
        out = self.run_step(code=200)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.result()["dispatches"], 0)
        self.assertIn("released=true\n", self.output.read_text())

    def test_skips_dispatch_when_another_release_run_is_already_in_flight(self):
        out = self.run_step(
            code=404,
            runs=[{"databaseId": 48094907425, "status": "queued", "headBranch": "v0.2.257"}],
        )
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.result()["dispatches"], 0)
        self.assertIn("released=false\n", self.output.read_text())
        self.assertIn("already has an in-flight release run", out.stdout)

    def test_branch_only_validation_run_does_not_suppress_release_dispatch(self):
        out = self.run_step(
            code=404,
            runs=[
                {"databaseId": 40641631767, "status": "in_progress", "headBranch": "ccr-57885072-vfmuje"},
                {"databaseId": 40641631768, "status": "queued", "headBranch": "main"},
                {"databaseId": 40641631769, "status": "queued", "headBranch": None},
                {"databaseId": 48094907425, "status": "completed", "headBranch": "v0.2.257"},
            ],
        )
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.result()["dispatches"], 1)
        self.assertIn("released=false\n", self.output.read_text())
        self.assertIn("dispatched **release.yml** for `v0.2.82`", self.summary.read_text())

    def test_a_failed_release_lookup_dispatches_nothing(self):
        out = self.run_step(code=502)
        self.assertNotEqual(out.returncode, 0, out.stdout)
        self.assertIn("HTTP 502", out.stdout)
        self.assertEqual(self.result()["dispatches"], 0)
        self.assertEqual(self.output.read_text(), "")


@unittest.skipUnless(shutil.which("bash"), "needs bash")
class InflightDeferRun(unittest.TestCase):
    """publish-crate.yml's decide-side in-flight check defers only when a
    release tag run (vX.Y.Z) is active, never for branch-only validations."""

    STEP = "Defer a new release while release.yml already has one in flight"

    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        bin_dir = self.dir / "bin"
        bin_dir.mkdir()
        gh = bin_dir / "gh"
        gh.write_text(f"#!{sys.executable}\n{FAKE_RELEASE_GH}")
        gh.chmod(0o755)
        self.path = f"{bin_dir}{os.pathsep}{os.environ['PATH']}"
        self.state = self.dir / "state.json"
        self.output = self.dir / "output.txt"

    def run_step(self, runs):
        self.state.write_text(json.dumps({"runs": list(runs), "dispatches": 0}))
        self.output.write_text("")
        return subprocess.run(
            ["bash", "-c", publish_step(self.STEP)],
            env={
                **os.environ,
                "PATH": self.path,
                "FAKE_STATE": str(self.state),
                "EXPECTED_INFLIGHT_JQ": EXPECTED_INFLIGHT_JQ,
                "GITHUB_OUTPUT": str(self.output),
                "GH_TOKEN": "unused",
            },
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )

    def test_branch_only_validation_and_completed_releases_do_not_defer(self):
        out = self.run_step(
            [
                {"databaseId": 40641631767, "status": "in_progress", "headBranch": "ccr-57885072-vfmuje"},
                {"databaseId": 40641631768, "status": "queued", "headBranch": "main"},
                {"databaseId": 40641631769, "status": "waiting", "headBranch": "v0.2.999-validate"},
                {"databaseId": 40641631770, "status": "queued", "headBranch": None},
                {"databaseId": 48094907425, "status": "completed", "headBranch": "v0.2.257"},
            ]
        )
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.output.read_text(), "defer=false\n")

    def test_inflight_release_tag_run_defers(self):
        out = self.run_step(
            [
                {"databaseId": 40641631767, "status": "in_progress", "headBranch": "ccr-57885072-vfmuje"},
                {"databaseId": 48179959819, "status": "queued", "headBranch": "v0.2.258"},
            ]
        )
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.output.read_text(), "defer=true\n")
        self.assertIn("48179959819(v0.2.258:queued)", out.stdout)
        self.assertNotIn("ccr-57885072-vfmuje", out.stdout)


if __name__ == "__main__":
    unittest.main()
