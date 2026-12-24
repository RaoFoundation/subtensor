#!/usr/bin/env bash
# Fail-closed, paginated check for single scheduled watch-mainnet-release TS fallback (H1, H3, L6).
# Usage: ts-watcher-fallback-state.sh [RELEASE_PUBLISHED_AT_ISO]

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}"
published_at="${1:-}"
wf_runs="repos/$GITHUB_REPOSITORY/actions/workflows/watch-mainnet-release.yml/runs"

# H1: reusable workflow jobs appear in /jobs as "<caller name> / <callee name>".
ts_job_def='def is_ts_job: (.name == "Build bittensor-ts native addons") or (.name | startswith("Build bittensor-ts native addons / ")) or (.name == "Build the stable TypeScript SDK distribution") or (.name == "Publish TypeScript packages to npm");'

# 1. Active runs across all non-completed statuses (H3); fail closed if jobs have not materialized yet.
seen_active=""
for status in waiting in_progress queued requested pending; do
  run_ids=$(gh_api_jq "${wf_runs}?status=${status}&per_page=100" \
    'pages | .workflow_runs[]? | select(.head_branch == "main" and .id != $self) | .id' \
    --argjson self "$GITHUB_RUN_ID")
  for run_id in $run_ids; do
    case " $seen_active " in *" $run_id "*) continue ;; esac
    seen_active="$seen_active $run_id"
    owns=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
      "${ts_job_def} [pages | .jobs[]?] as \$all | ((\$all | length) == 0) or any(\$all[]; (.name == \"Compare chain spec_version with main\" or is_ts_job) and .status != \"completed\")")
    if [ "$owns" = "true" ]; then
      echo "Another watcher run ($run_id, status=$status) already owns TypeScript recovery; skipping duplicate fallback." >&2
      echo "ts_auto_fallback=false"
      exit 0
    fi
  done
done

# 2. Query only failed/cancelled/timed_out runs (H3: skips green 10-min no-op ticks).
# Shift created>= floor back 2h from release published_at (or 7d default) so the finalizing
# watcher run (created_at < published_at <= updated_at) is included while older releases are excluded.
created_floor=$(python3 - "$published_at" <<'PY'
import datetime, sys
raw = sys.argv[1]
if raw:
    dt = datetime.datetime.fromisoformat(raw.replace("Z", "+00:00")) - datetime.timedelta(hours=2)
else:
    dt = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=7)
print(dt.astimezone(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))
PY
)

seen_failed=""
for status in failure cancelled timed_out; do
  run_ids=$(gh_api_jq "${wf_runs}?status=${status}&per_page=100&created=%3E%3D${created_floor}" \
    'pages | .workflow_runs[]? | select(.head_branch == "main" and .id != $self and ($pub == "" or (.updated_at // "") >= $pub)) | .id' \
    --argjson self "$GITHUB_RUN_ID" --arg pub "$published_at")
  for run_id in $run_ids; do
    case " $seen_failed " in *" $run_id "*) continue ;; esac
    seen_failed="$seen_failed $run_id"
    failed=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
      "${ts_job_def} first(pages | .jobs[]? | select(is_ts_job and (.conclusion == \"failure\" or .conclusion == \"cancelled\" or .conclusion == \"timed_out\")) | \"\(.name)=\(.conclusion)\") // \"\"")
    if [ -n "$failed" ]; then
      echo "Prior watcher run $run_id already attempted TypeScript recovery ($failed); dispatch watch-mainnet-release.yml (retry_target=ts) manually to retry." >&2
      echo "ts_auto_fallback=false"
      exit 0
    fi
  done
done

echo "ts_auto_fallback=true"
