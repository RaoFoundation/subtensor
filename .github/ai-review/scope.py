#!/usr/bin/env python3
"""
Decide how much of a PR this round has to review.

post_review.py leaves a marker in the summary comment, see MARKER_RE. This script works out what the PR itself changed since then. What
only came in with a merge or rebase of the base branch does not count.

  none     The PR itself changed nothing. The threads decide whether the check is red.
  changes  Later round of a maintainer's PR. changes.patch holds what the PR
           changed since the last review.
  full     Everything else: the first review, a manual run, an author without write
           access, another target branch, no marker, an unreadable one or one without
           a commit.

prefetch.sh only takes the summary comment from the reviewer's own account, so nobody
else can write a marker.

Usage: scope.py <context-dir> <base-ref> <event-name>, inside the PR checkout.
Writes `mode` to $GITHUB_OUTPUT, and `started_from`, the run that published last.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

# The run that published last, the commit it reviewed and the target branch. After a round
# that does not count as a review, the commit is "-".
MARKER_RE = re.compile(r"<!-- ai-review:run (\S+) ([0-9a-f]{40}|-) (\S+) -->")


# Attributes come from the empty tree: a .gitattributes in the PR could hide a diff
# or a merge conflict.
GIT = ["git", "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904"]


def git(*args: str) -> bytes:
    return subprocess.run([*GIT, *args], check=True, capture_output=True).stdout


def diff(old: str, new: str, *paths: str) -> bytes:
    return git("-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-textconv",
               "--no-renames", "--ignore-submodules=none", old, new, "--", *(f":(literal,top){p}" for p in paths))


def changes_since(old: tuple[str, str], new: tuple[str, str]) -> bytes:
    """What the PR changed between two (merge base, head) states.

    Replays the reviewed change onto the new merge base and compares the result with
    the new head. This compares contents, so it does not matter how the branch got
    there: a clean merge, rebase, amend or squash leaves nothing. For a file with a
    merge conflict, the PR's whole diff of that file counts as changed.
    """
    replay = subprocess.run(
        [*GIT, "merge-tree", "--write-tree", "--name-only", "--no-messages", "-z",
         f"--merge-base={old[0]}", old[1], new[0]],
        capture_output=True,
    )
    if replay.returncode not in (0, 1):
        replay.check_returncode()
    tree, *conflicts = (os.fsdecode(x) for x in replay.stdout.split(b"\0") if x)
    changes = diff(tree, new[1])
    if conflicts:
        changes += diff(*new, *conflicts)
    return changes


def last_run(summary: str) -> str:
    m = MARKER_RE.search(summary)
    return m[1] if m else "none"


def decide(context: Path, base_ref: str, event: str) -> tuple[str, bytes]:
    markers = MARKER_RE.findall((context / "prior-review.md").read_text())
    if event != "pull_request" or len(markers) != 1 or markers[0][1] == "-" or markers[0][2] != base_ref:
        return "full", b""
    last = markers[0][1]
    # A rewritten branch no longer contains the reviewed commit. GitHub still serves it
    # by SHA; if it ever does not, this fails and everything is reviewed.
    git("fetch", "--quiet", "origin", last)
    old, new = ((git("merge-base", f"origin/{base_ref}", head).decode().strip(), head)
                for head in (last, git("rev-parse", "HEAD").decode().strip()))
    changes = changes_since(old, new)
    if not changes:
        return "none", b""
    if (context / "author-repo-permission.txt").read_text().strip() not in ("admin", "write"):
        return "full", b""
    return "changes", changes


def main() -> int:
    context, base_ref, event = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
    try:
        mode, patch = decide(context, base_ref, event)
    except subprocess.CalledProcessError as e:
        print(f"::warning::cannot compare with the last review, reviewing everything: {e}")
        mode, patch = "full", b""
    if mode == "changes":
        (context / "changes.patch").write_bytes(patch)
    print(f"Scope of this review: {mode} ({len(patch)} bytes changed since the last one)")
    with open(os.environ["GITHUB_OUTPUT"], "a") as f:
        f.write(f"mode={mode}\nstarted_from={last_run((context / 'prior-review.md').read_text())}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
