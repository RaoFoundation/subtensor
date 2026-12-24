#!/usr/bin/env bash
# Shared publish + post-publish verification driver for `@bittensor/sdk` npm uploads.
#
# Required env: DIST_DIR, TS_VERSION, MANIFEST_SHA256, SOURCE_COMMIT, NPM_ENV, NPM_TAG
# Optional env: EXPECTED_COMMIT, PACKAGE_JSON

set -euo pipefail

scripts_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${DIST_DIR:?}" "${TS_VERSION:?}" "${MANIFEST_SHA256:?}" "${SOURCE_COMMIT:?}" "${NPM_ENV:?}" "${NPM_TAG:?}"

pub_args=(
  --dist-dir "$DIST_DIR"
  --expected-version "$TS_VERSION"
  --expected-manifest-sha256 "$MANIFEST_SHA256"
  --expected-source-commit "$SOURCE_COMMIT"
  --tag "$NPM_TAG"
  --repository "$GITHUB_REPOSITORY"
  --environment "$NPM_ENV"
)
verify_args=(
  --version "$TS_VERSION"
  --repository "$GITHUB_REPOSITORY"
  --environment "$NPM_ENV"
  --expected-tag "$NPM_TAG"
  --wait-attempts 12
  --wait-interval-seconds 10
)
if node "$scripts_dir/ts-dist-lib.cjs" semver prerelease "$TS_VERSION"; then
  verify_args+=(--allow-prerelease)
fi
if [ -n "${EXPECTED_COMMIT:-}" ]; then
  pub_args+=(--expected-commit "$EXPECTED_COMMIT")
  verify_args+=(--expected-commit "$EXPECTED_COMMIT")
fi
if [ -n "${PACKAGE_JSON:-}" ]; then
  pub_args+=(--package-json "$PACKAGE_JSON")
  verify_args+=(--package-json "$PACKAGE_JSON")
fi

node "$scripts_dir/publish-ts-npm.cjs" "${pub_args[@]}"
python3 "$scripts_dir/check-ts-release.py" "${verify_args[@]}"
