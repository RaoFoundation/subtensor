#!/usr/bin/env bash
# Select an attested release-train `stable-ts-dist` artifact whose verified
# manifest + tarballs match all already-published packages on npm (M5, L2, L15).

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${TS_ARTIFACT_IDS:?}" "${TS_VERSION:?}" "${RELEASE_SHA:?}" "${PACKAGE_JSON:?}"
out_dir="${OUT_DIR:-ts-dist}"

matched=""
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
    rm -rf "$cand"
    continue
  fi

  match_rc=0
  python3 "$script_dir/check-ts-release.py" \
    --version "$TS_VERSION" --repository "$GITHUB_REPOSITORY" --environment mainnet \
    --package-json "$PACKAGE_JSON" --match-published-dir "$cand/dist" || match_rc=$?
  if [ "$match_rc" -eq 0 ]; then
    rm -rf "$out_dir" && mv "$cand/dist" "$out_dir" && rm -rf "$cand"
    matched="$aid"
    echo "Selected attested stable-ts-dist artifact $aid matching published bytes."
    break
  fi
  rm -rf "$cand"
  if [ "$match_rc" -ne 1 ]; then
    echo "::error::Transient npm registry or verifier error (exit $match_rc) while checking candidate artifact $aid; retry later." >&2
    exit 2
  fi
  echo "Candidate artifact $aid does not match already-published npm bytes; trying next." >&2
done

[ -n "$matched" ] || { echo "::error::No attested stable-ts-dist artifact matches already-published npm bytes at $TS_VERSION (mixed bytes refused). Bump sdk/bittensor-ts/package.json or re-run the original train job." >&2; exit 1; }
manifest_sha256=$(if command -v sha256sum >/dev/null 2>&1; then sha256sum "${out_dir}/manifest.json"; else shasum -a 256 "${out_dir}/manifest.json"; fi | awk '{print $1}')
[ -n "${GITHUB_OUTPUT:-}" ] && echo "manifest_sha256=$manifest_sha256" >> "$GITHUB_OUTPUT"
