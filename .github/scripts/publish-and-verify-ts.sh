#!/usr/bin/env bash
# Shared publish + post-publish verification driver for `@bittensor/sdk` npm uploads.
#
# Required env: DIST_DIR, TS_VERSION, MANIFEST_SHA256, SOURCE_COMMIT, NPM_ENV, NPM_TAG
# Optional env: EXPECTED_COMMIT, PACKAGE_JSON, JOB_DEADLINE (unix epoch seconds)

set -euo pipefail

scripts_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${DIST_DIR:?}" "${TS_VERSION:?}" "${MANIFEST_SHA256:?}" "${SOURCE_COMMIT:?}" "${NPM_ENV:?}" "${NPM_TAG:?}"

# M7: obey shared job deadline so upload/verification never hits the 360m hard kill without watcher handoff.
if [ -n "${JOB_DEADLINE:-}" ]; then
  now=$(date +%s)
  if [ "$now" -ge $(( JOB_DEADLINE - 180 )) ]; then
    echo "::error::Insufficient job budget remaining before deadline to upload to npm ($(( JOB_DEADLINE - now ))s left)." >&2
    exit 1
  fi
fi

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

if [ -n "${JOB_DEADLINE:-}" ]; then
  verify_deadline=$(( JOB_DEADLINE - 60 ))
  if [ "$(date +%s)" -ge "$verify_deadline" ]; then
    echo "::error::Insufficient job budget remaining before deadline to complete post-publish npm verification." >&2
    exit 1
  fi
  verify_args+=(--deadline "$verify_deadline")
fi

python3 "$scripts_dir/check-ts-release.py" "${verify_args[@]}"
