#!/usr/bin/env bash
# Fail-closed, paginated npm publish turn coordinator across all 4 npm publish
# jobs (release-train stable & rc, publish-ts-stable, watch-mainnet-release).

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}" "${TS_PUBLISH_JOB_NAME:?}"
max_wait="${TS_PUBLISH_TURN_TIMEOUT_SECONDS:-900}"
poll_sec="${TS_PUBLISH_TURN_POLL_SECONDS:-15}"
max_api_errors="${TS_PUBLISH_TURN_MAX_API_ERRORS:-3}"
# Keep a 2-pass settle window so a run transitioning between active statuses during
# pass 1 is always caught on pass 2 before claiming the turn (H1).
settle_sec="${TS_PUBLISH_TURN_SETTLE_SECONDS:-15}"
now_init=$(date +%s)
deadline=$(( now_init + max_wait ))
# M13 + L9: cap turn-wait deadline against shared JOB_DEADLINE (leaving reserve for upload & post-publish verify),
# and fail fast if remaining turn budget cannot even cover the mandatory settle window.
if [ -n "${JOB_DEADLINE:-}" ]; then
  reserve_sec="${TS_PUBLISH_TURN_RESERVE_SECONDS:-480}"
  capped=$(( JOB_DEADLINE - reserve_sec ))
  if [ "$capped" -le $(( now_init + settle_sec )) ]; then
    echo "::error::Insufficient job budget remaining before deadline to wait for npm publish turn ($(( JOB_DEADLINE - now_init ))s left, need >$(( reserve_sec + settle_sec ))s)." >&2
    exit 1
  fi
  [ "$capped" -lt "$deadline" ] && deadline="$capped"
fi

WORKFLOW_SPECS=(
  "release-train.yml|exact|[\"${TS_TRAIN_PUBLISH_JOB}\",\"${TS_RC_PUBLISH_JOB}\"]"
  "publish-ts-stable.yml|exact|[\"${TS_STABLE_PUBLISH_JOB}\"]"
  "watch-mainnet-release.yml|prefix|[\"${TS_WATCH_PUBLISH_JOB_PREFIX}\"]"
)

my_started=""
my_job_id=""
startup_api_errors=0
while true; do
  rc=0
  jobs_json=$(GH_API_DEADLINE="$deadline" gh_list_run_jobs_reconciled "$GITHUB_RUN_ID") || rc=$?
  if [ "$rc" -eq 124 ]; then
    echo "::error::Timed out waiting for own turn step started_at." >&2
    exit 1
  elif [ "$rc" -ne 0 ]; then
    # L-5: retry transient startup API/pagination errors up to max_api_errors within deadline.
    startup_api_errors=$(( startup_api_errors + 1 ))
    now=$(date +%s)
    if [ "$startup_api_errors" -ge "$max_api_errors" ] || [ "$now" -ge "$deadline" ]; then
      echo "::error::GitHub API error resolving own publish turn (consecutive errors: $startup_api_errors/$max_api_errors); failing closed." >&2
      exit 1
    fi
    echo "::warning::Transient GitHub API error resolving own publish turn ($startup_api_errors/$max_api_errors); retrying..." >&2
    sleep_s=2
    rem=$(( deadline - now ))
    [ "$rem" -lt "$sleep_s" ] && sleep_s="$rem"
    [ "$sleep_s" -gt 0 ] && sleep "$sleep_s"
    continue
  fi
  startup_api_errors=0
  info=$(jq -r --arg job "$TS_PUBLISH_JOB_NAME" --arg turn "$TS_TURN_STEP" \
    'first(.[] | select(.name == $job and .status == "in_progress") | (first(.steps[]? | select(.name == $turn) | .started_at) // "") as $ts | select($ts != "") | "\($ts)\t\(.id)") // ""' \
    <<<"$jobs_json")
  if [ -n "$info" ]; then
    IFS=$'\t' read -r my_started my_job_id <<<"$info"
    break
  fi
  now=$(date +%s)
  [ "$now" -lt "$deadline" ] || { echo "::error::Timed out waiting for own turn step started_at." >&2; exit 1; }
  sleep_s=2
  rem=$(( deadline - now ))
  [ "$rem" -lt "$sleep_s" ] && sleep_s="$rem"
  [ "$sleep_s" -gt 0 ] && sleep "$sleep_s"
done

