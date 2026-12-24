#!/usr/bin/env bash
# Select an attested release-train `stable-ts-dist` artifact whose verified
# manifest + tarballs match all already-published packages on npm.

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"
ensure_python_modules cryptography

: "${GITHUB_REPOSITORY:?}" "${TS_ARTIFACT_IDS:?}" "${TS_VERSION:?}" "${RELEASE_SHA:?}" "${PACKAGE_JSON:?}"
out_dir="${OUT_DIR:-ts-dist}"
wait_attempts="${TS_MATCH_WAIT_ATTEMPTS:-6}"
wait_interval="${TS_MATCH_WAIT_INTERVAL_SECONDS:-10}"

matched=""
selected_sha=""
saw_match_reject=false
saw_fetch_or_verify_err=false
last_reject_msg=""
IFS=',' read -r -a ids <<<"$TS_ARTIFACT_IDS"
for aid in "${ids[@]}"; do
  [ -n "$aid" ] || continue
  cand=$(mktemp -d)
  if ! {
    gh_api "repos/$GITHUB_REPOSITORY/actions/artifacts/${aid}/zip" > "$cand/ts-dist.zip" \
      && python3 "$script_dir/ts-archive.py" extract-zip "$cand/ts-dist.zip" "$cand/dist" --strict-ts-dist \
      && verify_train_manifest_attestation "$cand/dist/manifest.json" "$RELEASE_SHA" \
      && node "$script_dir/ts-dist-lib.cjs" verify-manifest \
           --dist-dir "$cand/dist" --expected-version "$TS_VERSION" \
           --expected-source-commit "$RELEASE_SHA" --package-json "$PACKAGE_JSON" \
           --expect-license >/dev/null
  }; then
    echo "::warning::Candidate artifact $aid failed download/extraction/attestation/manifest validation; trying next." >&2
    saw_fetch_or_verify_err=true
    rm -rf "$cand"
    continue
  fi

  cand_sha=$(node "$script_dir/ts-dist-lib.cjs" sha256 "$cand/dist/manifest.json")
  check_args=(
    --version "$TS_VERSION" --repository "$GITHUB_REPOSITORY" --environment mainnet
    --package-json "$PACKAGE_JSON" --match-published-dir "$cand/dist"
    --verified-manifest-sha256 "$cand_sha"
    --wait-attempts "$wait_attempts" --wait-interval-seconds "$wait_interval"
  )
  [ -n "${GITHUB_REPOSITORY_ID:-}" ] && check_args+=(--repository-id "$GITHUB_REPOSITORY_ID")
  [ -n "${JOB_DEADLINE:-}" ] && check_args+=(--deadline "$JOB_DEADLINE")
  match_rc=0
  match_err=$(python3 "$script_dir/check-ts-release.py" "${check_args[@]}" 2>&1) || match_rc=$?
  [ -z "$match_err" ] || printf '%s\n' "$match_err" >&2
  if [ "$match_rc" -eq 0 ]; then
    rm -rf "$out_dir"
    mv "$cand/dist" "$out_dir"
    rm -rf "$cand"
    matched="$aid"
    selected_sha="$cand_sha"
    echo "Selected attested stable-ts-dist artifact $aid matching published npm release."
    break
  fi
  rm -rf "$cand"
  if [ "$match_rc" -ne 1 ]; then
    echo "::error::Transient npm registry, verifier, or propagation-pending error (exit $match_rc) while checking candidate artifact $aid; retry later." >&2
    exit 2
  fi
  saw_match_reject=true
  last_reject_msg="$match_err"
  echo "Candidate artifact $aid rejected against npm state; trying next." >&2
done

if [ -z "$matched" ]; then
  if [ "$saw_fetch_or_verify_err" = "true" ]; then
    echo "::error::Artifact search was inconclusive because one or more candidate stable-ts-dist artifacts failed download/API/verification. Retry later or dispatch with rebuild_ts=true." >&2
    exit 2
  fi
  if [ "$saw_match_reject" = "true" ]; then
    echo "::error::No attested stable-ts-dist artifact matched published npm state at $TS_VERSION (${last_reject_msg:-policy/integrity mismatch}). Fix the reported npm state, bump sdk/bittensor-ts/package.json, or re-run the original train job." >&2
    exit 1
  fi
  echo "::error::No usable candidate stable-ts-dist artifact IDs were provided." >&2
  exit 2
fi

if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "manifest_sha256=$selected_sha" >> "$GITHUB_OUTPUT"
fi
