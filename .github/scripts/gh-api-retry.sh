#!/usr/bin/env bash
# Binary-safe bounded retry wrapper (with absolute deadline support), complete
# workflow-run enumerator (splitting saturated >1,000-result intervals), Python
# dependency bootstrapper, manifest attestation verifier, and authoritative TS
# release workflow/job/step display names.

JQ_PAGES='def pages: if type == "array" then .[] else . end;'

# L4: authoritative TS workflow job & step names shared by wait-ts-publish-turn.sh,
# ts-watcher-fallback-state.sh, release-train-enactment-state.sh, release-train.yml,
# and watch-mainnet-release.yml.
TS_TRAIN_PLAN_JOB="Plan stable TypeScript for this runtime"
TS_TRAIN_NATIVE_JOB="Build bittensor-ts native addons"
TS_TRAIN_BUILD_JOB="Build the stable TypeScript SDK distribution"
TS_TRAIN_ATTEST_JOB="Attest the stable TypeScript SDK distribution"
TS_TRAIN_PUBLISH_JOB="Publish stable TypeScript once mainnet runs this upgrade"
TS_RC_PUBLISH_JOB="Publish TypeScript SDK rc to npm"
TS_STABLE_PUBLISH_JOB="Publish stable TypeScript packages to npm"
TS_WATCH_CHECK_JOB="Compare chain spec_version with main"
TS_WATCH_RELEASE_JOB_PREFIX="Cut GitHub release"
TS_WATCH_NATIVE_JOB_PREFIX="Build bittensor-ts native addons"
TS_WATCH_BUILD_JOB_PREFIX="Build the stable TypeScript SDK distribution"
TS_WATCH_PUBLISH_JOB_PREFIX="Publish TypeScript packages to npm"
TS_TRAIN_UPSTREAM_PREFIXES="^(${TS_TRAIN_PLAN_JOB}|${TS_TRAIN_BUILD_JOB}|${TS_TRAIN_NATIVE_JOB}|Linux linux-|macOS darwin-)"
TS_TURN_STEP="Acquire npm publish turn"
TS_PUBLISH_STEP="Publish to npm"

# L1: verify required Python modules in the active python3 interpreter; install
# OS-signed apt packages on GitHub Actions ubuntu runners only if absent.
ensure_python_modules() {
  local mods=("$@") apt_pkgs=() m
  [ "${#mods[@]}" -gt 0 ] || return 0
  if python3 -c 'import importlib, sys; [importlib.import_module(m) for m in sys.argv[1:]]' "${mods[@]}" 2>/dev/null; then
    return 0
  fi
  if [ "${GITHUB_ACTIONS:-}" = "true" ] && command -v apt-get >/dev/null 2>&1; then
    for m in "${mods[@]}"; do
      case "$m" in
        cryptography) apt_pkgs+=(python3-cryptography) ;;
        yaml) apt_pkgs+=(python3-yaml) ;;
        *) echo "::error::Unknown bootstrap Python module: $m" >&2; return 1 ;;
      esac
    done
    sudo apt-get update -qq
    sudo apt-get install -y --no-install-recommends "${apt_pkgs[@]}"
  fi
  python3 -c 'import importlib, sys; [importlib.import_module(m) for m in sys.argv[1:]]' "${mods[@]}"
}

