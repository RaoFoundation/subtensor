#!/usr/bin/env bash
# Binary-safe bounded retry wrapper for `gh api` calls (executable or sourceable).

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

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  set -euo pipefail
  gh_api "$@"
fi
