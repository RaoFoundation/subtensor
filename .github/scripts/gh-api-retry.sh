#!/usr/bin/env bash
# Binary-safe bounded retry wrapper + paginated jq helper for `gh api`.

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

# Fetch all pages of ENDPOINT (with --paginate --slurp) and run jq with $pages
# flattened via `def pages: if type == "array" then .[] else . end;`.
gh_api_jq() {
  local endpoint="$1" filter="$2" raw
  shift 2
  raw=$(gh_api --paginate --slurp "$endpoint") || return $?
  jq -r "$@" "def pages: if type == \"array\" then .[] else . end; ${filter}" <<<"$raw"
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
