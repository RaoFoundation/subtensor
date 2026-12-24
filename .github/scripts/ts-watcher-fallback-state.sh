#!/usr/bin/env bash
# Fail-closed, paginated check for single scheduled watch-mainnet-release TS fallback (M1).
# Usage: ts-watcher-fallback-state.sh [RELEASE_PUBLISHED_AT_ISO]

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}"
wf_runs="repos/$GITHUB_REPOSITORY/actions/workflows/watch-mainnet-release.yml/runs"
ts_jobs='["Build bittensor-ts native addons","Build the stable TypeScript SDK distribution","Publish TypeScript packages to npm"]'

for status in waiting in_progress queued; do
  raw=$(gh_api --paginate --slurp "${wf_runs}?status=${status}&per_page=100")
  for run_id in $(jq -r --argjson self "$GITHUB_RUN_ID" '(if type == "array" then .[] else . end) | .workflow_runs[]? | select(.head_branch == "main" and .id != $self) | .id' <<<"$raw"); do
    jobs=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100")
    owns=$(jq -r --argjson ts "$ts_jobs" '
      [(if type == "array" then .[] else . end) | .jobs[]?] as $all
      | any($all[]; (.name == "Compare chain spec_version with main" or (.name as $n | $ts | index($n) != null)) and .status != "completed")' <<<"$jobs")
    if [ "$owns" = "true" ]; then
      echo "Another watcher run ($run_id, status=$status) already owns TypeScript recovery; skipping duplicate fallback." >&2
      echo "ts_auto_fallback=false"; exit 0
    fi
  done
done

q="${wf_runs}?status=completed&per_page=100${1:+&created=%3E%3D$1}"
raw_done=$(gh_api --paginate --slurp "$q")
for run_id in $(jq -r --argjson self "$GITHUB_RUN_ID" '(if type == "array" then .[] else . end) | .workflow_runs[]? | select(.head_branch == "main" and .id != $self) | .id' <<<"$raw_done"); do
  jobs=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100")
  failed=$(jq -r --argjson ts "$ts_jobs" '
    first((if type == "array" then .[] else . end) | .jobs[]?
      | select((.name as $n | $ts | index($n) != null) and (.conclusion == "failure" or .conclusion == "cancelled" or .conclusion == "timed_out"))
      | "\(.name)=\(.conclusion)") // ""' <<<"$jobs")
  if [ -n "$failed" ]; then
    echo "Prior watcher run $run_id already attempted TypeScript recovery ($failed); dispatch watch-mainnet-release.yml (retry_target=ts) manually to retry." >&2
    echo "ts_auto_fallback=false"; exit 0
  fi
done
echo "ts_auto_fallback=true"
