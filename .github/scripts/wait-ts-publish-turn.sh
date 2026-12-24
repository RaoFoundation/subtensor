#!/usr/bin/env bash
# Serialize the short stable npm upload phase across release-train.yml,
# publish-ts-stable.yml, and watch-mainnet-release.yml WITHOUT holding a
# GitHub Actions concurrency lock during release-train.yml's 5.5h enactment wait.
#
# Priority rule (deterministic tie-breaker across all 3 workflows):
#   1. Any other in-progress job actively inside "Publish to npm" wins.
#   2. Among jobs simultaneously past their enactment wait, the lower run_id wins.
#   3. release-train.yml runs still in "Wait until mainnet runs this runtime" are ignored.

set -euo pipefail

: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
: "${GITHUB_RUN_ID:?GITHUB_RUN_ID is required}"
max_wait="${TS_PUBLISH_TURN_TIMEOUT_SECONDS:-900}"
poll_sec="${TS_PUBLISH_TURN_POLL_SECONDS:-10}"
deadline=$(( $(date +%s) + max_wait ))

workflows=(
  "release-train.yml:Publish stable TypeScript once mainnet runs this upgrade:Wait until mainnet runs this runtime"
  "publish-ts-stable.yml:Publish stable TypeScript packages to npm:"
  "watch-mainnet-release.yml:Publish TypeScript packages to npm:"
)

blocker_exists() {
  local spec wf job_name wait_step runs run_id jobs blocker
  for spec in "${workflows[@]}"; do
    IFS=':' read -r wf job_name wait_step <<<"$spec"
    runs=$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?status=in_progress&per_page=30" \
      | jq -r '.workflow_runs[]? | select(.head_branch == "main") | .id')
    for run_id in $runs; do
      [ "$run_id" != "$GITHUB_RUN_ID" ] || continue
      jobs=$(gh api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100")
      blocker=$(jq -r --arg job "$job_name" --arg wait "$wait_step" \
        --argjson my_run "$GITHUB_RUN_ID" --argjson other_run "$run_id" '
        [(if type == "array" then .[] else . end) | .jobs[]?
          | select(.name == $job and .status == "in_progress")
          | (if $wait == "" then true
             else ((first(.steps[]? | select(.name == $wait) | .conclusion) // "") == "success") end) as $past_wait
          | (any(.steps[]?; .name == "Publish to npm" and .status == "in_progress")) as $publishing
          | select($past_wait and ($publishing or ($other_run < $my_run)))
          | "\($other_run)"] | first // ""' <<<"$jobs")
      if [ -n "$blocker" ]; then
        echo "${wf} run ${blocker}"
        return 0
      fi
    done
  done
  return 1
}

while blocker=$(blocker_exists); do
  if [ "$(date +%s)" -ge "$deadline" ]; then
    echo "::error::Timed out waiting for concurrent stable npm publisher ($blocker) to finish." >&2
    exit 1
  fi
  echo "Waiting for concurrent stable npm publisher ($blocker) before uploading..."
  sleep "$poll_sec"
done
