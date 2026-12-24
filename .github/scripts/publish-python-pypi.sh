#!/usr/bin/env bash
# Shared idempotent PyPI OIDC publisher used by release-train.yml,
# watch-mainnet-release.yml, and publish-python-stable.yml (L-17).
#
# Usage: publish-python-pypi.sh [DIST_DIR]

set -euo pipefail

dist_dir="${1:-dist}"
[ -d "$dist_dir" ] || { echo "::error::Python dist directory not found: $dist_dir" >&2; exit 1; }

shopt -s nullglob
files=("$dist_dir"/*)
shopt -u nullglob
[ "${#files[@]}" -gt 0 ] || { echo "::error::Python dist directory is empty: $dist_dir" >&2; exit 1; }

ls -la "$dist_dir"
uv publish --trusted-publishing always \
  --check-url https://pypi.org/simple/ "${files[@]}"
