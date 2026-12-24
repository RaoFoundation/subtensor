#!/usr/bin/env bash
# Fail-closed, paginated check for single scheduled watch-mainnet-release TS fallback
# (H1, H3, M4, L3, L6).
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
wf_runs="repos/$GITHUB_REPOSITORY/actions/workflows/watch-mainnet-release.yml/runs"

# H1 + M4(b) + L3: key TS watcher jobs by release tag `(v<spec>)` so failures from
# another release never suppress this release's fallback, while still handling
# legacy untagged job names via `($legacy_ok)` when migrating.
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
'

jq_common=(
  --arg tag "$release_tag"
  --arg check_job "$TS_WATCH_CHECK_JOB"
  --arg native_pfx "$TS_WATCH_NATIVE_JOB_PREFIX"
  --arg build_pfx "$TS_WATCH_BUILD_JOB_PREFIX"
  --arg pub_pfx "$TS_WATCH_PUBLISH_JOB_PREFIX"
)

# 1. Active runs across all non-completed statuses (H3 + M4(a)):
#    - fail closed if jobs have not materialized yet or Compare job is still running;
#    - yield if a target TS job is unfinished OR already failed/cancelled/timed_out in this active run!
seen_active=""
for status in waiting in_progress queued requested pending; do
  run_ids=$(gh_api_jq "${wf_runs}?status=${status}&per_page=100" \
    'pages | .workflow_runs[]? | select(.head_branch == "main" and .id != $self) | .id' \
    --argjson self "$GITHUB_RUN_ID")
  for run_id in $run_ids; do
    case " $seen_active " in *" $run_id "*) continue ;; esac
    seen_active="$seen_active $run_id"
    verdict=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
      "${ts_job_def} [pages | .jobs[]?] as \$all
       | if (\$all | length) == 0 then \"empty\"
         elif any(\$all[]; (.name == \$check_job and .status != \"completed\") or (is_target_ts_job and .status != \"completed\")) then \"active\"
         elif any(\$all[]; is_target_ts_job and (.conclusion == \"failure\" or .conclusion == \"cancelled\" or .conclusion == \"timed_out\")) then \"failed_in_active_run\"
         else \"\" end" \
      "${jq_common[@]}" --argjson legacy_ok true)
    if [ -n "$verdict" ]; then
      echo "Another watcher run ($run_id, status=$status, state=$verdict) already owns or attempted TypeScript recovery; skipping duplicate fallback." >&2
      echo "ts_auto_fallback=false"
      exit 0
    fi
  done
done

# 2. Terminal failed/cancelled/timed_out runs (H3 + M4(b)):
#    When keyed by release_tag, look back 14 days so multi-hour finalizing runs
#    created well before release.published_at are always caught, while failures
#    from other releases (different `(v<spec>)`) are ignored.
created_floor=$(python3 - "$release_tag" "$published_at" <<'PY'
import datetime, sys
tag, raw = sys.argv[1], sys.argv[2]
now = datetime.datetime.now(datetime.timezone.utc)
if tag:
    dt = now - datetime.timedelta(days=14)
elif raw:
    dt = datetime.datetime.fromisoformat(raw.replace("Z", "+00:00")) - datetime.timedelta(hours=2)
else:
    dt = now - datetime.timedelta(days=7)
print(dt.astimezone(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))
PY
)

seen_failed=""
for status in failure cancelled timed_out; do
  run_rows=$(gh_api_jq "${wf_runs}?status=${status}&per_page=100&created=%3E%3D${created_floor}" \
    'pages | .workflow_runs[]?
     | select(.head_branch == "main" and .id != $self and ($tag != "" or $pub == "" or (.updated_at // "") >= $pub))
     | "\(.id)\t\(.updated_at // "")"' \
    --argjson self "$GITHUB_RUN_ID" --arg tag "$release_tag" --arg pub "$published_at")
  while IFS=$'\t' read -r run_id run_updated; do
    [ -n "$run_id" ] || continue
    case " $seen_failed " in *" $run_id "*) continue ;; esac
    seen_failed="$seen_failed $run_id"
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
  done <<< "$run_rows"
done

echo "ts_auto_fallback=true"
