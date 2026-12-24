#!/usr/bin/env bash
# Fail-closed, paginated npm publish turn coordinator across all 4 npm publish
# jobs (release-train stable & rc, publish-ts-stable, watch-mainnet-release).

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}" "${TS_PUBLISH_JOB_NAME:?}"
max_wait="${TS_PUBLISH_TURN_TIMEOUT_SECONDS:-900}"
poll_sec="${TS_PUBLISH_TURN_POLL_SECONDS:-15}"
settle_sec="${TS_PUBLISH_TURN_SETTLE_SECONDS:-15}"
deadline=$(( $(date +%s) + max_wait ))

# M4: cover GitHub Actions' full 30-day pending-approval window in one unfiltered snapshot.
run_since=$(python3 - <<'PY'
import datetime
dt = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=31)
print(dt.strftime("%Y-%m-%dT%H:%M:%SZ"))
PY
)

WORKFLOW_SPECS=(
  "release-train.yml|exact|[\"${TS_TRAIN_PUBLISH_JOB}\",\"${TS_RC_PUBLISH_JOB}\"]"
  "publish-ts-stable.yml|exact|[\"${TS_STABLE_PUBLISH_JOB}\"]"
  "watch-mainnet-release.yml|prefix|[\"${TS_WATCH_PUBLISH_JOB_PREFIX}\"]"
)

api_timeout_left() {
  local rem=$(( deadline - $(date +%s) ))
  [ "$rem" -gt 0 ] || return 1
  [ "$rem" -gt 60 ] && rem=60
  printf '%s\n' "$rem"
}

my_started=""
my_job_id=""
while true; do
  api_t=$(api_timeout_left) || { echo "::error::Timed out waiting for own turn step started_at." >&2; exit 1; }
  info=$(GH_API_TIMEOUT="$api_t" gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${GITHUB_RUN_ID}/jobs?filter=latest&per_page=100" \
    'first(pages | .jobs[]? | select(.name == $job and .status == "in_progress") | (first(.steps[]? | select(.name == $turn) | .started_at) // "") as $ts | select($ts != "") | "\($ts)\t\(.id)") // ""' \
    --arg job "$TS_PUBLISH_JOB_NAME" --arg turn "$TS_TURN_STEP") \
    || { echo "::error::GitHub API error resolving own publish turn; failing closed." >&2; exit 1; }
  if [ -n "$info" ]; then
    IFS=$'\t' read -r my_started my_job_id <<<"$info"
    break
  fi
  [ "$(date +%s)" -lt "$deadline" ] || { echo "::error::Timed out waiting for own turn step started_at." >&2; exit 1; }
  sleep 2
done

# Returns: 0 = blocker printed | 1 = definitively clear | 2 = API/parse error | 3 = deadline reached
find_blocker() {
  local spec wf match_mode jobs_filter rest ids run_id seen blocker api_t
  for spec in "${WORKFLOW_SPECS[@]}"; do
    wf="${spec%%|*}"; rest="${spec#*|}"
    match_mode="${rest%%|*}"; jobs_filter="${rest#*|}"
    seen=""
    api_t=$(api_timeout_left) || return 3
    # M4: take one unfiltered run snapshot per workflow and filter non-completed runs in jq
    # so a run transitioning between waiting/in_progress/queued mid-scan cannot be missed.
    ids=$(GH_API_TIMEOUT="$api_t" gh_api_jq \
      "repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?branch=main&per_page=100&created=%3E%3D${run_since}" \
      'pages | .workflow_runs[]? | select(.head_branch == "main" and .status != "completed") | .id') || return 2
    for run_id in $ids; do
      case " $seen " in *" $run_id "*) continue ;; esac
      seen="$seen $run_id"
      api_t=$(api_timeout_left) || return 3
      # H1: bind `. as $p` inside `any($names[]; ...)` so `$n | startswith($p + " (")`
      # checks the configured prefix instead of rebinding `.` to `$n`.
      blocker=$(GH_API_TIMEOUT="$api_t" gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
        '[pages | .jobs[]?
          | select(.status == "in_progress")
          | select((.name as $n | if $mode == "prefix" then any($names[]; . as $p | $n == $p or ($n | startswith($p + " ("))) else ($names | index($n) != null) end))
          | select(($other_run != $my_run) or (.id != $my_jid))
          | (first(.steps[]? | select(.name == $turn) | .started_at) // "") as $ts
          | (first(.steps[]? | select(.name == $pub) | .status) // "") as $ps
          | select($ts != "" and $ps != "completed")
          | select(($ps == "in_progress") or ($ts < $my_ts) or ($ts == $my_ts and ($other_run < $my_run or ($other_run == $my_run and .id < $my_jid))))
          | "\($other_run)#\(.id)"] | first // ""' \
        --arg mode "$match_mode" --argjson names "$jobs_filter" --arg turn "$TS_TURN_STEP" --arg pub "$TS_PUBLISH_STEP" \
        --arg my_ts "$my_started" --argjson my_run "$GITHUB_RUN_ID" --argjson my_jid "$my_job_id" --argjson other_run "$run_id") || return 2
      if [ -n "$blocker" ]; then
        printf '%s (%s)\n' "$wf" "$blocker"
        return 0
      fi
    done
  done
  return 1
}

settled=false
while true; do
  rc=0; blocker=$(find_blocker) || rc=$?
  if [ "$rc" -eq 3 ]; then
    echo "::error::Timed out waiting for npm publish turn before deadline." >&2
    exit 1
  fi
  if [ "$rc" -ge 2 ]; then
    echo "::error::GitHub API error while checking concurrent npm publishers; failing closed." >&2
    exit 1
  fi
  if [ "$rc" -eq 1 ]; then
    now=$(date +%s)
    if [ "$now" -ge "$deadline" ]; then
      echo "::error::Timed out waiting for npm publish turn before deadline." >&2
      exit 1
    fi
    if [ "$settled" = true ] || [ "$settle_sec" -le 0 ]; then
      exit 0
    fi
    # M7: never sleep past the shared deadline during the settle window.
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
