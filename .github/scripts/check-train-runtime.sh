#!/usr/bin/env bash
# Checks that a downloaded runtime artifact is the one the train's srtool build
# reported: subtensor.wasm must have this hash, and so must its digest file.
#
# Usage: WASM_SHA256=<hash> check-train-runtime.sh <artifact-dir>

set -euo pipefail

dir="${1:?usage: check-train-runtime.sh <artifact-dir>}"
[[ "${WASM_SHA256:-}" =~ ^[0-9a-f]{64}$ ]] || {
  echo "::error::the srtool build reported no sha256; the runtime cannot be checked." >&2
  exit 1
}
wasm=$(sha256sum "$dir/subtensor.wasm" | cut -d ' ' -f 1)
digest=$(jq -er '.sha256 | ascii_downcase | ltrimstr("0x")' "$dir/subtensor-digest.json")
if [ "$wasm" != "$WASM_SHA256" ] || [ "$digest" != "$WASM_SHA256" ]; then
  echo "::error::this is not the runtime the train built: expected sha256 $WASM_SHA256, subtensor.wasm has $wasm, its digest file names $digest." >&2
  exit 1
fi
echo "subtensor.wasm is the train's runtime: $wasm"
