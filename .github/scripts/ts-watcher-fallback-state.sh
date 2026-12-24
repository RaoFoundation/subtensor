#!/usr/bin/env bash
# Fail-closed, complete (interval-bisecting) check for single scheduled
# watch-mainnet-release TS fallback (H1, M3, L2).
# Usage: ts-watcher-fallback-state.sh [RELEASE_TAG] [RELEASE_PUBLISHED_AT_ISO]

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}"
release_tag="${1:-}"
published_at="${2:-}"
# Backward compatibility: single ISO-timestamp argument means no release_tag.
if [ -n "$release_tag" ] && [ -z "$published_at" ] && [[ "$release_tag" == *T*Z ]]; then
  published_at="$release_tag"
  release_tag=""
fi

# Key TS watcher jobs by release tag `(v<spec>)` so failures from another
# release never suppress this release's fallback, while still handling legacy
# untagged job names via `($legacy_ok)` when migrating. Also treat an active
# `Cut GitHub release <tag>` job as active so finalization never races fallback (M3).
ts_job_def='
def is_legacy_ts_job:
  (.name == $native_pfx) or (.name | startswith($native_pfx + " / "))
  or (.name == $build_pfx) or (.name == $pub_pfx);
def is_tagged_ts_job:
  ($tag != "") and (
    (.name == ($native_pfx + " (" + $tag + ")"))
    or (.name | startswith($native_pfx + " (" + $tag + ") / "))
    or (.name == ($build_pfx + " (" + $tag + ")"))
    or (.name == ($pub_pfx + " (" + $tag + ")"))
  );
def is_any_ts_job:
  (.name == $native_pfx) or (.name | startswith($native_pfx + " "))
  or (.name == $build_pfx) or (.name | startswith($build_pfx + " ("))
  or (.name == $pub_pfx) or (.name | startswith($pub_pfx + " ("));
def is_target_ts_job:
  if $tag == "" then is_any_ts_job
  else (is_tagged_ts_job or ($legacy_ok and is_legacy_ts_job))
  end;
def is_target_release_job:
  if $tag == "" then (.name | startswith($rel_pfx + " "))
  else (.name == ($rel_pfx + " " + $tag))
  end;
'

jq_common=(
  --arg tag "$release_tag"
  --arg check_job "$TS_WATCH_CHECK_JOB"
  --arg rel_pfx "$TS_WATCH_RELEASE_JOB_PREFIX"
  --arg native_pfx "$TS_WATCH_NATIVE_JOB_PREFIX"
  --arg build_pfx "$TS_WATCH_BUILD_JOB_PREFIX"
  --arg pub_pfx "$TS_WATCH_PUBLISH_JOB_PREFIX"
)

# H1 + L2: freeze the upper time bound for this pass and anchor `created_floor`
# to `published_at - 48h` (never capped to 14 days). Enumerate both active runs
# and the complete `[created_floor, upper_bound]` window with automatic bisection
# whenever GitHub's 1,000-result cap is hit.
upper_bound="${TS_FALLBACK_UPPER_BOUND_ISO:-$(python3 -c 'import datetime; print(datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))')}"
if [ -n "$published_at" ]; then
  created_floor=$(python3 - "$published_at" <<'PY'
import datetime, sys
dt = datetime.datetime.fromisoformat(sys.argv[1].replace("Z", "+00:00")) - datetime.timedelta(hours=48)
print(dt.astimezone(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))
PY
  )
else
  created_floor="${TS_FALLBACK_START_ISO:-2024-01-01T00:00:00Z}"
fi

# H2 + M1: stream both JSON arrays via temp files (never `--argjson` in argv) and
# assert both inputs are valid JSON arrays before deduplicating.
active_file=$(mktemp)
window_file=$(mktemp)
trap 'rm -f "$active_file" "$window_file"' EXIT
gh_list_active_workflow_runs "watch-mainnet-release.yml" main >"$active_file"
gh_list_workflow_runs_complete "watch-mainnet-release.yml" main "$created_floor" "$upper_bound" >"$window_file"

run_rows=$(jq -rs \
  --argjson self "$GITHUB_RUN_ID" \
  --arg tag "$release_tag" \
  --arg pub "$published_at" '
  if length != 2 or (.[0] | type) != "array" or (.[1] | type) != "array" then
    error("expected two JSON arrays of workflow runs")
  else
    (.[0] + .[1]) | unique_by(.id)[]
    | select(.head_branch == "main" and .id != $self)
    | if .status != "completed" then
        "active\t\(.id)\t\(.status)\t\(.updated_at // "")"
      elif (.conclusion == "failure" or .conclusion == "cancelled" or .conclusion == "timed_out")
           and ($tag != "" or $pub == "" or (.updated_at // "") >= $pub) then
        "failed\t\(.id)\t\(.conclusion)\t\(.updated_at // "")"
      else empty end
  end
' "$active_file" "$window_file")

seen=""
while IFS=$'\t' read -r kind run_id state_val run_updated; do
  [ -n "$run_id" ] || continue
  case " $seen " in *" $run_id "*) continue ;; esac
  seen="$seen $run_id"
  if [ "$kind" = "active" ]; then
    verdict=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
      "${ts_job_def} [pages | .jobs[]?] as \$all
       | if (\$all | length) == 0 then \"empty\"
         elif any(\$all[]; (.name == \$check_job and .status != \"completed\") or (is_target_release_job and .status != \"completed\") or (is_target_ts_job and .status != \"completed\")) then \"active\"
         elif any(\$all[]; is_target_ts_job and (.conclusion == \"failure\" or .conclusion == \"cancelled\" or .conclusion == \"timed_out\")) then \"failed_in_active_run\"
         else \"\" end" \
      "${jq_common[@]}" --argjson legacy_ok true)
    if [ -n "$verdict" ]; then
      echo "Another watcher run ($run_id, status=$state_val, state=$verdict) already owns or attempted TypeScript recovery; skipping duplicate fallback." >&2
      echo "ts_auto_fallback=false"
      exit 0
    fi
  else
    legacy_ok=false
    if [ -z "$published_at" ] || [ -z "$run_updated" ] || [[ ! "$run_updated" < "$published_at" ]]; then
      legacy_ok=true
    fi
    failed=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
      "${ts_job_def} first(pages | .jobs[]? | select(is_target_ts_job and (.conclusion == \"failure\" or .conclusion == \"cancelled\" or .conclusion == \"timed_out\")) | \"\(.name)=\(.conclusion)\") // \"\"" \
      "${jq_common[@]}" --argjson legacy_ok "$legacy_ok")
    if [ -n "$failed" ]; then
      echo "Prior watcher run $run_id already attempted TypeScript recovery ($failed); dispatch watch-mainnet-release.yml (retry_target=ts) manually to retry." >&2
      echo "ts_auto_fallback=false"
      exit 0
    fi
  fi
done <<< "$run_rows"

echo "ts_auto_fallback=true"
