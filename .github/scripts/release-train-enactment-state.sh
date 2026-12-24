#!/usr/bin/env bash
# Report whether a release-train run for COMMIT is still publishing, or has
# already published, the stable Python packages, stable TypeScript packages,
# and production docs for its runtime upgrade.
#
# Usage: release-train-enactment-state.sh COMMIT
# Prints:
#   train_publishes_python=true|false
#   train_deploys_docs=true|false
#   train_publishes_ts=true|false
#
# true means a release-train job for COMMIT is still waiting or actively
# publishing (without its publish/deploy step already failed/cancelled), or
# completed successfully with its upload/deploy step succeeding.

set -uo pipefail

commit="${1:?commit required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
python_job="Publish stable Python once mainnet runs this upgrade"
python_step="Publish to PyPI"
docs_job="Deploy production docs once mainnet runs this upgrade"
docs_step="Deploy to Vercel (production)"
ts_job="Publish stable TypeScript once mainnet runs this upgrade"
ts_step="Publish to npm"

gh_api() {
  local delay="${GH_API_RETRY_DELAY:-2}" attempt out rc
  for attempt in 1 2 3; do
    rc=0
    if command -v timeout >/dev/null 2>&1; then
      out=$(timeout 60 gh api "$@") || rc=$?
    else
      out=$(gh api "$@") || rc=$?
    fi
    if [ "$rc" -eq 0 ]; then
      printf '%s\n' "$out"
      return 0
    fi
    [ "$attempt" -lt 3 ] && [ "$delay" -gt 0 ] && sleep "$delay"
  done
  return "$rc"
}

python=false
docs=false
ts=false

# Prints true when the named job is not completed yet (and no step in that job
# has failed/cancelled, nor has the upload/deploy step already been skipped —
# e.g. while running a failure handoff), or completed with conclusion == success
# AND the named step succeeding.
handles() {
  jq -r --arg job "$2" --arg step "$3" '
    [(if type == "array" then .[] else . end)
      | .jobs[]?
      | select(.name == $job)
      | (first(.steps[]? | select(.name == $step) | .conclusion) // "") as $sc
      | ([.steps[]? | .conclusion] | any(. == "failure" or . == "cancelled")) as $any_failed
      | ((.status != "completed") and ($any_failed | not) and ($sc != "skipped"))
        or ((.conclusion == "success") and ($sc == "success"))]
    | any' <<<"$1"
}

# Intentional fail-open fallback after retries: a persistent GitHub API outage
# must not strand a live release without a pending watcher approval.
if runs=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/workflows/release-train.yml/runs?head_sha=${commit}&per_page=100" \
    | jq -r '(if type == "array" then .[] else . end) | .workflow_runs[]? | select(.head_branch == "main") | .id'); then
  for run in $runs; do
    jobs=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/runs/${run}/jobs?filter=latest&per_page=100") || continue
    [ "$(handles "$jobs" "$python_job" "$python_step")" = true ] && python=true
    [ "$(handles "$jobs" "$docs_job" "$docs_step")" = true ] && docs=true
    [ "$(handles "$jobs" "$ts_job" "$ts_step")" = true ] && ts=true
  done
else
  echo "could not list release-train runs for $commit; assuming the train is not publishing" >&2
fi

echo "train_publishes_python=$python"
echo "train_deploys_docs=$docs"
echo "train_publishes_ts=$ts"
