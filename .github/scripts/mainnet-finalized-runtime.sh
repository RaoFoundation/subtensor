#!/usr/bin/env bash
# Prints the runtime identity of mainnet's latest finalized block as
# key=value lines: finalized_head, spec_version, code_hash.
#
# With EXPECTED_SPEC and EXPECTED_CODE_HASH set, fails unless mainnet still
# runs exactly that runtime. Queued or approval-gated jobs can start long
# after the chain state that scheduled them was read.

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/substrate-runtime-lib.sh"

: "${MAINNET_HTTP:?MAINNET_HTTP is required}"

# L7 + L-18: share bounded, strictly validated Substrate finalized-runtime RPC probe & parser.
probe=$(substrate_finalized_runtime "$MAINNET_HTTP")
substrate_parse_finalized_runtime "$probe"
finalized_head="$SUBSTRATE_FINALIZED_HEAD"
spec_version="$SUBSTRATE_SPEC_VERSION"
code_hash="$SUBSTRATE_CODE_HASH"

if [[ -n "${EXPECTED_SPEC:-}" || -n "${EXPECTED_CODE_HASH:-}" ]]; then
  [[ "$spec_version" == "${EXPECTED_SPEC:?EXPECTED_SPEC is required}" ]] || {
    echo "mainnet runs spec $spec_version; expected $EXPECTED_SPEC" >&2
    exit 1
  }
  [[ "$code_hash" == "${EXPECTED_CODE_HASH:?EXPECTED_CODE_HASH is required}" ]] || {
    echo "mainnet code hash is $code_hash; expected $EXPECTED_CODE_HASH" >&2
    exit 1
  }
fi

printf 'finalized_head=%s\nspec_version=%s\ncode_hash=%s\n' \
  "$finalized_head" "$spec_version" "$code_hash"
