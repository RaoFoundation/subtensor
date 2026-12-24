#!/usr/bin/env bash
# Shared post-turn completion recheck, npm upload, and post-publish verification
# driver for `@bittensor/sdk` npm releases (L-24: single orchestrator shared across
# release-train.yml, publish-ts-stable.yml, and watch-mainnet-release.yml).
#
# Usage:
#   publish-and-verify-ts.sh
#     Full publish path (post-turn precheck unless SKIP_PRECHECK=true, npm upload,
#     and post-publish verification).
#     Required env: GITHUB_REPOSITORY, DIST_DIR, TS_VERSION, MANIFEST_SHA256,
#                   SOURCE_COMMIT, NPM_ENV, NPM_TAG
#   publish-and-verify-ts.sh --precheck-only [--expected-manifest PATH]
#       [--verified-manifest-sha256 HEX] [--github-output-key KEY]
#     Post-turn completion check only. Writes `<KEY>=true|false` to `$GITHUB_OUTPUT`
#     when `--github-output-key` is supplied (exiting 0 on complete/incomplete, non-zero
#     on registry/verifier error); otherwise exits with check-ts-release.py's status code.
#     Required env: GITHUB_REPOSITORY, TS_VERSION, NPM_ENV, NPM_TAG
#
# Optional env: EXPECTED_COMMIT, PACKAGE_JSON, JOB_DEADLINE (unix epoch seconds),
#               ALLOW_SUPERSEDED (true|false), SKIP_PRECHECK (true|false), GITHUB_REPOSITORY_ID

set -euo pipefail

scripts_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$scripts_dir/gh-api-retry.sh"

precheck_only=false
precheck_manifest=""
precheck_manifest_sha256=""
output_key=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --precheck-only) precheck_only=true; shift ;;
    --expected-manifest) precheck_manifest="${2:?--expected-manifest requires a path}"; shift 2 ;;
    --verified-manifest-sha256) precheck_manifest_sha256="${2:?--verified-manifest-sha256 requires a digest}"; shift 2 ;;
    --github-output-key) output_key="${2:?--github-output-key requires a key}"; shift 2 ;;
    *) echo "::error::Unknown option for publish-and-verify-ts.sh: $1" >&2; exit 2 ;;
  esac
done

# L-8: fail fast with clear diagnostics if required repo or deadline env vars are missing/malformed.
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}" "${TS_VERSION:?}" "${NPM_ENV:?}" "${NPM_TAG:?}"
if [ -n "${JOB_DEADLINE:-}" ] && [[ ! "$JOB_DEADLINE" =~ ^[1-9][0-9]*$ ]]; then
  echo "::error::Invalid JOB_DEADLINE='$JOB_DEADLINE' (expected positive unix epoch integer)." >&2
  exit 2
fi
if [ "$precheck_only" != "true" ]; then
  : "${DIST_DIR:?}" "${MANIFEST_SHA256:?}" "${SOURCE_COMMIT:?}"
fi

# L1 + L-15: ensure python3-cryptography and python3-pyasn1 are available in python3.
ensure_python_modules cryptography pyasn1

upload_deadline=""
verify_deadline=""
precheck_deadline=""
# M7: obey shared job deadline so upload/verification subprocesses never hit
# the 360m hard kill without leaving time for the watcher handoff.
if [ -n "${JOB_DEADLINE:-}" ]; then
  now=$(date +%s)
  if [ "$precheck_only" = "true" ]; then
    precheck_deadline="$JOB_DEADLINE"
    if [ "$now" -ge "$JOB_DEADLINE" ]; then
      echo "::error::Job deadline reached before post-turn npm completion check." >&2
      exit 1
    fi
  else
    upload_deadline=$(( JOB_DEADLINE - 120 ))
    verify_deadline=$(( JOB_DEADLINE - 60 ))
    precheck_deadline="$upload_deadline"
    if [ "$now" -ge $(( JOB_DEADLINE - 180 )) ]; then
      echo "::error::Insufficient job budget remaining before deadline to upload to npm ($(( JOB_DEADLINE - now ))s left)." >&2
      exit 1
    fi
  fi
fi

# M11: distinguish exit 0 (prerelease), exit 1 (stable), and non-1 error exit codes (fail loudly).
is_prerelease=false
semver_rc=0
python3 "$scripts_dir/check-ts-release.py" --semver prerelease "$TS_VERSION" || semver_rc=$?
if [ "$semver_rc" -eq 0 ]; then
  is_prerelease=true
elif [ "$semver_rc" -ne 1 ]; then
  echo "::error::check-ts-release.py --semver prerelease failed for TS_VERSION='$TS_VERSION' (exit $semver_rc)." >&2
  exit "$semver_rc"