# L6 + L11 + L20: bounded retries for any `gh` subcommand with per-attempt stderr
# isolation, immediate stop on HTTP 404, per-call timeout, and absolute
# GH_API_DEADLINE (unix epoch seconds) bounding attempts + sleeps.
gh_retry() {
  local delay="${GH_API_RETRY_DELAY:-2}" api_timeout="${GH_API_TIMEOUT:-60}" dl="${GH_API_DEADLINE:-}"
  local attempt tmp_out tmp_err rc eff_timeout rem sleep_for
  tmp_out=$(mktemp)
  tmp_err=$(mktemp)
  for attempt in 1 2 3; do
    eff_timeout="$api_timeout"
    if [ -n "$dl" ]; then
      rem=$(( dl - $(date +%s) ))
      if [ "$rem" -le 0 ]; then
        rm -f "$tmp_out" "$tmp_err"
        echo "gh_retry: deadline reached before attempt $attempt" >&2
        return 124
      fi
      [ "$rem" -lt "$eff_timeout" ] && eff_timeout="$rem"
    fi
    : >"$tmp_out"
    : >"$tmp_err"
    rc=0
    if command -v timeout >/dev/null 2>&1; then
      timeout "$eff_timeout" gh "$@" >"$tmp_out" 2>"$tmp_err" || rc=$?
    else
      gh "$@" >"$tmp_out" 2>"$tmp_err" || rc=$?
    fi
    if [ "$rc" -eq 0 ]; then
      cat "$tmp_out"
      [ -s "$tmp_err" ] && cat "$tmp_err" >&2
      rm -f "$tmp_out" "$tmp_err"
      return 0
    fi
    if grep -q 'HTTP 404' "$tmp_err"; then
      cat "$tmp_err" >&2
      rm -f "$tmp_out" "$tmp_err"
      return "$rc"
    fi
    if [ -n "$dl" ]; then
      rem=$(( dl - $(date +%s) ))
      if [ "$rem" -le 0 ]; then
        cat "$tmp_err" >&2
        rm -f "$tmp_out" "$tmp_err"
        return 124
      fi
    fi
    if [ "$attempt" -lt 3 ] && [ "$delay" -gt 0 ]; then
      sleep_for="$delay"
      if [ -n "$dl" ]; then
        rem=$(( dl - $(date +%s) ))
        if [ "$rem" -le "$sleep_for" ]; then
          cat "$tmp_err" >&2
          rm -f "$tmp_out" "$tmp_err"
          return 124
        fi
      fi
      sleep "$sleep_for"
    fi
  done
  cat "$tmp_err" >&2
  rm -f "$tmp_out" "$tmp_err"
  return "$rc"
}

gh_api() {
  gh_retry api "$@"
}

# Fetch all pages of ENDPOINT (with --paginate --slurp) and run jq with `pages`
# flattened via `$JQ_PAGES`.
gh_api_jq() {
  local endpoint="$1" filter="$2" raw rc=0
  shift 2
  raw=$(gh_api --paginate --slurp "$endpoint") || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  jq -r "$@" "${JQ_PAGES} ${filter}" <<<"$raw"
}

# M1: deduplicate an NDJSON runs temp file into a JSON array while preserving jq's exit code.
_gh_dedup_runs_ndjson() {
  local ndjson="$1" rc=0
  jq -s 'unique_by(.id)' "$ndjson" || rc=$?
  rm -f "$ndjson"
  return "$rc"
}

# M1 + M2 + L20: validate each page has numeric `total_count` and array `workflow_runs`
# (failing closed on malformed/unexpected JSON), and distinguish real 1,000-cap saturation
# from normal pagination count drift (`total_count > returned` while both < 1000).
_gh_classify_runs_pages() {
  jq -r "${JQ_PAGES} "'
    [pages] as $ps
    | if ($ps | length) == 0 or any($ps[]; type != "object" or (.total_count | type) != "number" or (.workflow_runs | type) != "array") then
        error("malformed workflow runs response")
      else
        ([$ps[].total_count] | max) as $tc
        | ([$ps[].workflow_runs[]] | length) as $rc
        | if ($tc >= 1000) or ($rc >= 1000) then "saturated \($tc) \($rc)"
          elif ($tc > $rc) then "drift \($tc) \($rc)"
          else "ok \($tc) \($rc)" end
      end
  '
}

_gh_append_branch_runs() {
  local branch="$1" out_ndjson="$2"
  jq -c --arg br "$branch" "${JQ_PAGES} pages | .workflow_runs[]? | select(.head_branch == \$br)" >>"$out_ndjson"
}

