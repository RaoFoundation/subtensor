#!/usr/bin/env bash
# Install the locked SDK environment (sdk/python) with bittensor-core taken
# from a prebuilt wheel (bittensor-core-wheel.yml) instead of compiling
# sdk/bittensor-core-py. Run later commands with `uv run --no-sync` or
# UV_NO_SYNC=1: a syncing `uv run` would replace the wheel with a source build.
set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "usage: sync-sdk-with-core-wheel.sh WHEEL_DIR [uv sync args...]" >&2
  exit 2
fi
wheel_dir=$1
shift

shopt -s nullglob
wheels=("$wheel_dir"/bittensor_core-*.whl)
if [[ ${#wheels[@]} -ne 1 ]]; then
  echo "expected exactly one bittensor_core wheel in $wheel_dir, found ${#wheels[@]}" >&2
  exit 1
fi
wheel=$(cd -- "$(dirname -- "${wheels[0]}")" && pwd)/$(basename -- "${wheels[0]}")

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../sdk/python"
uv sync --locked --all-extras --dev --no-install-package bittensor-core "$@"
venv=${UV_PROJECT_ENVIRONMENT:-.venv}
uv pip install --python "$venv" --no-deps --reinstall-package bittensor-core "$wheel"
