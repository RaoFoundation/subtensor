#!/usr/bin/env bash
# Pre-fetch all GitHub context the review might want, so the Codex step
# itself does not need GH_TOKEN or network access. Outputs JSON / text files
# under $OUTPUT_DIR (default /tmp/ai-review-context). Run with `set -e` so any
# fetch failure aborts the workflow rather than producing a partial picture.

set -euo pipefail

: "${PR_NUMBER:?PR_NUMBER required}"
: "${REPO:?REPO required (e.g. RaoFoundation/subtensor)}"
: "${GH_TOKEN:?GH_TOKEN required (used here only — NOT passed to Codex)}"
# Fixed at the start of the job, like the checkout.
: "${BASE_REF:?BASE_REF required (base branch of the PR)}"
OUTPUT_DIR="${OUTPUT_DIR:-/tmp/ai-review-context}"

mkdir -p "$OUTPUT_DIR"
echo "Prefetching context to $OUTPUT_DIR"

# Retry wrappers for `gh` calls. GitHub's GraphQL endpoint hands out frequent
# transient 502/504s, sometimes for sustained periods. Captures stdout to a
# temp file so a partial failed response never ends up redirected into the
# caller's output.
#
#   gh_retry      — 5 attempts, backoff 5/10/20/30s, fail-hard on exhaustion.
#                   Use for critical fetches (PR metadata, diff) where missing
#                   data means we can't review at all.
#   gh_retry_soft — same retry behavior, but on exhaustion writes the given
#                   fallback string to stdout and returns 0. Use for non-
#                   critical signals (author history, related PRs) where
#                   degraded data is better than aborting the whole review.
_gh_retry_inner() {
  local max=5
  local delay=5
  local attempt=1
  local tmp
  tmp=$(mktemp)
  while (( attempt <= max )); do
    if "$@" > "$tmp" 2>/tmp/gh_retry.err; then
      cat "$tmp"
      rm -f "$tmp" /tmp/gh_retry.err
      return 0
    fi
    if (( attempt < max )); then
      echo "::warning::gh call failed (attempt $attempt/$max); retrying in ${delay}s: $*" >&2
      sleep "$delay"
      delay=$(( delay < 30 ? delay * 2 : 30 ))
    fi
    attempt=$(( attempt + 1 ))
  done
  rm -f "$tmp"
  return 1
}

gh_retry() {
  if ! _gh_retry_inner "$@"; then
    echo "::error::gh call failed after all retries: $*" >&2
    cat /tmp/gh_retry.err >&2 2>/dev/null || true
    rm -f /tmp/gh_retry.err
    return 1
  fi
}

gh_retry_soft() {
  local fallback="$1"; shift
  if ! _gh_retry_inner "$@"; then
    echo "::warning::gh call failed after all retries; using fallback: $*" >&2
    cat /tmp/gh_retry.err >&2 2>/dev/null || true
    rm -f /tmp/gh_retry.err
    printf '%s' "$fallback"
  fi
}

# Core PR metadata
gh_retry gh pr view "$PR_NUMBER" --repo "$REPO" \
  --json number,title,body,state,baseRefName,headRefName,author,createdAt,updatedAt,headRepository,headRepositoryOwner,labels,isDraft,mergeable \
  > "$OUTPUT_DIR/pr.json"

# Body only in its own file, so that it is not read twice
jq -r '.body // ""' "$OUTPUT_DIR/pr.json" > "$OUTPUT_DIR/pr-body.md"
jq 'del(.body)' "$OUTPUT_DIR/pr.json" > "$OUTPUT_DIR/pr.json.tmp"
mv "$OUTPUT_DIR/pr.json.tmp" "$OUTPUT_DIR/pr.json"

# The diff and the file list come from the checkout, never from GitHub: a push during
# this job changes what GitHub answers, but not the commit that this review is about.
# The attributes come from the empty tree: a .gitattributes in the PR could hide a file.
HEAD_SHA=$(git rev-parse HEAD)
MERGE_BASE=$(git merge-base "origin/$BASE_REF" "$HEAD_SHA")
# A run that waited until after the merge would review an empty diff and turn green.
if [[ "$MERGE_BASE" == "$HEAD_SHA" ]]; then
  echo "::error::Nothing to review: $HEAD_SHA is already in $BASE_REF."
  exit 1
fi
pr_diff() {
  git --attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904 -c core.quotePath=false diff \
    --no-ext-diff --no-textconv --find-renames --ignore-submodules=none "$@" "$MERGE_BASE" "$HEAD_SHA"
}
pr_diff > "$OUTPUT_DIR/pr-diff.patch"
# With -z, a renamed file is three records: counts with an empty path, old path, new path.
pr_diff --numstat -z | jq -Rs '
  def files: if length < 2 then empty else
      (.[0] | split("\t")) as $n | {additions: $n[0], deletions: $n[1]} as $counts
      | if $n[2] == "" then ({path: .[2], previous_path: .[1]} + $counts), (.[3:] | files)
        else ({path: ($n[2:] | join("\t"))} + $counts), (.[1:] | files) end
    end;
  {files: [split("\u0000") | files]}' > "$OUTPUT_DIR/pr-files.json"

