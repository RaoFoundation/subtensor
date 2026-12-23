#!/usr/bin/env bash
# Which commits on main need Runtime Checks and Bittensor E2E Test: those that
# could be released. Both workflows ask on every push to main, and the release
# train's CI warning applies the same rule.
#
# usage: release-tests-on-main.sh pending < runtime/src/lib.rs
#        release-tests-on-main.sh unaffected BASE HEAD
#        release-tests-on-main.sh needed BASE HEAD
#
# pending compares the source's spec_version with the one mainnet runs. Prints
# spec_version=, mainnet=, and pending=true|false, or pending=unknown when
# mainnet cannot be read. Fails when the source has no single spec_version.
#
# unaffected exits 0 when only documentation, website or similar files changed
# from BASE to HEAD: files that, by the path classifiers of both workflows,
# neither of them tests. Exits 1 when something else changed and 2 when the
# changes cannot be read.
#
# needed prints false when no release is pending or the push from BASE to HEAD
# is unaffected, and true otherwise, also when either cannot be read.

set -uo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
mainnet_rpc="${MAINNET_RPC:-https://entrypoint-finney.opentensor.ai}"

usage() {
  echo "usage: $0 pending < runtime/src/lib.rs | unaffected BASE HEAD | needed BASE HEAD" >&2
  exit 2
}

pending() {
  local literals spec mainnet
  literals=$(grep -oE '^\s*spec_version: [0-9]+,' | grep -oE '[0-9]+')
  if ! [[ "$literals" =~ ^[0-9]+$ ]]; then
    echo "::error::expected exactly one 'spec_version: <n>,' literal in runtime/src/lib.rs, found $(grep -c . <<<"$literals")" >&2
    return 1
  fi
  spec=$literals
  echo "spec_version=$spec"
  if ! mainnet=$(curl -sS -m 30 -H 'Content-Type: application/json' \
      -d '{"id":1,"jsonrpc":"2.0","method":"state_getRuntimeVersion","params":[]}' \
      "$mainnet_rpc" | jq -er '.result.specVersion | numbers'); then
    echo "pending=unknown"
    return 0
  fi
  echo "mainnet=$mainnet"
  if [ "$spec" -gt "$mainnet" ]; then echo "pending=true"; else echo "pending=false"; fi
}

unaffected() {
  local comparison paths classes status=2
  comparison=$(gh api "repos/$GITHUB_REPOSITORY/compare/$1...$2?per_page=1") || return 2
  # GitHub lists at most 300 files. After a force push BASE is not an ancestor.
  jq -e '(.status == "ahead" or .status == "identical") and (.files | length) < 300' \
    <<<"$comparison" >/dev/null || return 1
  # A rename can move a file out of a tested directory: classify both paths.
  paths=$(jq -r '.files[] | .filename, (.previous_filename // empty)' <<<"$comparison") || return 2
  [ -n "$paths" ] || return 0
  classes=$(mktemp) || return 2
  if "$script_dir/classify-runtime-changes.sh" "$classes" <<<"$paths" >/dev/null \
      && "$script_dir/classify-bittensor-e2e-changes.sh" "$classes" <<<"$paths" >/dev/null; then
    # docs=true only selects the website build.
    awk -F= '$1 != "docs" && $2 != "false" { tested = 1 } END { exit tested }' "$classes"
    status=$?
  fi
  rm -f "$classes"
  return "$status"
}

needed() {
  local source state reason=""
  if source=$(gh api -H "Accept: application/vnd.github.raw+json" \
        "repos/$GITHUB_REPOSITORY/contents/runtime/src/lib.rs?ref=$2") \
      && state=$(pending <<<"$source") && grep -qx 'pending=false' <<<"$state"; then
    reason="nothing to release: spec_version $(sed -n 's/^spec_version=//p' <<<"$state") is already live"
  elif unaffected "$1" "$2"; then
    reason="this push changes nothing that they test (only documentation, website or similar files)"
  fi
  if [ -n "$reason" ]; then
    echo "::notice title=Tests skipped::$reason" >&2
    echo false
  else
    echo true
  fi
}

case "${1:-}:$#" in
  pending:1) pending ;;
  unaffected:3) unaffected "$2" "$3" ;;
  needed:3) needed "$2" "$3" ;;
  *) usage ;;
esac
