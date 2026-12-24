#!/usr/bin/env bash
# Succeeds as soon as the chain's latest finalized block holds exactly this
# runtime: the spec_version and the hash of the wasm. Fails after WAIT_SECONDS.
#
# Usage: await-chain-runtime.sh <https-rpc-url> <spec_version> <wasm-file>

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/substrate-runtime-lib.sh"

url="${1:?https RPC URL required}"
spec="${2:?spec_version required}"
wasm="${3:?wasm file required}"
wait_seconds="${WAIT_SECONDS:-120}"
[ -s "$wasm" ] || { echo "runtime wasm $wasm is missing" >&2; exit 2; }

# M14 + L7: reuse strictly validated finalized-runtime probe so malformed RPC
# payloads fail as RPC errors (exit 2) rather than observed mismatches (exit 1).
finalized_runtime() {
  local probe found hash
  probe=$(substrate_finalized_runtime "$url") || return 1
  found=$(sed -n 's/^spec_version=//p' <<<"$probe")
  hash=$(sed -n 's/^code_hash=//p' <<<"$probe")
  echo "$found $hash"
}

expected="$spec $(substrate_wasm_code_hash "$wasm")"

deadline=$(( $(date +%s) + wait_seconds ))
runtime=
last_observed=
while :; do
  if runtime=$(finalized_runtime); then
    last_observed="$runtime"
    if [ "$runtime" = "$expected" ]; then
      echo "$url finalized spec $spec with this wasm."
      exit 0
    fi
  fi
  [ "$(date +%s)" -lt "$deadline" ] || break
  sleep "${POLL_SECONDS:-3}"
done
# M4: distinguish a positively observed different runtime (exit 1) from RPC/network failure (exit 2).
if [ -z "$last_observed" ]; then
  echo "::error::$url did not answer RPC queries within $wait_seconds seconds (expected '$expected')." >&2
  exit 2
fi
echo "::error::$url does not run this wasm after $wait_seconds seconds: expected '$expected', the latest finalized block has '$last_observed'." >&2
exit 1
