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

set -uo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=gh-api-retry.sh
source "$script_dir/gh-api-retry.sh"

commit="${1:?commit required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
python_job="Publish stable Python once mainnet runs this upgrade"
python_step="Publish to PyPI"
docs_job="Deploy production docs once mainnet runs this upgrade"
docs_step="Deploy to Vercel (production)"
ts_job="Publish stable TypeScript once mainnet runs this upgrade"
ts_step="Publish to npm"

python=false
docs=false
ts=false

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
