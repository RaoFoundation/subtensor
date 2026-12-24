#!/usr/bin/env bash
# Binary-safe bounded retry wrapper, paginated jq helper, and shared TS release
# workflow/job/step constants for `gh api` coordination scripts.

JQ_PAGES='def pages: if type == "array" then .[] else . end;'

# Authoritative TS workflow job & step names shared by wait-ts-publish-turn.sh,
# ts-watcher-fallback-state.sh, and release-train-enactment-state.sh (L3).
TS_TRAIN_PUBLISH_JOB="Publish stable TypeScript once mainnet runs this upgrade"
TS_RC_PUBLISH_JOB="Publish TypeScript SDK rc to npm"
TS_STABLE_PUBLISH_JOB="Publish stable TypeScript packages to npm"
TS_WATCH_CHECK_JOB="Compare chain spec_version with main"
TS_WATCH_NATIVE_JOB_PREFIX="Build bittensor-ts native addons"
TS_WATCH_BUILD_JOB_PREFIX="Build the stable TypeScript SDK distribution"
TS_WATCH_PUBLISH_JOB_PREFIX="Publish TypeScript packages to npm"
TS_TURN_STEP="Acquire npm publish turn"
TS_PUBLISH_STEP="Publish to npm"

gh_api() {
  local delay="${GH_API_RETRY_DELAY:-2}" attempt tmp rc
  tmp=$(mktemp)
  for attempt in 1 2 3; do
    rc=0
    if command -v timeout >/dev/null 2>&1; then
      timeout 60 gh api "$@" >"$tmp" || rc=$?
    else
      gh api "$@" >"$tmp" || rc=$?
    fi
    if [ "$rc" -eq 0 ]; then
      cat "$tmp"
      rm -f "$tmp"
      return 0
    fi
    [ "$attempt" -lt 3 ] && [ "$delay" -gt 0 ] && sleep "$delay"
  done
  rm -f "$tmp"
  return "$rc"
}

# Fetch all pages of ENDPOINT (with --paginate --slurp) and run jq with `pages`
# flattened via `$JQ_PAGES`.
gh_api_jq() {
  local endpoint="$1" filter="$2" raw
  shift 2
  raw=$(gh_api --paginate --slurp "$endpoint") || return $?
  jq -r "$@" "${JQ_PAGES} ${filter}" <<<"$raw"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  set -euo pipefail
  if [ "${1:-}" = "--jq" ]; then
    shift
    gh_api_jq "$@"
  else
    gh_api "$@"
  fi
fi
