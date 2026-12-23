#!/usr/bin/env bash
# Builds the two wheels the release train signs its deploys with, bittensor and
# bittensor-core, from this commit. This compiles code from hundreds of
# packages, so it runs in a job without secrets; install-signing-tool.sh
# installs the result next to the key. Prints core_sha256 and sdk_sha256.
#
# Usage: build-signing-tool.sh <output-dir>

set -euo pipefail

: "${1:?usage: build-signing-tool.sh <output-dir>}"
mkdir -p "$1"
out=$(cd "$1" && pwd)
scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
sdk=$(cd "$scripts/../../sdk" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

"$scripts/install-tool.sh" uv >&2
uv="$HOME/.local/bin/uv"
"$uv" venv --quiet "$tmp/venv" >&2
"$uv" pip install --quiet --python "$tmp/venv/bin/python" --require-hashes --no-deps \
  --only-binary :all: -r "$scripts/deploy/sdk-build-requirements.txt" >&2

# Signing and call encoding do not need bittensor-core's default RISC Zero
# prover, which takes most of a full build. pyo3/extension-module is listed
# because CLI features replace the pyproject [tool.maturin] features.
# Unoptimized build tools compile faster and do not change the wheel's code.
(
  cd "$sdk/bittensor-core-py"
  CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_OPT_LEVEL=0 "$tmp/venv/bin/maturin" build --release --locked \
    --interpreter "$tmp/venv/bin/python" --out "$out" \
    --no-default-features --features ledger,pyo3/extension-module
) >&2
(cd "$sdk/python" && "$tmp/venv/bin/python" -m hatchling build -t wheel -d "$out") >&2

core=("$out"/bittensor_core-*.whl)
bittensor=("$out"/bittensor-*.whl)
[ "${#core[@]}" -eq 1 ] && [ "${#bittensor[@]}" -eq 1 ] || { echo "expected one wheel per package in $out" >&2; exit 1; }
echo "core_sha256=$(sha256sum "${core[0]}" | cut -d ' ' -f 1)"
echo "sdk_sha256=$(sha256sum "${bittensor[0]}" | cut -d ' ' -f 1)"
