#!/usr/bin/env bash
# Binary-safe bounded retry wrapper, paginated jq helper, manifest attestation
# verifier, and shared TS release workflow/job/step constants for `gh api` scripts.

JQ_PAGES='def pages: if type == "array" then .[] else . end;'

# Authoritative TS workflow job & step names shared by wait-ts-publish-turn.sh,
# ts-watcher-fallback-state.sh, and release-train-enactment-state.sh.
TS_TRAIN_PUBLISH_JOB="Publish stable TypeScript once mainnet runs this upgrade"
TS_RC_PUBLISH_JOB="Publish TypeScript SDK rc to npm"
TS_STABLE_PUBLISH_JOB="Publish stable TypeScript packages to npm"
TS_WATCH_CHECK_JOB="Compare chain spec_version with main"
TS_WATCH_NATIVE_JOB_PREFIX="Build bittensor-ts native addons"
TS_WATCH_BUILD_JOB_PREFIX="Build the stable TypeScript SDK distribution"
TS_WATCH_PUBLISH_JOB_PREFIX="Publish TypeScript packages to npm"
TS_TURN_STEP="Acquire npm publish turn"
TS_PUBLISH_STEP="Publish to npm"

gh_api() {
  local delay="${GH_API_RETRY_DELAY:-2}" api_timeout="${GH_API_TIMEOUT:-60}" attempt tmp_out tmp_err rc
  tmp_out=$(mktemp)
  tmp_err=$(mktemp)
  for attempt in 1 2 3; do
    : >"$tmp_out"
    : >"$tmp_err"
    rc=0
    if command -v timeout >/dev/null 2>&1; then
      timeout "$api_timeout" gh api "$@" >"$tmp_out" 2>"$tmp_err" || rc=$?
    else
      gh api "$@" >"$tmp_out" 2>"$tmp_err" || rc=$?
    fi
    if [ "$rc" -eq 0 ]; then
      cat "$tmp_out"
      [ -s "$tmp_err" ] && cat "$tmp_err" >&2
      rm -f "$tmp_out" "$tmp_err"
      return 0
    fi
    # L6: never retry permanent HTTP 404 and emit only the final attempt's stderr
    # so an earlier 404 can never mask a later transient GitHub outage.
    if grep -q 'HTTP 404' "$tmp_err"; then
      cat "$tmp_err" >&2
      rm -f "$tmp_out" "$tmp_err"
      return "$rc"
    fi
    [ "$attempt" -lt 3 ] && [ "$delay" -gt 0 ] && sleep "$delay"
  done
  cat "$tmp_err" >&2
  rm -f "$tmp_out" "$tmp_err"
  return "$rc"
}

# Fetch all pages of ENDPOINT (with --paginate --slurp) and run jq with `pages`
# flattened via `$JQ_PAGES`.
gh_api_jq() {
  local endpoint="$1" filter="$2" raw
  shift 2
  raw=$(gh_api --paginate --slurp "$endpoint") || return $?
  jq -r "$@" "${JQ_PAGES} ${filter}" <<<"$raw"
}

# L25 + L4: single shared verifier for release-train `stable-ts-dist/manifest.json`
# build-provenance attestations, also checking immutable `GITHUB_REPOSITORY_ID` when set.
verify_train_manifest_attestation() {
  local manifest_path="${1:?manifest path required}"
  local release_sha="${2:?release sha required}"
  local out
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  if [ -n "${GITHUB_REPOSITORY_ID:-}" ]; then
    out=$(gh attestation verify "$manifest_path" \
      --repo "$GITHUB_REPOSITORY" --deny-self-hosted-runners \
      --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release-train.yml" \
      --source-ref refs/heads/main --source-digest "$release_sha" \
      --format json) || return $?
    jq -e --arg rid "$GITHUB_REPOSITORY_ID" \
      'type == "array" and length > 0 and any(.[]; .verificationResult.signature.certificate.sourceRepositoryIdentifier == $rid)' \
      <<<"$out" >/dev/null || {
      echo "::error::manifest attestation sourceRepositoryIdentifier did not match GITHUB_REPOSITORY_ID ($GITHUB_REPOSITORY_ID)" >&2
      return 1
    }
  else
    gh attestation verify "$manifest_path" \
      --repo "$GITHUB_REPOSITORY" --deny-self-hosted-runners \
      --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release-train.yml" \
      --source-ref refs/heads/main --source-digest "$release_sha"
  fi
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  set -euo pipefail
  if [ "${1:-}" = "--jq" ]; then
    shift
    gh_api_jq "$@"
  elif [ "${1:-}" = "--verify-manifest-attestation" ]; then
    shift
    verify_train_manifest_attestation "$@"
  else
    gh_api "$@"
  fi
fi
