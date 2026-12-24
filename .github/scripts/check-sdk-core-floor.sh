#!/usr/bin/env bash
# Install the SDK wheel from dist/ the way users get it, without the
# monorepo's path override, and check that the bittensor-core it resolves
# exports every native helper bittensor.sp_core maps to a minimum core version
# (_CORE_HELPERS_SINCE). sp_core imports without those helpers and only fails
# when one is called, so `import bittensor` alone cannot catch a floor that is
# too low.
#
# Two environments:
#   minimum  bittensor-core pinned to the SDK's declared floor (the rc pin or
#            the stable >= bound), from dist/ or PyPI;
#   upgrade  the newest published core below the floor is installed first,
#            then the SDK wheel, so the resolver has to replace it.
#
# Usage: check-sdk-core-floor.sh <dist dir>
# Run from the repository root after the SDK wheel and the bittensor-core
# wheels are in <dist dir>, with sdk/python/pyproject.toml as built.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
dist=$(realpath "${1:?dist directory required}")
manifest=sdk/python/pyproject.toml

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# M-7 + M-15 + L-10: bootstrap the Python 3.14 resolver venv with hash-pinned `packaging`
# BEFORE invoking `sdk-core-floor` or `min-pypi-core`, so system python3 never needs third-party `packaging`.
req_file=""
for cand in "$script_dir/sdk-build-requirements.txt" "$script_dir/deploy/sdk-build-requirements.txt"; do
  if [ -f "$cand" ]; then
    req_file="$cand"
    break
  fi
done
resolver_py=""
if [ -n "$req_file" ]; then
  awk '/^packaging==/{p=1} p{print; if (!/\\$/) p=0}' "$req_file" > "$work/packaging.req.txt"
  if [ ! -s "$work/packaging.req.txt" ]; then
    echo "::error::could not extract hash-pinned packaging requirement from $req_file" >&2
    exit 1
  fi
  uv venv --quiet --python 3.14 "$work/resolver"
  uv pip install --quiet --python "$work/resolver" --require-hashes -r "$work/packaging.req.txt"
  resolver_py="$work/resolver/bin/python"
fi

run_resolver() {
  if [ -n "$resolver_py" ]; then
    "$resolver_py" "$@"
  else
    uv run --quiet --no-project --python 3.14 --with packaging "$@"
  fi
}

# L14 + M-15: delegate [project].version and bittensor-core lower-bound parsing via resolver Python.
parsed_meta=$(run_resolver "$script_dir/release_archive.py" sdk-core-floor "$manifest")
IFS=$'\t' read -r sdk_version floor <<<"$parsed_meta"
: "${sdk_version:?could not parse the SDK version from $manifest}"
: "${floor:?could not parse the bittensor-core requirement from $manifest}"
wheel="$dist/bittensor-${sdk_version}-py3-none-any.whl"
test -f "$wheel" || { echo "missing SDK wheel $wheel"; exit 1; }

check() {
  "$1/bin/python" - <<'EOF'
from importlib.metadata import version

import bittensor_core
from bittensor import _policy, pq_evm, pq_migration, seed_migration, sp_core

core = version("bittensor-core")
missing = [
    name
    for name in sp_core._CORE_HELPERS_SINCE
    if getattr(sp_core, name) is not getattr(bittensor_core, name, None)
]
pq_exports = (
    "policy_evaluate",
    "PqMigrationKeypair",
    "SlhPqMigrationKeypair",
    "P384RollingKeypair",
    "MlDsa44PqMigrationKeypair",
    "derive_substrate_suri_address",
    "derive_substrate_suri_pq_seed",
    "derive_hashed_v1_migration_seed",
    "evm_bind_from_mnemonic",
    "evm_bind_from_private_key",
    "evm_mapped_account",
    "evm_path",
    "verify_pq_transaction",
    "verify_ml_dsa_44_pq_transaction",
    "migrate_proof",
    "prove_mnemonic_migration",
)
missing.extend(name for name in pq_exports if not hasattr(bittensor_core, name))
if missing:
    raise SystemExit(f"bittensor-core {core} does not export {', '.join(missing)}")
# Confirm shared policy and PQ migration modules import cleanly against this core build.
assert _policy and pq_evm and pq_migration and seed_migration
print(
    f"bittensor-core {core} exports {', '.join(sp_core._CORE_HELPERS_SINCE)} "
    f"and {len(pq_exports)} PQ migration helpers"
)
EOF
}

echo "== minimum: bittensor ${sdk_version} with bittensor-core==${floor}"
# A declared floor that was never published (its stable release was skipped)
# cannot be installed by anyone, so the real minimum is the lowest version at
# or above it that exists in dist/ or on PyPI.
# M-7 + L-10: create the Python 3.14 target venv first and resolve lowest compatible
# binary wheel via packaging.tags.sys_tags() + SpecifierSet on the exact target Python.
uv venv --quiet --python 3.14 "$work/minimum"
minimum=$(run_resolver "$script_dir/release_archive.py" min-pypi-core "$floor" "$dist")
if [ "$minimum" != "$floor" ]; then
  echo "bittensor-core ${floor} was never published; checking the lowest installable version ${minimum}"
fi

uv pip install --quiet --python "$work/minimum" --only-binary bittensor-core \
  --find-links "$dist" "$wheel" "bittensor-core==${minimum}"
check "$work/minimum"

echo "== upgrade: bittensor ${sdk_version} over bittensor-core<${floor}"
uv venv --quiet --python 3.14 "$work/upgrade"
uv pip install --quiet --python "$work/upgrade" --only-binary bittensor-core \
  "bittensor-core<${floor}"
older=$(uv pip list --python "$work/upgrade" --format freeze | sed -n 's/^bittensor-core==//p')
echo "installed older bittensor-core ${older}"
uv pip install --quiet --python "$work/upgrade" --only-binary bittensor-core \
  --find-links "$dist" "$wheel"
check "$work/upgrade"
