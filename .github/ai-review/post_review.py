#!/usr/bin/env python3
"""
Post the review to a PR.

Input: the JSON that Codex wrote against `codex-output-schema.json`. It is data: nothing
in it is run.

The review threads on GitHub are the only memory, see threads.py:

  - A CRITICAL, HIGH or MEDIUM finding gets a thread: on its line, else on the changed
    file it names, else on the first changed file. It does not get another one while
    its thread is open, or after somebody with write access closed it, unless it is
    CRITICAL or HIGH now and the thread is less serious. Then the new one replaces it.
  - When the problem is gone, or an answer showed that it never was one, the review says
    so in the thread and closes it. If the finding stays although somebody answered, it
    says why, once per answer.
  - A thread that somebody without write access closed is opened again as a new one.
  - The check is red if a CRITICAL or HIGH thread is open at the end. If a thread
    cannot be opened or closed, the commit does not count as reviewed.
  - A result is applied only once, and only if no other round was published since it was
    made. Otherwise only the threads count if this commit has a published review, as for
    a PR that did not change; if it has none, the job fails.

LOW findings and likely nits are only lines in the summary comment. That comment is
output; only its last line is read again, by scope.py.

Two cases have no threads, so there the result of this round decides: a PR that the
review calls malicious, and SUMMARY_ONLY=true.

Usage:
  GH_TOKEN=... MODE=full STARTED_FROM=none python3 post_review.py \
    --pr 2668 --repo RaoFoundation/subtensor --commit-sha <sha> --base-ref main \
    --input /tmp/ai-review-result

The input directory holds review.json, unless MODE is none, and pr-files.json and
review-threads.json as the review saw them.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

from scope import MARKER_RE, last_run
from threads import BLOCKING, BOT, SEVERITIES, close_thread, gh, newest_threads, read_threads, reply

RANK = {severity: n for n, severity in enumerate(SEVERITIES)}
SUMMARY_MARKER = "<!-- ai-review:summary -->"
HEADING = "# 🔍 AI review"
NOTICE_BEGIN, NOTICE_END = "<!-- ai-review:notice -->", "<!-- ai-review:notice-end -->"
NOTICE_RE = re.compile(f"{NOTICE_BEGIN}.*?{NOTICE_END}", re.DOTALL)


def finding_key(*parts: str) -> str:
    return hashlib.sha1(":".join(parts).encode()).hexdigest()[:8]


def finding_text(f: dict) -> str:
    return (f"{f['description'].strip()}\n\n**Impact:** {f['impact'].strip()}\n\n"
            f"**Decision:** {f['decision'].strip()}")


def thread_for(f: dict) -> dict:
    """What a new thread needs, from a finding of this round."""
    body = f"**[{f['severity']}] {f['title']}**\n\n{finding_text(f)}"
    if f.get("suggestion"):
        body += "\n\n```suggestion\n" + f["suggestion"].rstrip("\n") + "\n```"
    c = {"severity": f["severity"], "title": f["title"], "where": f["where"],
         "body": f"{body}\n\n<!-- ai-review:finding {f['key']} -->\n", "on_line": None}
    if "path" in f:
        c["on_line"] = {"path": f["path"], "line": f["line"], "side": f["side"]}
        if f["start_line"] is not None:
            c["on_line"] |= {"start_line": f["start_line"], "start_side": f["side"]}
    return c


def thread_again(t: dict) -> dict:
    """The same for a thread that somebody without write access closed. Its suggestion
    may no longer fit the line."""
    body = re.sub(r"```suggestion\n.*?\n```\n*", "", t["comments"][0]["body"], flags=re.DOTALL)
    on_line = {"path": t["path"], "line": t["line"], "side": "RIGHT"} if t["line"] else None
    return {"severity": t["severity"], "title": t["title"], "where": where(t), "body": body, "on_line": on_line}


def open_thread(repo: str, pr: int, commit_sha: str, c: dict, paths: list[str]) -> str | None:
    """Returns the link, or None after an error. Then only GitHub knows whether the
    thread exists."""
    named = max((p for p in paths if p in c["where"]), key=len, default=None)
    body = c["body"] if "**Where:**" in c["body"] else f"{c['body']}\n**Where:** `{c['where']}`\n"
    places = [{**c["on_line"], "body": c["body"]}] if c["on_line"] else []
    places += [{"path": p, "subject_type": "file", "body": body} for p in dict.fromkeys([named, *paths[:1]]) if p]
    for place in places:
        try:
            return gh("-X", "POST", f"repos/{repo}/pulls/{pr}/comments",
                      body={"commit_id": commit_sha, **place})["html_url"]
        except RuntimeError as e:
            print(f"::warning::no thread for {c['where']}: {e}", file=sys.stderr)
            if "HTTP 422" not in str(e):  # a 422 means that the place is not in the diff
                break
    return None


def where(f: dict) -> str:
    if "path" in f:
        return f"{f['path']}:{f['line']}" if f["line"] else f["path"]
    return f.get("approximate_location") or "—"


def code(text: str) -> str:
    return "`" + " ".join(text.replace("`", "").replace("|", "/").split())[:300] + "`"


def one_line(text: str, limit: int) -> str:
    """Text of the model as part of one line, without HTML outside of code spans."""
    # A backslash hides a backtick from Markdown, but not from this pattern.
    text = re.sub(r"\\+`", "`", " ".join(text.split()))[:limit]
    return re.sub(r"(?<!`)(`+)(?!`).+?(?<!`)\1(?!`)|<", lambda m: "&lt;" if m[0] == "<" else m[0], text)


def render_summary(
    doc: dict, verdict: str, commit_sha: str, rows: list[dict], details: list[dict],
    low: list[dict], nits: list[dict], notes: list[str],
) -> str:
    parts = [f"**VERDICT:** {verdict} for commit {commit_sha[:9]}", "", doc["scrutiny_note"].strip()[:1000]]
    if doc["unread_files"]:
        parts += ["", "⚠️ **Not read in full:** " + ", ".join(code(p) for p in doc["unread_files"][:100])
                  + ". The next round reviews everything again."]
    if doc["summary_markdown"].strip():
        parts += ["", doc["summary_markdown"].strip()[:5000]]
    parts += ["", "## Findings", ""]
    if rows:
        parts += ["| Sev | File | Finding |  |", "| --- | --- | --- | --- |"]
    for r in sorted(rows, key=lambda r: RANK[r["severity"]]):
        title = one_line(r["title"], 200).replace("|", "\\|")
        link = f"[thread]({r['url']})" if r.get("url") else "below"
        parts.append(f"| **{r['severity']}** | {code(r['where'])} | {title} | {link} |")
    if low:
        parts += ["", "**Low**", ""]
        parts += ["- " + one_line(f"{code(f['where'])} **{f['title']}** {f['description']} {f['decision']}", 600)
                  for f in low]
    if not rows and not low:
        parts.append("_No findings._")
    if nits:
        parts += ["", f"<details><summary>Likely nits ({len(nits)})</summary>", ""]
        parts += ["- " + one_line(f"{f['severity']} {code(f['where'])} **{f['title']}** {f['description']}", 400)
                  for f in nits]
        parts += ["", "</details>"]
    for f in details:
        parts += ["", f"**[{f['severity']}] {f['title']}** ({code(f['where'])})", "", finding_text(f)]
    if notes:
        parts += ["", "## Earlier findings", "", *notes]
    parts += ["", "## Conclusion", "", doc["conclusion_markdown"].strip()]
    return "\n".join(parts)


def write_summary(repo: str, pr: int, body: str, prior: dict | None) -> str:
    """Create or edit the summary comment; returns its URL."""
    comment = {"body": f"{SUMMARY_MARKER}\n\n{HEADING}\n\n{body}\n"}
    if prior:
        return gh("-X", "PATCH", f"repos/{repo}/issues/comments/{prior['id']}", body=comment)["html_url"]
    return gh("-X", "POST", f"repos/{repo}/issues/{pr}/comments", body=comment)["html_url"]


def post_failure(
    repo: str, pr: int, prior: dict | None, commit_sha: str, message: str, marker: str = ""
) -> int:
    """Say in the summary comment that this commit is not reviewed. The last review stays
    below, with its marker, so the next round covers everything since then. A new marker
    replaces that one."""
    print(f"::error::{message}")
    text = f"⚠️ **Commit {commit_sha[:9]} has not been reviewed.** {message[:4000]}"
    last = NOTICE_RE.sub("", prior["body"].split(HEADING, 1)[-1]).strip() if prior else ""
    if last:
        text += "\n\nWhat follows is the last finished review."
    if marker:
        last = MARKER_RE.sub("", last) + marker
    write_summary(repo, pr, f"{NOTICE_BEGIN}\n{text}\n{NOTICE_END}\n\n{last}", prior)
    return 1


def fill_pr_body(repo: str, pr: int, proposed: str) -> str:
    """Write the proposed description if there is none yet: empty, or exactly the template."""
    template = Path(__file__).parent.parent / "pull_request_template.md"
    try:
        body = (gh(f"repos/{repo}/pulls/{pr}")["body"] or "").replace("\r\n", "\n").strip()
        if body not in ("", template.read_text().strip() if template.exists() else ""):
            return ""
        gh("-X", "PATCH", f"repos/{repo}/pulls/{pr}", body={"body": proposed})
    except RuntimeError as e:
        print(f"::warning::the description was not filled: {e}", file=sys.stderr)
        return ""
    return "_The description was empty; the review has filled it. Please check._\n\n"


def find_summary(repo: str, pr: int) -> dict | None:
    """The summary comment of this reviewer's own account."""
    pages = gh("--paginate", "--slurp", f"repos/{repo}/issues/{pr}/comments?per_page=100")
    return next((c for page in pages for c in page
                 if c["user"]["login"] == f"{BOT}[bot]" and SUMMARY_MARKER in c["body"]), None)


