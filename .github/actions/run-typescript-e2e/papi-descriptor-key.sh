#!/usr/bin/env bash
# Print the cache key of the PAPI descriptors for a runtime, leaving the
# runtime's metadata registered in ts-tests/.papi. Run from the repository (or
# prepared harness) root.
#
# Descriptors are generated from the runtime metadata, the locked polkadot-api
# toolchain, and (for ink) the contract metadata. Key on the metadata rather
# than the wasm, so runtime changes that keep the metadata restore main's
# descriptors.
set -euo pipefail

if [[ $# -ne 2 || ( "$1" != subtensor && "$1" != ink ) ]]; then
  echo "usage: $0 subtensor|ink RUNTIME_WASM" >&2
  exit 2
fi
variant=$1
wasm=$2

(cd ts-tests && pnpm exec polkadot-api add subtensor --wasm "$wasm" --skip-codegen >/dev/null)
files=(ts-tests/.papi/metadata/subtensor.scale ts-tests/pnpm-lock.yaml)
if [[ "$variant" == ink ]]; then
  files+=(ts-tests/ink/bittensor.json)
fi
digest=$(cat "${files[@]}" | sha256sum | cut -c1-24)
echo "papi-descriptors-v2-${variant}-${digest}"
