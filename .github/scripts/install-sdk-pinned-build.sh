#!/usr/bin/env bash
# Install the Python SDK for release-train deploy jobs with hash-pinned,
# hash-verified build backends. See deploy/sdk-build-requirements.txt.
# Usage: install-sdk-pinned-build.sh <uv-binary>   (run from the repo root)
set -euo pipefail
uv_bin="$1"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$here/../../sdk/python"
"$uv_bin" venv --allow-existing
"$uv_bin" pip install --python .venv/bin/python --require-hashes --no-deps --only-binary :all: \
  -r "$here/deploy/sdk-build-requirements.txt"
"$uv_bin" sync --frozen --no-dev --no-build-isolation