NOTHING: dict[str, Any] = {
    "verdict": "REVIEWED", "scrutiny_note": "", "summary_markdown": "", "conclusion_markdown": "",
    "inline_findings": [], "off_diff_findings": [], "open_threads": [], "unread_files": [],
    "proposed_pr_body": None,
}


def load_review(raw: str) -> dict:
    """Parse the model output; raises ValueError with what is wrong."""
    doc = json.loads(raw)
    wrong = [k for k, v in NOTHING.items() if not isinstance(doc, dict) or k not in doc
             or not isinstance(doc[k], (str, type(None)) if v is None else type(v))]
    if wrong:
        raise ValueError("missing or of the wrong type: " + ", ".join(wrong))
    for f in doc["inline_findings"]:
        if "<!--" in (f["suggestion"] or ""):  # it could carry a marker, and must stay exact
            f["suggestion"] = None
    doc = without_comments(doc)
    for f in doc["inline_findings"] + doc["off_diff_findings"]:
        f["title"] = " ".join(f["title"].split()).replace("**", "")
        f["where"] = " ".join(where(f).split())
        # Nobody has to look for a CRITICAL finding among the nits.
        f["likely_nit"] &= f["severity"] != "CRITICAL" and doc["verdict"] != "MALICIOUS"
    return doc