# H1 + M1 + M2: enumerate all active (non-completed) runs for WORKFLOW on BRANCH by
# querying active statuses directly (avoiding completed cron volume and the 1,000-result
# cap). Retries once on sub-1000 pagination drift; fails closed only on >=1000 saturation.
gh_list_active_workflow_runs() {
  local wf="${1:?workflow required}" branch="${2:-main}"
  local st ep raw rc out_ndjson meta
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  out_ndjson=$(mktemp)
  for st in in_progress queued waiting pending requested; do
    ep="repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?branch=${branch}&status=${st}&per_page=100"
    rc=0
    raw=$(gh_api --paginate --slurp "$ep") || rc=$?
    if [ "$rc" -ne 0 ]; then
      rm -f "$out_ndjson"
      return "$rc"
    fi
    meta=$(_gh_classify_runs_pages <<<"$raw") || { rm -f "$out_ndjson"; return 2; }
    case "$meta" in
      saturated*)
        echo "::error::Active workflow run query for ${wf} (status=${st}) saturated GitHub REST 1,000-result cap ($meta); failing closed." >&2
        rm -f "$out_ndjson"
        return 2
        ;;
      drift*)
        _gh_append_branch_runs "$branch" "$out_ndjson" <<<"$raw" || { rm -f "$out_ndjson"; return 2; }
        rc=0
        raw=$(gh_api --paginate --slurp "$ep") || rc=$?
        if [ "$rc" -ne 0 ]; then
          rm -f "$out_ndjson"
          return "$rc"
        fi
        meta=$(_gh_classify_runs_pages <<<"$raw") || { rm -f "$out_ndjson"; return 2; }
        case "$meta" in
          saturated*)
            echo "::error::Active workflow run retry for ${wf} (status=${st}) saturated GitHub REST 1,000-result cap ($meta); failing closed." >&2
            rm -f "$out_ndjson"
            return 2
            ;;
        esac
        ;;
    esac
    _gh_append_branch_runs "$branch" "$out_ndjson" <<<"$raw" || { rm -f "$out_ndjson"; return 2; }
  done
  _gh_dedup_runs_ndjson "$out_ndjson"
}

_iso_to_epoch() {
  python3 -c 'import datetime, sys; print(int(datetime.datetime.fromisoformat(sys.argv[1].replace("Z", "+00:00")).timestamp()))' "$1"
}

_epoch_to_iso() {
  python3 -c 'import datetime, sys; print(datetime.datetime.fromtimestamp(int(sys.argv[1]), datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))' "$1"
}

_gh_bisect_runs_window() {
  local wf="$1" branch="$2" start_ep="$3" end_ep="$4" depth="$5" out_ndjson="$6" meta="$7"
  local start_iso mid_ep
  if [ "$start_ep" -ge "$end_ep" ]; then
    start_iso=$(_epoch_to_iso "$start_ep")
    echo "::error::Workflow run query for ${wf} at ${start_iso} saturated 1,000-result cap within 1 second ($meta); failing closed." >&2
    return 2
  fi
  mid_ep=$(( (start_ep + end_ep) / 2 ))
  if [ "$mid_ep" -eq "$start_ep" ]; then
    _gh_fetch_runs_window "$wf" "$branch" "$start_ep" "$start_ep" $(( depth + 1 )) "$out_ndjson" || return $?
    _gh_fetch_runs_window "$wf" "$branch" $(( start_ep + 1 )) "$end_ep" $(( depth + 1 )) "$out_ndjson" || return $?
  else
    _gh_fetch_runs_window "$wf" "$branch" "$start_ep" "$mid_ep" $(( depth + 1 )) "$out_ndjson" || return $?
    _gh_fetch_runs_window "$wf" "$branch" "$mid_ep" "$end_ep" $(( depth + 1 )) "$out_ndjson" || return $?
  fi
}