# All PR comments (issue-style). `--paginate` alone writes one JSON array per
# page; `--slurp` wraps them as [[page1], [page2], ...]; we then flatten with
# external `jq 'add'` because `gh api` rejects `--slurp` together with `--jq`.
# pipefail (set at top of script) propagates gh failures through the pipe.
gh_retry gh api "repos/$REPO/issues/$PR_NUMBER/comments?per_page=100" \
  --paginate --slurp \
  | jq 'add' \
  > "$OUTPUT_DIR/pr-comments.json"

# The last summary of this review. Only the comment of the reviewer's own account
# counts: scope.py trusts the state in it, and anyone can write the marker.
jq -r '[.[] | select(.user.login == "github-actions[bot]"
    and (.body | contains("<!-- ai-review:summary -->")))] | first | .body // ""' \
  "$OUTPUT_DIR/pr-comments.json" > "$OUTPUT_DIR/prior-review.md"

# Review threads with their replies: what was found before and what was decided.
python3 "$(dirname "$0")/threads.py" "$REPO" "$PR_NUMBER" > "$OUTPUT_DIR/review-threads.json"

# In-PR commits + their authors (committer != PR author is a real signal)
gh_retry gh api "repos/$REPO/compare/$MERGE_BASE...$HEAD_SHA?per_page=100" --paginate \
  | jq -c '.commits[] | {oid: .sha, author: (.author.login // .commit.author.name),
      committer: (.committer.login // .commit.committer.name), message: .commit.message}' \
  > "$OUTPUT_DIR/pr-commits.json"

# Author profile
AUTHOR=$(jq -r '.author.login' "$OUTPUT_DIR/pr.json")
echo "PR author: $AUTHOR"
# gh calls an app `app/<name>`, the REST API `<name>[bot]`.
PROFILE="$AUTHOR"
[[ "$AUTHOR" != app/* ]] || PROFILE="${AUTHOR#app/}[bot]"
gh_retry gh api "users/$PROFILE" > "$OUTPUT_DIR/author-profile.json"

# Author contribution graph (rough activity signal). GraphQL endpoint is the
# most flake-prone — soft retry with empty fallback so a sustained GitHub
# outage does not block the review.
gh_retry_soft '{}' gh api graphql -f query='
  query($login: String!) {
    user(login: $login) {
      contributionsCollection {
        totalCommitContributions
        totalIssueContributions
        totalPullRequestContributions
        totalPullRequestReviewContributions
        restrictedContributionsCount
      }
    }
  }' -F login="$AUTHOR" > "$OUTPUT_DIR/author-contributions.json"

# Author's history in this repo. Limited to 50 (vs 100) to keep the GraphQL
# query cheap; soft-retry so a flaky API yields a degraded signal rather than
# aborting the whole review.
gh_retry_soft '[]' gh pr list --author "$AUTHOR" --state all --repo "$REPO" --limit 50 \
  --json number,title,state,additions,deletions,createdAt,mergedAt \
  > "$OUTPUT_DIR/author-prs.json"

# Permission level (admin/write => nucleus; everything else => external).
# 404 (non-collaborator) is expected and not an error — bypass retry and
# default to "none" in that case.
if perm=$(gh api "repos/$REPO/collaborators/$AUTHOR/permission" --jq '.permission' 2>/dev/null); then
  echo "$perm" > "$OUTPUT_DIR/author-repo-permission.txt"
else
  echo "none" > "$OUTPUT_DIR/author-repo-permission.txt"
fi

# Other open PRs in the same repo — basis for the duplicate-work
# check. Soft-retry: degraded data here just weakens duplicate-detection.
gh_retry_soft '[]' gh pr list --repo "$REPO" --state open --limit 50 \
  --json number,title,author,baseRefName,headRefName,createdAt \
  > "$OUTPUT_DIR/open-prs.json"

# Cross-reference: which open PRs touch any of the same files as this PR?
echo "[]" > "$OUTPUT_DIR/overlapping-prs.json"
for other in $(jq -r '.[] | .number' "$OUTPUT_DIR/open-prs.json"); do
  if [[ "$other" == "$PR_NUMBER" ]]; then continue; fi
  other_files=$(gh_retry_soft '[]' gh pr view "$other" --repo "$REPO" --json files \
    --jq '[.files[].path]')
  overlap=$(jq --argjson b "$other_files" \
    '[.files[].path | select(. as $f | $b | index($f))] | length' "$OUTPUT_DIR/pr-files.json")
  if [[ "$overlap" -gt 0 ]]; then
    jq --arg n "$other" --argjson o "$overlap" \
      '. += [{number: ($n | tonumber), overlapping_files: $o}]' \
      "$OUTPUT_DIR/overlapping-prs.json" \
      > "$OUTPUT_DIR/overlapping-prs.json.tmp"
    mv "$OUTPUT_DIR/overlapping-prs.json.tmp" "$OUTPUT_DIR/overlapping-prs.json"
  fi
done

echo "Pre-fetched files:"
ls -la "$OUTPUT_DIR"