fi

common_check_args=(
  --version "$TS_VERSION"
  --repository "$GITHUB_REPOSITORY"
  --environment "$NPM_ENV"
  --expected-tag "$NPM_TAG"
)
[ -n "${GITHUB_REPOSITORY_ID:-}" ] && common_check_args+=(--repository-id "$GITHUB_REPOSITORY_ID")
[ "$is_prerelease" = true ] && common_check_args+=(--allow-prerelease)
[ -n "${EXPECTED_COMMIT:-}" ] && common_check_args+=(--expected-commit "$EXPECTED_COMMIT")
[ -n "${PACKAGE_JSON:-}" ] && common_check_args+=(--package-json "$PACKAGE_JSON")

run_post_turn_precheck() {
  local manifest_path="$1" manifest_sha="$2"
  local precheck_args=("${common_check_args[@]}")
  if [ -n "$manifest_path" ]; then
    precheck_args+=(--expected-manifest "$manifest_path")
    [ -n "$manifest_sha" ] && precheck_args+=(--verified-manifest-sha256 "$manifest_sha")
  fi
  if [ "$is_prerelease" = false ] && [ "$NPM_TAG" = "latest" ]; then
    if [ "${ALLOW_SUPERSEDED:-false}" = "true" ]; then
      precheck_args+=(--allow-superseded)
    else
      precheck_args+=(--reject-older)
    fi
  fi
  [ -n "$precheck_deadline" ] && precheck_args+=(--deadline "$precheck_deadline")
  python3 "$scripts_dir/check-ts-release.py" "${precheck_args[@]}"
}

if [ "$precheck_only" = "true" ]; then
  pre_rc=0
  run_post_turn_precheck "$precheck_manifest" "$precheck_manifest_sha256" || pre_rc=$?
  if [ -n "$output_key" ]; then
    : "${GITHUB_OUTPUT:?GITHUB_OUTPUT is required when --github-output-key is set}"
    if [ "$pre_rc" -eq 0 ]; then
      echo "@bittensor/sdk $TS_VERSION is already complete or superseded on npm after acquiring turn; skipping upload."
      echo "${output_key}=true" >> "$GITHUB_OUTPUT"
      exit 0
    elif [ "$pre_rc" -eq 1 ]; then
      echo "${output_key}=false" >> "$GITHUB_OUTPUT"
      exit 0
    else
      exit "$pre_rc"
    fi
  fi
  exit "$pre_rc"
fi

# M3 + M4 + L8: recheck npm completion right after acquiring the publish turn (unless
# the caller already ran this exact post-turn check while holding the turn). Bind the
# precheck to the approved local manifest tarballs so a concurrent different build of
# the same version can never be treated as complete.
if [ "${SKIP_PRECHECK:-false}" != "true" ]; then
  pre_rc=0
  run_post_turn_precheck "$DIST_DIR/manifest.json" "$MANIFEST_SHA256" || pre_rc=$?
  if [ "$pre_rc" -eq 0 ]; then
    echo "@bittensor/sdk $TS_VERSION is already complete on npm after acquiring turn; skipping upload."
    exit 0
  elif [ "$pre_rc" -ne 1 ]; then
    exit "$pre_rc"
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
[ -n "${GITHUB_REPOSITORY_ID:-}" ] && pub_args+=(--repository-id "$GITHUB_REPOSITORY_ID")
[ -n "${EXPECTED_COMMIT:-}" ] && pub_args+=(--expected-commit "$EXPECTED_COMMIT")
[ -n "${PACKAGE_JSON:-}" ] && pub_args+=(--package-json "$PACKAGE_JSON")
[ -n "$upload_deadline" ] && pub_args+=(--deadline "$upload_deadline")

node "$scripts_dir/publish-ts-npm.cjs" "${pub_args[@]}"

# L12: post-publish verification also verifies published dist.integrity matches
# the approved local manifest tarballs.
verify_args=(
  "${common_check_args[@]}"
  --expected-manifest "$DIST_DIR/manifest.json"
  --verified-manifest-sha256 "$MANIFEST_SHA256"
  --wait-attempts 12
  --wait-interval-seconds 10
)
if [ -n "$verify_deadline" ]; then
  if [ "$(date +%s)" -ge "$verify_deadline" ]; then
    echo "::error::Insufficient job budget remaining before deadline to complete post-publish npm verification." >&2
    exit 1
  fi
  verify_args+=(--deadline "$verify_deadline")
fi

python3 "$scripts_dir/check-ts-release.py" "${verify_args[@]}"
