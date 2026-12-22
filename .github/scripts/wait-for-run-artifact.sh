#!/usr/bin/env bash
# Wait until another job of this workflow run has uploaded an artifact, then
# write its `id` and `digest` to OUTPUT_FILE. Lets a job do its own set-up while
# the artifact is still being built, instead of being queued after the build.
#
# Fails within a minute after the producing job ends without uploading it.
# Repeated requests are conditional: GitHub does not count unchanged (304)
# replies against the API rate limit, which all jobs of the repository share.
# The list of jobs changes all the time, so it is read less often.

set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 ARTIFACT_NAME PRODUCER_JOB_NAME OUTPUT_FILE" >&2
  exit 2
fi

artifact_name=$1
producer=$2
output_file=$3
: "${GH_TOKEN:?}" "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}" "${GITHUB_RUN_ATTEMPT:?}"

run_url="${GITHUB_API_URL:-https://api.github.com}/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
poll_seconds=${ARTIFACT_POLL_SECONDS:-2}
producer_poll_seconds=${PRODUCER_POLL_SECONDS:-60}
timeout_seconds=${ARTIFACT_WAIT_TIMEOUT_SECONDS:-3600}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# fetch KEY URL [curl args...]: refresh $tmp/KEY.json unless it is unchanged.
# Errors are transient here; the next poll retries.
fetch() {
  local key=$1 url=$2 status
  shift 2
  [[ ! -s "$tmp/$key.etag" ]] || set -- "$@" --header "If-None-Match: $(<"$tmp/$key.etag")"
  status=$(curl --silent --show-error --connect-timeout 5 --max-time 20 --get \
    --header "Authorization: Bearer $GH_TOKEN" \
    --header 'Accept: application/vnd.github+json' \
    --dump-header "$tmp/$key.headers" --output "$tmp/$key.new" --write-out '%{http_code}' \
    "$@" "$url") || return 0
  if [[ "$status" == 200 ]]; then
    mv "$tmp/$key.new" "$tmp/$key.json"
    tr -d '\r' < "$tmp/$key.headers" |
      sed -n 's/^[Ee][Tt][Aa][Gg]: //p' | tail -n 1 > "$tmp/$key.etag"
  elif [[ "$status" != 304 ]]; then
    echo "GitHub API returned $status for $key; retrying" >&2
  fi
}

# Print one field of the producing job, empty while GitHub has none.
producer_field() {
  local page
  for page in 1 2; do
    fetch "jobs$page" "$run_url/attempts/$GITHUB_RUN_ATTEMPT/jobs" --data per_page=100 --data "page=$page"
    [[ -s "$tmp/jobs$page.json" ]] || return 0
    jq -r --arg name "$producer" --arg field "$1" \
      '.jobs[] | select(.name == $name) | .[$field] // empty' "$tmp/jobs$page.json"
    [[ "$(jq '.total_count' "$tmp/jobs$page.json")" -gt $((page * 100)) ]] || return 0
  done
}

found() {
  local since=""
  fetch artifact "$run_url/artifacts" --data-urlencode "name=$artifact_name" --data per_page=100
  [[ -s "$tmp/artifact.json" ]] || return 1
  # The run still lists artifacts of earlier attempts. A job that runs again
  # gets a new start time, one that is carried over keeps its own, so only an
  # artifact uploaded after the producer started belongs to this attempt.
  if ((GITHUB_RUN_ATTEMPT > 1)); then
    since=$(producer_field started_at)
    [[ -n "$since" ]] || return 1
  fi
  jq -er --arg name "$artifact_name" --arg since "$since" '
    [.artifacts[] | select(.name == $name and .expired == false and .created_at >= $since)]
    | sort_by(.created_at) | last // empty
    | "id=\(.id)\ndigest=\(.digest)"
  ' "$tmp/artifact.json" > "$tmp/output"
}

start=$SECONDS
next_producer_check=$((SECONDS + producer_poll_seconds))
until found; do
  if ((SECONDS - start >= timeout_seconds)); then
    echo "::error::$artifact_name was not uploaded within ${timeout_seconds}s"
    exit 1
  fi
  if ((SECONDS >= next_producer_check)); then
    next_producer_check=$((SECONDS + producer_poll_seconds))
    conclusion=$(producer_field conclusion)
    if [[ -n "$conclusion" ]]; then
      # A finished upload can take a moment to be listed.
      for _ in 1 2 3 4 5; do
        ! found || break 2
        [[ "$conclusion" == success ]] || break
        sleep "$poll_seconds"
      done
      echo "::error::'$producer' ended ($conclusion) without uploading $artifact_name"
      exit 1
    fi
  fi
  sleep "$poll_seconds"
done

cat "$tmp/output" >> "$output_file"
# Every waiting job shares the repository's API budget, so show what is left.
budget=$(tr -d '\r' < "$tmp/artifact.headers" | awk -F': ' 'tolower($1) ~ /^x-ratelimit-(remaining|limit)$/ { v[tolower($1)] = $2 }
  END { print v["x-ratelimit-remaining"] "/" v["x-ratelimit-limit"] }')
echo "$artifact_name is available after waiting $((SECONDS - start))s (API requests left: $budget)."
