#!/usr/bin/env bash
# Select an attested release-train `stable-ts-dist` artifact whose verified
# manifest + tarballs match all already-published packages on npm (M3, M4, L7, L16).

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${TS_ARTIFACT_IDS:?}" "${TS_VERSION:?}" "${RELEASE_SHA:?}" "${PACKAGE_JSON:?}"
out_dir="${OUT_DIR:-ts-dist}"
wait_attempts="${TS_MATCH_WAIT_ATTEMPTS:-6}"
wait_interval="${TS_MATCH_WAIT_INTERVAL_SECONDS:-10}"

matched=""
saw_byte_mismatch=false
saw_fetch_or_verify_err=false
IFS=',' read -r -a ids <<<"$TS_ARTIFACT_IDS"
for aid in "${ids[@]}"; do
  [ -n "$aid" ] || continue
  cand=$(mktemp -d)
  if ! {
    gh_api "repos/$GITHUB_REPOSITORY/actions/artifacts/${aid}/zip" > "$cand/ts-dist.zip" \
      && python3 "$script_dir/ts-archive.py" extract-zip "$cand/ts-dist.zip" "$cand/dist" \
      && gh attestation verify "$cand/dist/manifest.json" \
           --repo "$GITHUB_REPOSITORY" --deny-self-hosted-runners \
           --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release-train.yml" \
           --source-ref refs/heads/main --source-digest "$RELEASE_SHA" \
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

  match_rc=0
  python3 "$script_dir/check-ts-release.py" \
    --version "$TS_VERSION" --repository "$GITHUB_REPOSITORY" --environment mainnet \
    --package-json "$PACKAGE_JSON" --match-published-dir "$cand/dist" \
    --wait-attempts "$wait_attempts" --wait-interval-seconds "$wait_interval" || match_rc=$?
  if [ "$match_rc" -eq 0 ]; then
    rm -rf "$out_dir" && mv "$cand/dist" "$out_dir" && rm -rf "$cand"
    matched="$aid"
    echo "Selected attested stable-ts-dist artifact $aid matching published bytes."
    break
  fi
  rm -rf "$cand"
  if [ "$match_rc" -ne 1 ]; then
    echo "::error::Transient npm registry, verifier, or propagation-pending error (exit $match_rc) while checking candidate artifact $aid; retry later." >&2
    exit 2
  fi
  saw_byte_mismatch=true
  echo "Candidate artifact $aid does not match already-published npm bytes; trying next." >&2
done

if [ -z "$matched" ]; then
  if [ "$saw_byte_mismatch" = "true" ]; then
    echo "::error::No attested stable-ts-dist artifact matches already-published npm bytes at $TS_VERSION (mixed bytes refused). Bump sdk/bittensor-ts/package.json or re-run the original train job." >&2
    exit 1
  fi
  echo "::error::Could not retrieve or verify any candidate stable-ts-dist artifact (download/API/verification error; saw_fetch_or_verify_err=$saw_fetch_or_verify_err). Retry later or dispatch with rebuild_ts=true." >&2
  exit 2
fi

manifest_sha256=$(node "$script_dir/ts-dist-lib.cjs" sha256 "${out_dir}/manifest.json")
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "manifest_sha256=$manifest_sha256" >> "$GITHUB_OUTPUT"
fi
