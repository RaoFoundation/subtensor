#!/usr/bin/env bash
# Fail-closed, paginated npm publish turn coordinator across all 4 npm publish
# jobs (release-train stable & rc, publish-ts-stable, watch-mainnet-release).

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}" "${TS_PUBLISH_JOB_NAME:?}"
max_wait="${TS_PUBLISH_TURN_TIMEOUT_SECONDS:-900}"
poll_sec="${TS_PUBLISH_TURN_POLL_SECONDS:-10}"
settle_sec="${TS_PUBLISH_TURN_SETTLE_SECONDS:-15}"
deadline=$(( $(date +%s) + max_wait ))

TURN_STEP="Acquire npm publish turn"
PUBLISH_STEP="Publish to npm"
WORKFLOW_SPECS=(
  'release-train.yml|["Publish stable TypeScript once mainnet runs this upgrade","Publish TypeScript SDK rc to npm"]'
  'publish-ts-stable.yml|["Publish stable TypeScript packages to npm"]'
  'watch-mainnet-release.yml|["Publish TypeScript packages to npm"]'
)

my_started=""
my_job_id=""
while true; do
  jobs=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/runs/${GITHUB_RUN_ID}/jobs?filter=latest&per_page=100") \
    || { echo "::error::GitHub API error resolving own publish turn; failing closed." >&2; exit 1; }
  info=$(jq -r --arg job "$TS_PUBLISH_JOB_NAME" --arg turn "$TURN_STEP" '
    first((if type == "array" then .[] else . end) | .jobs[]?
      | select(.name == $job and .status == "in_progress")
      | (first(.steps[]? | select(.name == $turn) | .started_at) // "") as $ts
      | select($ts != "") | "\($ts)\t\(.id)") // ""' <<<"$jobs")
  if [ -n "$info" ]; then
    IFS=$'\t' read -r my_started my_job_id <<<"$info"
    break
  fi
  [ "$(date +%s)" -lt "$deadline" ] || { echo "::error::Timed out waiting for own turn step started_at." >&2; exit 1; }
  sleep 2
done

# Returns: 0 = blocker printed | 1 = definitively clear | 2 = API/parse error (fail-closed)
find_blocker() {
  local spec wf jobs_filter raw run_ids run_id jobs_json blocker
  for spec in "${WORKFLOW_SPECS[@]}"; do
    wf="${spec%%|*}"; jobs_filter="${spec#*|}"
    raw=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?status=in_progress&per_page=100") || return 2
    run_ids=$(jq -r '(if type == "array" then .[] else . end) | .workflow_runs[]? | select(.head_branch == "main") | .id' <<<"$raw") || return 2
    for run_id in $run_ids; do
      jobs_json=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100") || return 2
      blocker=$(jq -r \
        --argjson names "$jobs_filter" --arg turn "$TURN_STEP" --arg pub "$PUBLISH_STEP" \
        --arg my_ts "$my_started" --argjson my_run "$GITHUB_RUN_ID" --argjson my_jid "$my_job_id" --argjson other_run "$run_id" '
        [(if type == "array" then .[] else . end) | .jobs[]?
          | select((.name as $n | $names | index($n) != null) and .status == "in_progress")
          | select(($other_run != $my_run) or (.id != $my_jid))
          | (first(.steps[]? | select(.name == $turn) | .started_at) // "") as $ts
          | (first(.steps[]? | select(.name == $pub) | .status) // "") as $ps
          | select($ts != "" and $ps != "completed")
          | select(($ps == "in_progress") or ($ts < $my_ts) or ($ts == $my_ts and ($other_run < $my_run or ($other_run == $my_run and .id < $my_jid))))
          | "\($other_run)#\(.id)"] | first // ""' <<<"$jobs_json") || return 2
      [ -z "$blocker" ] || { printf '%s (%s)\n' "$wf" "$blocker"; return 0; }
    done
  done
  return 1
}

settled=false
while true; do
  rc=0; blocker=$(find_blocker) || rc=$?
  [ "$rc" -lt 2 ] || { echo "::error::GitHub API error while checking concurrent npm publishers; failing closed." >&2; exit 1; }
  if [ "$rc" -eq 1 ]; then
    [ "$settled" = true ] || [ "$settle_sec" -le 0 ] && exit 0
    settled=true; sleep "$settle_sec"; continue
  fi
  settled=false
  [ "$(date +%s)" -lt "$deadline" ] || { echo "::error::Timed out waiting for concurrent npm publisher ($blocker) to finish." >&2; exit 1; }
  echo "Waiting for concurrent npm publisher ($blocker) before uploading..."
  sleep "$poll_sec"
done
