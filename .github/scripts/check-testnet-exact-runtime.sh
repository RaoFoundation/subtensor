#!/usr/bin/env bash
# L16: shared exact testnet runtime check for RC npm publishing.
# Converts await-chain-runtime.sh exit codes into a GitHub step output:
#   0 -> <output_key>=true
#   1 -> notice + <output_key>=false (observed runtime differs; skip RC cleanly)
#   2+ -> error + exit <rc> (RPC/network failure; fail loudly)
#
# Usage: check-testnet-exact-runtime.sh SPEC WASM_PATH OUTPUT_KEY [SKIP_NOTICE] [RPC_URL]

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
spec="${1:?spec_version required}"
wasm="${2:?wasm path required}"
output_key="${3:?output key required}"
skip_notice="${4:-}"
[ -n "$skip_notice" ] || skip_notice="testnet is running a different finalized runtime than this train's wasm (spec ${spec}); skipping RC npm publish."
rpc_url="${5:-https://test.finney.opentensor.ai}"

err_file=$(mktemp)
trap 'rm -f "$err_file"' EXIT

rc=0
WAIT_SECONDS="${WAIT_SECONDS:-15}" "$script_dir/await-chain-runtime.sh" "$rpc_url" "$spec" "$wasm" 2>"$err_file" || rc=$?
if [ "$rc" -eq 0 ]; then
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "${output_key}=true" >> "$GITHUB_OUTPUT"
  else
    echo "${output_key}=true"
  fi
elif [ "$rc" -eq 1 ]; then
  sed 's/^::error::/::notice::/' "$err_file"
  echo "::notice::${skip_notice}"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "${output_key}=false" >> "$GITHUB_OUTPUT"
  else
    echo "${output_key}=false"
  fi
else
  cat "$err_file" >&2
  echo "::error::testnet RPC failed while verifying exact runtime for RC npm publish (exit $rc)." >&2
  exit "$rc"
fi
