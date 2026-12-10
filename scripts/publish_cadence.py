#!/usr/bin/env python3
"""Decide whether main's head is due for crates.io and a GitHub release.

croft bumps its version on every merge that ships a feature, a fix or a
dependency update (the release-hygiene gate in ci.yml; a merge whose notes are
all refactor ones makes no version), so "publish every N bumps" means: count
the versions main has carried since the newest one crates.io already holds,
and publish when that count reaches N. The same cadence code-graph-rag's
version-bump workflow applies to PyPI and its GitHub releases, with one
difference in where the count comes from. That repo counts tags since its
latest GitHub release; here the anchor is the crates.io index itself and the
history is Cargo.toml's version line along main's first-parent chain. Neither
is a counter stored in the repo, so a repeated run reaches the same answer. A
due version goes to crates.io and, through release.yml, to a GitHub release:
the one decision drives both, so the two hold the same versions.

Usage (CI):
  publish_cadence.py --every N --head <Cargo.toml version> --from-git --fetch \
    [--released | --released-file FILE] [--released-only] [--force]

Usage (tests, offline):
  publish_cadence.py --every N --head V --history FILE --published FILE \
    [--released | --released-file FILE] [--released-only] [--force]

  --history       one version per line, newest first (what --from-git produces)
  --published     the crate's sparse-index file, one JSON object per line (what
                  --fetch downloads)
  --released      the GitHub release v<head> already exists. Not the tag:
                  tag.yml tags every version, released or not
  --released-file one GitHub release tag per line (e.g. `v0.2.257` from
                  `gh release list --exclude-drafts`). When any version on
                  main after crates.io's latest is already released on GitHub,
                  it is selected as `version=` so its crates.io upload finishes
                  even after newer commits land on main
  --released-only only publish an already-released GitHub version that is
                  missing from crates.io (used on `workflow_run` completions so
                  a failed release build never retries itself in a loop)

Prints `key=value` lines ready for $GITHUB_OUTPUT:

  version=            version to release or upload (usually head, or an earlier
                      already-released GitHub version missing from crates.io)
  latest_published=   the newest crates.io version found in main's history
  bumps=              versions main carried after it, head included
  already_published=  whether `version` itself is on crates.io
  released=           whether the GitHub release v<version> already exists
  publish=            bumps >= N, --force, a published head missing its GitHub
                      release, or a GitHub release missing its crates.io upload

Exit status 2 means the inputs were refused: a malformed version, a history
that does not start with --head (read from the wrong commit, or truncated),
or a history in which no published version appears (a shallow clone). Every
refusal prints nothing on stdout, so a partial answer never reaches the job.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from next_version import VERSION  # noqa: E402

CRATE = "croft-software"
INDEX = "https://index.crates.io"
# `git log -p` prints an added line as `+version = "..."`; nothing else in
# Cargo.toml starts a line with `version =`, dependencies name themselves.
ADDED_VERSION = '+version = "'


class CadenceError(Exception):
    """An input the decision must not be made from."""


def parse_history(text: str) -> list[str]:
    """The distinct versions main has carried, newest first."""
    seen: list[str] = []
    for line in text.splitlines():
        version = line.strip()
        if not version:
            continue
        if not VERSION.fullmatch(version):
            raise CadenceError(f"malformed version in history: {version!r}")
        if version not in seen:
            seen.append(version)
    if not seen:
        raise CadenceError("history is empty")
    return seen


def parse_index(text: str) -> set[str]:
    """Every version the crates.io index lists, yanked ones included.

    A yanked version was still published, and the cadence counts publishes.
    """
    versions: set[str] = set()
    for number, line in enumerate(text.splitlines(), start=1):
        if not line.strip():
            continue
        try:
            entry = json.loads(line)
        except json.JSONDecodeError as err:
            raise CadenceError(f"index line {number} is not JSON: {err}") from err
        version = entry.get("vers") if isinstance(entry, dict) else None
        if not isinstance(version, str) or not VERSION.fullmatch(version):
            raise CadenceError(f"index line {number} has no usable vers: {line!r}")
        versions.add(version)
    if not versions:
        raise CadenceError("index lists no versions")
    return versions


def index_path(name: str) -> str:
    """Where the sparse index keeps a crate, by the registry's layout rule."""
    if not name or not all(c.isalnum() or c in "-_" for c in name):
        raise CadenceError(f"not a crate name: {name!r}")
    name = name.lower()
    if len(name) == 1:
        return f"1/{name}"
    if len(name) == 2:
        return f"2/{name}"
    if len(name) == 3:
        return f"3/{name[0]}/{name}"
    return f"{name[:2]}/{name[2:4]}/{name}"


def bumps_since(history: list[str], published: set[str]) -> tuple[int, str]:
    """How many versions main carried after its newest published one.

    Walks newest first and stops at the first version crates.io holds, so
    an older publish never shortens the count. Head itself counts as a bump
    unless it is the published one.
    """
    for count, version in enumerate(history):
        if version in published:
            return count, version
    raise CadenceError(
        "no published version appears in main's history; refusing to guess"
    )