_gh_fetch_runs_window() {
  local wf="$1" branch="$2" start_ep="$3" end_ep="$4" depth="$5" out_ndjson="$6"
  local start_iso end_iso probe_ep full_ep probe_raw probe_tc raw rc=0 meta
  # M2: depth 36 covers >2,100 years down to 1-second granularity (e.g., 2024-01-01..now needs ~27).
  if [ "$depth" -gt 36 ]; then
    echo "::error::Workflow run interval bisection exceeded max depth for ${wf}; failing closed." >&2
    return 2
  fi
  start_iso=$(_epoch_to_iso "$start_ep")
  end_iso=$(_epoch_to_iso "$end_ep")
  # M2: probe with per_page=1 first to skip empty spans and bisect >=1,000 spans without fetching 10 pages.
  probe_ep="repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?branch=${branch}&per_page=1&created=${start_iso}..${end_iso}"
  probe_raw=$(gh_api "$probe_ep") || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  probe_tc=$(jq -r "${JQ_PAGES} "'
    [pages] as $ps
    | if ($ps | length) == 0 or any($ps[]; type != "object" or (.total_count | type) != "number") then
        error("malformed workflow runs probe response")
      else ([$ps[].total_count] | max) end
  ' <<<"$probe_raw") || return 2
  if [ "$probe_tc" -eq 0 ]; then
    return 0
  fi
  if [ "$probe_tc" -ge 1000 ]; then
    _gh_bisect_runs_window "$wf" "$branch" "$start_ep" "$end_ep" "$depth" "$out_ndjson" "saturated ${probe_tc} probe"
    return $?
  fi

  full_ep="repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?branch=${branch}&per_page=100&created=${start_iso}..${end_iso}"
  raw=$(gh_api --paginate --slurp "$full_ep") || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  meta=$(_gh_classify_runs_pages <<<"$raw") || return 2
  case "$meta" in
    saturated*)
      _gh_bisect_runs_window "$wf" "$branch" "$start_ep" "$end_ep" "$depth" "$out_ndjson" "$meta"
      return $?
      ;;
    drift*)
      _gh_append_branch_runs "$branch" "$out_ndjson" <<<"$raw" || return 2
      raw=$(gh_api --paginate --slurp "$full_ep") || rc=$?
      [ "$rc" -eq 0 ] || return "$rc"
      meta=$(_gh_classify_runs_pages <<<"$raw") || return 2
      case "$meta" in
        saturated*)
          _gh_bisect_runs_window "$wf" "$branch" "$start_ep" "$end_ep" "$depth" "$out_ndjson" "$meta"
          return $?
          ;;
      esac
      ;;
  esac
  _gh_append_branch_runs "$branch" "$out_ndjson" <<<"$raw"
}

# H1 + M1 + M2: complete workflow-run enumerator across [START_ISO, END_ISO] with frozen
# upper bound, per_page=1 probe + automatic interval bisection when GitHub's 1,000-result
# cap is reached, boundary deduplication, and fail-closed error handling.
gh_list_workflow_runs_complete() {
  local wf="${1:?workflow required}" branch="${2:-main}" start_iso="${3:?start iso required}" end_iso="${4:?end iso required}"
  local start_ep end_ep out_ndjson rc=0
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  start_ep=$(_iso_to_epoch "$start_iso")
  end_ep=$(_iso_to_epoch "$end_iso")
  if [ "$start_ep" -gt "$end_ep" ]; then
    echo "[]"
    return 0
  fi
  out_ndjson=$(mktemp)
  _gh_fetch_runs_window "$wf" "$branch" "$start_ep" "$end_ep" 0 "$out_ndjson" || rc=$?
  if [ "$rc" -ne 0 ]; then
    rm -f "$out_ndjson"
    return "$rc"
  fi
  _gh_dedup_runs_ndjson "$out_ndjson"
}

# Single shared verifier for release-train `stable-ts-dist/manifest.json`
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
  case "${1:-}" in
    --gh-retry) shift; gh_retry "$@" ;;
    --jq) shift; gh_api_jq "$@" ;;
    --verify-manifest-attestation) shift; verify_train_manifest_attestation "$@" ;;
    --ensure-python-modules) shift; ensure_python_modules "$@" ;;
    --list-active-runs) shift; gh_list_active_workflow_runs "$@" ;;
    --list-runs-complete) shift; gh_list_workflow_runs_complete "$@" ;;
    *) gh_api "$@" ;;
  esac
fi
