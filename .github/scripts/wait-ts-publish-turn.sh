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
  info=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${GITHUB_RUN_ID}/jobs?filter=latest&per_page=100" \
    'first(pages | .jobs[]? | select(.name == $job and .status == "in_progress") | (first(.steps[]? | select(.name == $turn) | .started_at) // "") as $ts | select($ts != "") | "\($ts)\t\(.id)") // ""' \
    --arg job "$TS_PUBLISH_JOB_NAME" --arg turn "$TURN_STEP") \
    || { echo "::error::GitHub API error resolving own publish turn; failing closed." >&2; exit 1; }
  if [ -n "$info" ]; then
    IFS=$'\t' read -r my_started my_job_id <<<"$info"
    break
  fi
  [ "$(date +%s)" -lt "$deadline" ] || { echo "::error::Timed out waiting for own turn step started_at." >&2; exit 1; }
  sleep 2
done

# Returns: 0 = blocker printed | 1 = definitively clear | 2 = API/parse error (fail-closed)
find_blocker() {
  local spec wf jobs_filter st ids run_id seen blocker
  for spec in "${WORKFLOW_SPECS[@]}"; do
    wf="${spec%%|*}"; jobs_filter="${spec#*|}"
    seen=""
    # H2: multi-job runs (e.g. release-train running publish-ts-rc while propose-mainnet awaits mainnet)
    # report top-level status=waiting, so scan both in_progress and waiting runs.
    for st in in_progress waiting; do
      ids=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?status=${st}&per_page=100" \
        'pages | .workflow_runs[]? | select(.head_branch == "main") | .id') || return 2
      for run_id in $ids; do
        case " $seen " in *" $run_id "*) continue ;; esac
        seen="$seen $run_id"
        blocker=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
          '[pages | .jobs[]?
            | select((.name as $n | $names | index($n) != null) and .status == "in_progress")
            | select(($other_run != $my_run) or (.id != $my_jid))
            | (first(.steps[]? | select(.name == $turn) | .started_at) // "") as $ts
            | (first(.steps[]? | select(.name == $pub) | .status) // "") as $ps
            | select($ts != "" and $ps != "completed")
            | select(($ps == "in_progress") or ($ts < $my_ts) or ($ts == $my_ts and ($other_run < $my_run or ($other_run == $my_run and .id < $my_jid))))
            | "\($other_run)#\(.id)"] | first // ""' \
          --argjson names "$jobs_filter" --arg turn "$TURN_STEP" --arg pub "$PUBLISH_STEP" \
          --arg my_ts "$my_started" --argjson my_run "$GITHUB_RUN_ID" --argjson my_jid "$my_job_id" --argjson other_run "$run_id") || return 2
        if [ -n "$blocker" ]; then
          printf '%s (%s)\n' "$wf" "$blocker"
          return 0
        fi
      done
    done
  done
  return 1
}

settled=false
while true; do
  rc=0; blocker=$(find_blocker) || rc=$?
  if [ "$rc" -ge 2 ]; then
    echo "::error::GitHub API error while checking concurrent npm publishers; failing closed." >&2
    exit 1
  fi
  if [ "$rc" -eq 1 ]; then
    if [ "$settled" = true ] || [ "$settle_sec" -le 0 ]; then
      exit 0
    fi
    settled=true; sleep "$settle_sec"; continue
  fi
  settled=false
  if [ "$(date +%s)" -ge "$deadline" ]; then
    echo "::error::Timed out waiting for concurrent npm publisher ($blocker) to finish." >&2
    exit 1
  fi
  echo "Waiting for concurrent npm publisher ($blocker) before uploading..."
  sleep "$poll_sec"
done