def due(bumps: int, every: int) -> bool:
    """Whether `bumps` versions since the last publish reaches the cadence."""
    if every < 1:
        raise CadenceError(f"cadence must be at least 1, got {every}")
    return bumps >= every


def history_from_git(repo: Path) -> str:
    """Cargo.toml's version line at every first-parent step of HEAD's chain."""
    log = subprocess.run(
        ["git", "log", "--first-parent", "-p", "--format=", "--", "Cargo.toml"],
        cwd=repo,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    return "".join(
        line[len(ADDED_VERSION) :].split('"', 1)[0] + "\n"
        for line in log.splitlines()
        if line.startswith(ADDED_VERSION)
    )


def fetch_index(name: str) -> str:
    request = urllib.request.Request(
        f"{INDEX}/{index_path(name)}",
        headers={"User-Agent": "croft publish_cadence (github.com/vitali87/croft)"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:  # noqa: S310
        return response.read().decode("utf-8")


def parse_released(text: str) -> set[str]:
    """Version numbers from newline-separated GitHub release tag names."""
    versions: set[str] = set()
    for line in text.splitlines():
        tag = line.strip()
        if not tag:
            continue
        ver = tag[1:] if tag.startswith("v") else tag
        if VERSION.fullmatch(ver):
            versions.add(ver)
    return versions


def decide(
    history: list[str],
    published: set[str],
    head: str,
    every: int,
    force: bool,
    released: bool = False,
    released_versions: set[str] | None = None,
    released_only: bool = False,
) -> dict[str, str]:
    """The `key=value` outputs for main's head (or an un-uploaded GitHub release).

    GitHub release creation and crates.io uploading are separate steps so
    binstall never sees a crates.io version whose release archives are still
    building:
      1. If any version on main after crates.io's latest is already published as
         a GitHub release, select it immediately (`released=true, publish=true`)
         so its crates.io upload finishes even if main has moved on or an
         earlier workflow timed out.
      2. Conversely, if head is already on crates.io without its GitHub release
         (`bumps == 0`), keep it due so its release handoff still completes.
      3. Under `released_only` (triggered by `workflow_run`), only (1) can
         trigger a publish so a failed release build never retries in a loop.
    """
    if history[0] != head:
        raise CadenceError(
            f"history starts at {history[0]}, not at head version {head}; "
            "it was read from the wrong commit or is truncated"
        )
    bumps, latest = bumps_since(history, published)
    rel_set = set(released_versions or ())
    if released:
        rel_set.add(head)

    for version in history[:bumps]:
        if version in rel_set:
            return {
                "version": version,
                "latest_published": latest,
                "bumps": str(bumps),
                "already_published": "false",
                "released": "true",
                "publish": "true",
            }

    already_published = head in published
    head_released = head in rel_set
    pending_handoff = already_published and not head_released
    should_publish = (
        False
        if released_only
        else (force or due(bumps, every) or pending_handoff)
    )
    return {
        "version": head,
        "latest_published": latest,
        "bumps": str(bumps),
        "already_published": str(already_published).lower(),
        "released": str(head_released).lower(),
        "publish": str(should_publish).lower(),
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--every", type=int, required=True)
    parser.add_argument("--head", required=True, help="Cargo.toml's version")
    parser.add_argument("--force", action="store_true")
    parser.add_argument(
        "--released", action="store_true", help="the GitHub release v<head> exists"
    )
    parser.add_argument(
        "--released-file",
        type=Path,
        help="newline-separated GitHub release tags (e.g. from gh release list)",
    )
    parser.add_argument(
        "--released-only",
        action="store_true",
        help="only publish already-released GitHub versions missing from crates.io",
    )
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--history", type=Path)
    source.add_argument("--from-git", action="store_true")
    index = parser.add_mutually_exclusive_group(required=True)
    index.add_argument("--published", type=Path)
    index.add_argument("--fetch", action="store_true")
    args = parser.parse_args(argv)
    try:
        if not VERSION.fullmatch(args.head):
            raise CadenceError(f"malformed head version {args.head!r}")
        history_text = (
            history_from_git(Path.cwd()) if args.from_git else args.history.read_text()
        )
        index_text = fetch_index(CRATE) if args.fetch else args.published.read_text()
        released_versions = (
            parse_released(args.released_file.read_text())
            if args.released_file is not None
            else None
        )
        result = decide(
            parse_history(history_text),
            parse_index(index_text),
            args.head,
            args.every,
            args.force,
            args.released,
            released_versions=released_versions,
            released_only=args.released_only,
        )
    except (CadenceError, OSError, subprocess.CalledProcessError) as err:
        print(f"publish_cadence: {err}", file=sys.stderr)
        return 2
    for key, value in result.items():
        print(f"{key}={value}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
