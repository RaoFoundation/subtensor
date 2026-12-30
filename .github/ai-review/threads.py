#!/usr/bin/env python3
"""
The review threads of a PR, as GitHub has them now. They are the only memory of the AI
review: a finding is open, fixed or decided because its thread says so.

  key       ID of the finding, from the marker in a thread that this review opened;
            null in all other threads. A finding keeps it if it needs a new thread.
  severity  From the first comment. A later review cannot change it.
  fixed     This review closed the thread: the problem was gone, never was one, or has a
            newer thread. If it comes back, it gets a new thread.
  closed_by Somebody with write access who closed the thread: that is a decision.
  answered  Somebody has written in the thread since this review last did.
  open      Neither fixed nor decided. A thread that somebody without write access
            closed is still open, until a newer thread for the finding replaces it.

Usage: threads.py <owner/repo> <pr>   (prints JSON)
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
import time
from typing import Any

BOT = "github-actions"
SEVERITIES = ["CRITICAL", "HIGH", "MEDIUM", "LOW"]
BLOCKING = {"CRITICAL", "HIGH"}
KEY_RE = re.compile(r"<!-- ai-review:finding ([0-9a-f]{8}) -->")

QUERY = """
query($owner: String!, $name: String!, $number: Int!, $endCursor: String) {
  repository(owner: $owner, name: $name) { pullRequest(number: $number) {
    reviewThreads(first: 50, after: $endCursor) {
      pageInfo { hasNextPage endCursor }
      nodes {
        id isResolved path line resolvedBy { login }
        first: comments(first: 1) { nodes { ...comment } }
        newest: comments(last: 50) { nodes { ...comment } }
      }
    }
  } }
}
fragment comment on PullRequestReviewComment { url createdAt body author { login __typename } }
"""


def gh(*args: str, body: dict | None = None) -> Any:
    """Call gh api; raises RuntimeError on failure. Only a call without a body is tried
    again: after an error, something may have been created all the same."""
    cmd = ["gh", "api", *args, *(["--input", "-"] if body is not None else [])]
    for wait in (5, 20, 0) if body is None else (0,):
        proc = subprocess.run(cmd, input=json.dumps(body) if body is not None else None,
                              capture_output=True, text=True, check=False)
        if proc.returncode == 0:
            return json.loads(proc.stdout or "{}")
        if "HTTP 404" in proc.stderr:
            break
        time.sleep(wait)
    raise RuntimeError(f"gh api {' '.join(args)[:200]}: {proc.stdout} {proc.stderr}")


def can_write(repo: str, login: str) -> bool:
    try:
        return gh(f"repos/{repo}/collaborators/{login}/permission")["permission"] in ("admin", "write")
    except RuntimeError as e:
        if "HTTP 404" in str(e):  # no collaborator
            return False
        raise


def read_threads(repo: str, pr: int) -> list[dict]:
    owner, name = repo.split("/")
    pages = gh("graphql", "--paginate", "--slurp", "-f", f"query={QUERY}",
               "-F", f"owner={owner}", "-F", f"name={name}", "-F", f"number={pr}")
    writers: dict[str, bool] = {}

    def person_with_write_access(who: dict | None) -> str | None:
        login = (who or {}).get("login", "")
        # GitHub gives some bots the type User, so the name counts as well.
        if not login or who.get("__typename") == "Bot" or login.endswith("[bot]"):
            return None
        if login not in writers:
            writers[login] = can_write(repo, login)
        return login if writers[login] else None

    def by_us(comment: dict) -> bool:
        return comment["author"] == {"login": BOT, "__typename": "Bot"}

    threads = []
    for page in pages:
        for t in page["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]:
            first = t["first"]["nodes"][0]
            comments = [first] + [c for c in t["newest"]["nodes"] if c["url"] != first["url"]]
            key = KEY_RE.search(first["body"]) if by_us(first) else None
            head = re.match(r"\*\*\[(\w+)\] (.*?)\*\*", first["body"])
            threads.append({
                "id": t["id"], "number": int(first["url"].rsplit("_r", 1)[1]),
                "key": key[1] if key else None,
                # Somebody may have edited the heading. Then it counts as HIGH.
                "severity": head[1] if head and head[1] in SEVERITIES else "HIGH" if key else None,
                "title": head[2] if head else "Earlier finding",
                "url": first["url"], "path": t["path"], "line": t["line"],
                "resolved": t["isResolved"],
                "closed_by": person_with_write_access(t["resolvedBy"]) if t["isResolved"] else None,
                "fixed": t["isResolved"] and (t["resolvedBy"] or {}).get("login") in (BOT, f"{BOT}[bot]"),
                "answered": not by_us(comments[-1]),
                "comments": [{"author": (c["author"] or {}).get("login"), "createdAt": c["createdAt"],
                              "write_access": bool(person_with_write_access(c["author"])),
                              "body": c["body"]} for c in comments],
            })
    threads.sort(key=lambda t: t["number"])
    newest = newest_threads(threads)
    for t in threads:
        t["open"] = bool(t["key"] and not t["fixed"] and not t["closed_by"]
                         and (not t["resolved"] or newest[t["key"]] is t))
    return threads


def reply(repo: str, pr: int, t: dict, message: str) -> None:
    gh("-X", "POST", f"repos/{repo}/pulls/{pr}/comments/{t['number']}/replies", body={"body": message})


def close_thread(repo: str, pr: int, t: dict, message: str) -> bool:
    """Answer in the thread, then close it."""
    # A thread that somebody else closed only becomes ours if it is opened first.
    steps = ["unresolveReviewThread"] * t["resolved"] + ["resolveReviewThread"]
    try:
        reply(repo, pr, t, message)
        for step in steps:
            gh("graphql", "-F", f"id={t['id']}", "-f",
               f"query=mutation($id: ID!) {{ {step}(input: {{threadId: $id}}) {{ thread {{ id }} }} }}")
    except RuntimeError as e:
        print(f"::warning::cannot close {t['url']}: {e}", file=sys.stderr)
        return False
    return True


def newest_threads(threads: list[dict]) -> dict[str, dict]:
    """The newest thread of each finding of this review, by key."""
    return {t["key"]: t for t in threads if t["key"]}


if __name__ == "__main__":
    print(json.dumps(read_threads(sys.argv[1], int(sys.argv[2])), indent=1))
