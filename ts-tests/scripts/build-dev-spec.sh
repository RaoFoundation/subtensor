#!/usr/bin/env bash
# Write the raw spec of the `dev` chain, which every node of the dev suite boots.
# A node given `--dev` alone builds this genesis itself, and compiles the runtime
# an extra time to do so.
set -euo pipefail

cd "$(dirname "$0")/.."
mkdir -p specs
../target/release/node-subtensor build-spec --disable-default-bootnode --chain dev --raw > specs/dev-chain-spec.json
