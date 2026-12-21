#!/bin/bash

set -euo pipefail

cd "$(dirname "$0")/.."

# Clean vitest cache, so the tests order are the same on CI and locally
rm -rf node_modules/.vite/vitest
mkdir -p specs

plain_spec=$(mktemp specs/chain-spec-plain.XXXXXX.json)
trap 'rm -f "$plain_spec"' EXIT

../target/release/node-subtensor build-spec --disable-default-bootnode --chain local > "$plain_spec"
node scripts/patch-shield-genesis.mjs "$plain_spec"
../target/release/node-subtensor build-spec --disable-default-bootnode --raw --chain "$plain_spec" > specs/chain-spec.json