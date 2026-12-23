#!/usr/bin/env bash
# Installs the signing tool into sdk/python/.venv for a job that holds a deploy
# key. Nothing is compiled and no package code runs here: the two wheels from
# build-signing-tool.sh must have the hashes that job reported, and every other
# package comes as a wheel with the hash in this commit's sdk/python/uv.lock.
#
# Usage: CORE_SHA256=<hash> SDK_SHA256=<hash> install-signing-tool.sh <wheel-dir>

set -euo pipefail

: "${1:?usage: install-signing-tool.sh <wheel-dir>}"
wheels=$(cd "$1" && pwd)
scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
for name in CORE_SHA256 SDK_SHA256; do
  [[ "${!name:-}" =~ ^[0-9a-f]{64}$ ]] || { echo "::error::$name is missing or not a sha256; the signing tool cannot be checked." >&2; exit 1; }
done
core=("$wheels"/bittensor_core-*.whl)
bittensor=("$wheels"/bittensor-*.whl)
[ "${#core[@]}" -eq 1 ] && [ "${#bittensor[@]}" -eq 1 ] || { echo "expected one wheel per package in $wheels" >&2; exit 1; }
printf '%s  %s\n' "$CORE_SHA256" "${core[0]}" "$SDK_SHA256" "${bittensor[0]}" | sha256sum -c

"$scripts/install-tool.sh" uv
uv="$HOME/.local/bin/uv"
cd "$scripts/../../sdk/python"
requirements=$(mktemp)
trap 'rm -f "$requirements"' EXIT
"$uv" export --quiet --frozen --no-dev --no-emit-project --no-emit-package bittensor-core \
  --format requirements-txt --output-file "$requirements"
"$uv" venv --allow-existing
"$uv" pip install --python .venv/bin/python --require-hashes --only-binary :all: -r "$requirements"
"$uv" pip install --python .venv/bin/python --no-index --no-deps "${core[0]}" "${bittensor[0]}"