def without_comments(value: Any) -> Any:
    """The model has read text from the PR. The markers are HTML comments, so its
    output must not contain any."""
    if isinstance(value, str):
        return value.replace("<!--", "< !--")
    if isinstance(value, dict):
        return {k: without_comments(v) for k, v in value.items()}
    return [without_comments(v) for v in value] if isinstance(value, list) else value


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--pr", required=True, type=int)
    p.add_argument("--repo", required=True)
    p.add_argument("--commit-sha", required=True)
    p.add_argument("--base-ref", required=True)
    p.add_argument("--input", required=True, type=Path, help="Directory with the result")
    args = p.parse_args()
    unchanged = os.environ["MODE"] == "none"  # no new review, only a look at the threads
    summary_only = os.environ.get("SUMMARY_ONLY") == "true"

    prior = find_summary(args.repo, args.pr)
    fail = (args.repo, args.pr, prior, args.commit_sha)
    published = last_run(prior["body"]) if prior else "none"
    if os.environ["STARTED_FROM"] and published not in ("none", os.environ["STARTED_FROM"]):
        if MARKER_RE.search(prior["body"])[2] != args.commit_sha:
            print("::error::Another round was published since this result was made. Rerun all jobs.")
            return 1
        print("::notice::This commit has a published review. Only the threads count.")
        unchanged = True
    # Codex leaves no result, or an empty one, if it fails.
    result = args.input / "review.json"
    raw = result.read_text().strip() if result.exists() else ""
    if not (args.input / "pr-files.json").exists() or not (raw or unchanged):
        return post_failure(*fail, "The review failed, was cancelled or ran out of time; see the workflow "
                                   "log. Rerun all jobs.")
    doc = NOTHING
    if not unchanged:
        try:
            doc = load_review(raw)
        except ValueError as e:
            print(raw)
            return post_failure(*fail, f"The model's output is not usable: {e}. Rerun all jobs.")
        if doc["verdict"] not in ("REVIEWED", "MALICIOUS"):
            return post_failure(*fail, "The model declined the review. Rerun all jobs. " + doc["summary_markdown"])
    if doc["proposed_pr_body"]:
        doc["summary_markdown"] = (fill_pr_body(args.repo, args.pr, doc["proposed_pr_body"])
                                   + doc["summary_markdown"])
    # After an error with a thread, everything is reviewed again. The run stays the one
    # before, so that this result can also be applied once more.
    not_reviewed = f"\n\n<!-- ai-review:run {published} - {args.base_ref} -->"

    threads = read_threads(args.repo, args.pr)
    by_number = {t["number"]: t for t in threads}
    newest = newest_threads(threads)

    # Which findings need a thread?
    wanted: dict[str, dict] = {}
    decided: dict[str, dict] = {}
    still_reported: dict[str, str] = {}  # descriptions by key
    reported = sorted(doc["inline_findings"] + doc["off_diff_findings"], key=lambda f: RANK[f["severity"]])
    for f in reported:
        f["key"] = by_number.get(f["thread"], {}).get("key")
        if not f["key"] or f["key"] in still_reported:  # new, or a second one for the same thread
            f["key"] = finding_key(f["where"], f["title"].lower())
            if still_reported.get(f["key"], f["description"]) != f["description"]:
                f["key"] = finding_key(f["where"], f["title"].lower(), f["description"])
        still_reported.setdefault(f["key"], f["description"])
        t = newest.get(f["key"])
        more_serious = t and f["severity"] in BLOCKING and RANK[f["severity"]] < RANK[t["severity"]]
        if t and t["closed_by"] and not (more_serious and not f["likely_nit"]):
            decided[f["key"]] = t
        elif not f["likely_nit"] and f["severity"] != "LOW" and (not t or t["fixed"] or more_serious):
            wanted.setdefault(f["key"], thread_for(f))

    # What does the review say about its open threads?
    notes = [f"- 🤝 Closed by {t['closed_by']}, still in the code: [{t['title']}]({t['url']})"
             for t in decided.values()]
    seen_file = args.input / "review-threads.json"
    seen = json.loads(seen_file.read_text()) if seen_file.exists() else []
    last_seen = {t["number"]: t["comments"][-1] for t in seen}
    closed = []
    failed = False
    for entry in doc["open_threads"]:
        t = by_number.get(entry["thread"])
        if t and t["open"]:
            label = "➡️ Still there"
            if entry["status"] != "still_there" and t["key"] not in still_reported:
                word = f"Fixed in {args.commit_sha[:9]}" if entry["status"] == "fixed" else "Withdrawn"
                label = f"✅ {word}"
                if close_thread(args.repo, args.pr, t, f"{word}. {entry['note']}"):
                    closed.append(t)
                else:
                    failed = True
                    label += ", but the thread could not be closed and still counts. The next round tries again"
            # An answer that came during the review has not been read yet.
            elif (entry["status"] == "still_there" and t["answered"]
                  and last_seen.get(t["number"]) == t["comments"][-1]):
                try:
                    reply(args.repo, args.pr, t, f"The finding stays. {entry['note']}")
                except RuntimeError as e:  # nobody has answered then, so the next round does
                    print(f"::warning::no reply in {t['url']}: {e}", file=sys.stderr)
            notes.append(f"- {label}: [{t['title']}]({t['url']}) — {one_line(entry['note'], 500)}")
    for t in threads:
        if t["open"] and t["resolved"] and t not in closed:
            wanted.setdefault(t["key"], thread_again(t))

    # Open them, then see what is on GitHub.
    if summary_only:
        rows = [f for f in reported if not f["likely_nit"] and f["severity"] != "LOW"]
    else:
        paths = [f["path"] for f in json.loads((args.input / "pr-files.json").read_text())["files"]]
        for c in wanted.values():
            c["url"] = open_thread(args.repo, args.pr, args.commit_sha, c, paths)
        last = max(by_number, default=0)
        threads = read_threads(args.repo, args.pr)
        for t in threads:
            if t["number"] > last and t["key"] in wanted:
                wanted[t["key"]]["url"] = t["url"]
        missing = [c for c in wanted.values() if not c["url"]]
        if missing:
            texts = "\n\n".join(c["body"] for c in missing)
            return post_failure(
                *fail, f"GitHub did not open a thread for {len(missing)} finding(s). Rerun the failed job.\n\n{texts}",
                not_reviewed)
        newest = newest_threads(threads)
        for t in threads:  # older threads for the same finding
            if t["open"] and not t["resolved"]:
                new = wanted.get(t["key"], newest[t["key"]])
                if (new["url"] != t["url"] and new.get("open", True)
                        and RANK[new["severity"]] <= RANK[t["severity"]]):
                    if close_thread(args.repo, args.pr, t, f"Replaced by {new['url']}."):
                        closed.append(t)
                    else:
                        failed = True
        # A thread that was opened a moment ago may not be in the list yet.
        gone = {t["number"] for t in closed}
        rows = [{**t, "where": where(t)} for t in threads if t["open"] and t["number"] not in gone]
        rows += [c for c in wanted.values() if c["url"] not in {t["url"] for t in threads}]

    red = [r for r in rows if r["severity"] in BLOCKING]
    verdict = "MALICIOUS" if doc["verdict"] == "MALICIOUS" else "BLOCK" if red else "PASS"
    for r in red:
        print(f"::error::{r['severity']}: {r['title']} {r.get('url', '')}")
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        if not unchanged:
            shown = [f for f in reported if f["key"] not in decided]
            body = render_summary(
                doc, verdict, args.commit_sha, rows, rows if summary_only else [],
                [f for f in shown if f["severity"] == "LOW" and not f["likely_nit"]],
                [f for f in shown if f["likely_nit"]], notes)
            if len(body) > 60000:  # GitHub's limit is 65,536, and a failure may add a notice
                print(body)
                body = body[:60000] + "\n\n_(shortened, the full text is in the workflow log)_"
            run = f"{os.environ['GITHUB_RUN_ID']}.{os.environ['GITHUB_RUN_ATTEMPT']}"
            # Without a commit in the marker, the next round reviews everything.
            again = doc["unread_files"] or verdict == "MALICIOUS" or summary_only
            body += not_reviewed if failed else (
                f"\n\n<!-- ai-review:run {run} {'-' if again else args.commit_sha} {args.base_ref} -->")
            out.write(f"posted_url={write_summary(args.repo, args.pr, body, prior)}\n")
        elif prior:  # No new text, but the threads may have changed the verdict.
            line = f"**VERDICT:** {verdict} for commit {args.commit_sha[:9]}. The text below is from the last review."
            body = re.sub(r"^\*\*VERDICT:\*\* .*", line, NOTICE_RE.sub("", prior["body"]), count=1, flags=re.MULTILINE)
            if body != prior["body"]:
                gh("-X", "PATCH", f"repos/{args.repo}/issues/comments/{prior['id']}", body={"body": body})
        out.write(f"verdict={verdict}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