# Returns: 0 = blocker printed | 1 = definitively clear | 2 = API/saturation error | 3 = deadline reached
find_blocker() {
  local spec wf match_mode jobs_filter rest active_file ids run_id jobs_json blocker rc
  active_file=$(mktemp)
  for spec in "${WORKFLOW_SPECS[@]}"; do
    wf="${spec%%|*}"; rest="${spec#*|}"
    match_mode="${rest%%|*}"; jobs_filter="${rest#*|}"
    # H1 + M1 + L11 + L-15a: gh_list_active_workflow_runs already deduplicates by `.id`.
    rc=0
    GH_API_DEADLINE="$deadline" gh_list_active_workflow_runs "$wf" main >"$active_file" || rc=$?
    if [ "$rc" -eq 124 ]; then rm -f "$active_file"; return 3; fi
    if [ "$rc" -ne 0 ] || [ ! -s "$active_file" ]; then rm -f "$active_file"; return 2; fi
    ids=$(jq -r 'if type == "array" then .[].id else error("expected JSON array of active runs") end' "$active_file") || { rm -f "$active_file"; return 2; }
    for run_id in $ids; do
      rc=0
      # M9: reconcile paginated /jobs total_count vs distinct job IDs (fail closed on omission).
      jobs_json=$(GH_API_DEADLINE="$deadline" gh_list_run_jobs_reconciled "$run_id") || rc=$?
      if [ "$rc" -eq 124 ]; then rm -f "$active_file"; return 3; fi
      if [ "$rc" -ne 0 ]; then rm -f "$active_file"; return 2; fi
      # M5: treat completed turn step (while Publish to npm is not yet completed) as an unconditional
      # blocker alongside in-progress Publish to npm so a run between turn-acquisition and publish cannot be preempted.
      blocker=$(jq -r \
        --arg mode "$match_mode" --argjson names "$jobs_filter" --arg turn "$TS_TURN_STEP" --arg pub "$TS_PUBLISH_STEP" \
        --arg my_ts "$my_started" --argjson my_run "$GITHUB_RUN_ID" --argjson my_jid "$my_job_id" --argjson other_run "$run_id" \
        '[.[]
          | select(.status == "in_progress")
          | select((.name as $n | if $mode == "prefix" then any($names[]; . as $p | $n == $p or ($n | startswith($p + " ("))) else ($names | index($n) != null) end))
          | select(($other_run != $my_run) or (.id != $my_jid))
          | (first(.steps[]? | select(.name == $turn)) // {}) as $tstep
          | ($tstep.started_at // "") as $ts
          | ($tstep.status // "") as $turn_status
          | ($tstep.conclusion // "") as $turn_conclusion
          | (first(.steps[]? | select(.name == $pub) | .status) // "") as $ps
          | select($ts != "" and $ps != "completed")
          | select(($turn_status == "completed" and ($turn_conclusion == "" or $turn_conclusion == "success")) or ($ps == "in_progress") or ($ts < $my_ts) or ($ts == $my_ts and ($other_run < $my_run or ($other_run == $my_run and .id < $my_jid))))
          | "\($other_run)#\(.id)"] | first // ""' \
        <<<"$jobs_json") || { rm -f "$active_file"; return 2; }
      if [ -n "$blocker" ]; then
        rm -f "$active_file"
        printf '%s (%s)\n' "$wf" "$blocker"
        return 0
      fi
    done
  done
  rm -f "$active_file"
  return 1
}

settled=false
api_errors=0
while true; do
  rc=0; blocker=$(find_blocker) || rc=$?
  if [ "$rc" -eq 3 ]; then
    echo "::error::Timed out waiting for npm publish turn before deadline." >&2
    exit 1
  fi
  if [ "$rc" -ge 2 ]; then
    api_errors=$(( api_errors + 1 ))
    settled=false
    now=$(date +%s)
    if [ "$api_errors" -ge "$max_api_errors" ] || [ "$now" -ge "$deadline" ] || [ $(( now + poll_sec )) -ge "$deadline" ]; then
      echo "::error::GitHub API error while checking concurrent npm publishers (consecutive errors: $api_errors/$max_api_errors); failing closed." >&2
      exit 1
    fi
    echo "::warning::Transient GitHub API error while checking concurrent npm publishers ($api_errors/$max_api_errors); retrying in ${poll_sec}s..." >&2
    sleep "$poll_sec"
    continue
  fi
  api_errors=0
  if [ "$rc" -eq 1 ]; then
    now=$(date +%s)
    if [ "$now" -ge "$deadline" ]; then
      echo "::error::Timed out waiting for npm publish turn before deadline." >&2
      exit 1
    fi
    if [ "$settled" = true ] || [ "$settle_sec" -le 0 ]; then
      exit 0
    fi
    if [ $(( now + settle_sec )) -ge "$deadline" ]; then
      echo "::error::Insufficient time remaining before deadline for npm publish turn settle window." >&2
      exit 1
    fi
    settled=true; sleep "$settle_sec"; continue
  fi
  settled=false
  now=$(date +%s)
  if [ "$now" -ge "$deadline" ] || [ $(( now + poll_sec )) -ge "$deadline" ]; then
    echo "::error::Timed out waiting for concurrent npm publisher ($blocker) to finish." >&2
    exit 1
  fi
  echo "Waiting for concurrent npm publisher ($blocker) before uploading..."
  sleep "$poll_sec"
done
