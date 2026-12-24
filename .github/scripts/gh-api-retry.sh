#!/usr/bin/env bash
# Shared GitHub CLI retry, pagination-reconciliation, bounded download,
# attestation verification, job-polling, and Python module helpers.
#
# Source this file for shell functions, or invoke it directly:
#   gh-api-retry.sh [--gh-retry|--jq|--verify-manifest-attestation|--ensure-python-modules|--list-active-runs|--list-runs-complete|--wait-for-run-job|--check-ts-complete] ...

# Shared workflow job & step name constants (single source of truth across
# wait-ts-publish-turn.sh, ts-watcher-fallback-state.sh, release-train-enactment-state.sh,
# and release-train.yml / watch-mainnet-release.yml).
TS_TRAIN_PLAN_JOB="Plan stable TypeScript for this runtime"
TS_TRAIN_NATIVE_JOB="Build bittensor-ts native addons"
TS_TRAIN_BUILD_JOB="Build the stable TypeScript SDK distribution"
TS_TRAIN_ATTEST_JOB="Attest the stable TypeScript SDK distribution"
TS_TRAIN_PUBLISH_JOB="Publish stable TypeScript once mainnet runs this upgrade"
TS_TRAIN_PYTHON_BUILD_JOB="Build the stable SDK distribution"
TS_TRAIN_PYTHON_ATTEST_JOB="Attest the stable Python SDK distribution"
TS_TRAIN_PYTHON_PUBLISH_JOB="Publish stable Python once mainnet runs this upgrade"
TS_TRAIN_PYTHON_PUBLISH_STEP="Publish to PyPI"
TS_TRAIN_DOCS_DEPLOY_JOB="Deploy production docs once mainnet runs this upgrade"
TS_TRAIN_DOCS_DEPLOY_STEP="Deploy to Vercel (production)"
TS_RC_PUBLISH_JOB="Publish TypeScript SDK rc to npm"
TS_STABLE_PUBLISH_JOB="Publish stable TypeScript packages to npm"
TS_WATCH_CHECK_JOB="Compare chain spec_version with main"
TS_WATCH_RELEASE_JOB_PREFIX="Cut GitHub release"
TS_WATCH_NATIVE_JOB_PREFIX="Build bittensor-ts native addons"
TS_WATCH_BUILD_JOB_PREFIX="Build the stable TypeScript SDK distribution"
TS_WATCH_PUBLISH_JOB_PREFIX="Publish TypeScript packages to npm"
PY_WATCH_NOTES_JOB_PREFIX="Check Python release notes"
PY_WATCH_CORE_JOB_PREFIX="Build bittensor-core wheels"
PY_WATCH_BUILD_JOB_PREFIX="Build Python SDK distribution (no secrets)"
PY_WATCH_PUBLISH_JOB_PREFIX="Publish Python packages to PyPI"
TS_TURN_STEP="Acquire npm publish turn"
TS_PUBLISH_STEP="Publish to npm"
# L22: construct upstream-job regex directly from shared job-name constants.
TS_TRAIN_UPSTREAM_PREFIXES="^(${TS_TRAIN_PLAN_JOB}|${TS_TRAIN_NATIVE_JOB}|${TS_TRAIN_BUILD_JOB})(\$| / )"
PY_TRAIN_UPSTREAM_PREFIXES="^(Plan stable Python for this runtime|Build bittensor-core stable wheels|${TS_TRAIN_PYTHON_BUILD_JOB})(\$| / )"

# Flatten gh api --paginate --slurp arrays or single JSON objects identically.
JQ_PAGES='def pages: if type == "array" then .[] else . end;'
# L-15a: single shared latest-observation deduplication by `.id`.
JQ_DEDUP_BY_ID='reduce .[] as $x ({}; .[$x.id | tostring] = $x) | [.[]] | sort_by(.id)'

_gh_retry_script_dir() {
  cd "$(dirname "${BASH_SOURCE[0]}")" && pwd
}

# Ensure Python modules (e.g. `cryptography`, `yaml`) are importable in python3,
# installing the matching Ubuntu `python3-*` packages once if needed.
ensure_python_modules() {
  local mods=("$@") missing=() apt_pkgs=() m
  [ "${#mods[@]}" -gt 0 ] || return 0
  for m in "${mods[@]}"; do
    python3 -c 'import importlib, sys; importlib.import_module(sys.argv[1])' "$m" 2>/dev/null || missing+=("$m")
  done
  [ "${#missing[@]}" -eq 0 ] && return 0
  if command -v apt-get >/dev/null 2>&1; then
    for m in "${missing[@]}"; do
      case "$m" in
        cryptography) apt_pkgs+=(python3-cryptography) ;;
        pyasn1) apt_pkgs+=(python3-pyasn1) ;;
        yaml) apt_pkgs+=(python3-yaml) ;;
        packaging) apt_pkgs+=(python3-packaging) ;;
        tomlkit) apt_pkgs+=(python3-tomlkit) ;;
        *) echo "::error::Unknown python module for ensure_python_modules: $m" >&2; return 1 ;;
      esac
    done
    sudo apt-get update -qq
    sudo apt-get install -y --no-install-recommends "${apt_pkgs[@]}"
  fi
  python3 -c 'import importlib, sys; [importlib.import_module(m) for m in sys.argv[1:]]' "${mods[@]}"
}

# L-6: clean up temporary files without defining a nested global function inside `_gh_exec_with_retry`.
_gh_rm_tmpfiles() {
  local f
  for f in "$@"; do
    [ -n "$f" ] && rm -f "$f"
  done
}

# L5 + L6 + L7 + L11 + L20 + M-14: single shared bounded-retry engine backing both `gh_retry`
# and `gh_download_bounded` with per-attempt stderr isolation, immediate stop on HTTP 404
# or stream-cap overflow, per-call timeout, preserved caller errexit, and absolute GH_API_DEADLINE.
# Exit code contract (L7):
#   124 = overall GH_API_DEADLINE expired (terminal)
#   125 = per-attempt timeout expired while overall deadline remains (retryable by callers)
_gh_exec_with_retry() {
  local mode="${1:?mode required}"
  shift
  local delay="${GH_API_RETRY_DELAY:-2}" max_attempts="${GH_API_RETRY_ATTEMPTS:-3}" dl="${GH_API_DEADLINE:-}"
  local api_timeout out_file="" max_bytes="" endpoint="" sdir=""
  local extra_gh_args=()
  if [ "$mode" = "download" ]; then
    endpoint="${1:?endpoint required}"
    out_file="${2:?output path required}"
    max_bytes="${3:?max bytes required}"
    shift 3
    extra_gh_args=("$@")
    api_timeout="${GH_API_TIMEOUT:-120}"
    sdir=$(_gh_retry_script_dir)
  else
    api_timeout="${GH_API_TIMEOUT:-60}"
  fi
  local attempt tmp_out="" tmp_err tmp_cap_err="" rc gh_rc cap_rc eff_timeout rem sleep_for deadline_capped had_errexit
  [ "$mode" = "cmd" ] && tmp_out=$(mktemp)
  [ "$mode" = "download" ] && tmp_cap_err=$(mktemp)
  tmp_err=$(mktemp)

  for (( attempt = 1; attempt <= max_attempts; attempt++ )); do
    eff_timeout="$api_timeout"
    deadline_capped=false
    if [ -n "$dl" ]; then
      rem=$(( dl - $(date +%s) ))
      if [ "$rem" -le 0 ]; then
        [ -n "$out_file" ] && rm -f "$out_file"
        _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
        echo "gh_${mode}: deadline reached before attempt $attempt" >&2
        return 124
      fi
      if [ "$rem" -lt "$eff_timeout" ]; then
        eff_timeout="$rem"
        deadline_capped=true
      fi
    fi
    [ -n "$tmp_out" ] && : >"$tmp_out"
    [ -n "$tmp_cap_err" ] && : >"$tmp_cap_err"
    : >"$tmp_err"
    rc=0
    if [ "$mode" = "download" ]; then
      rm -f "$out_file"
      local gh_cmd=(gh api)
      [ "${#extra_gh_args[@]}" -gt 0 ] && gh_cmd+=("${extra_gh_args[@]}")
      gh_cmd+=("$endpoint")
      if command -v timeout >/dev/null 2>&1; then
        gh_cmd=(timeout "$eff_timeout" "${gh_cmd[@]}")
      fi
      # M-14: isolate gh vs stream-cap stderr into separate files and save/restore caller errexit.
      had_errexit=0
      case "$-" in *e*) had_errexit=1 ;; esac
      set +e
      "${gh_cmd[@]}" 2>"$tmp_err" \
        | python3 "$sdir/release_archive.py" stream-cap "$out_file" "$max_bytes" 2>"$tmp_cap_err"
      local pipe_rc=("${PIPESTATUS[@]}")
      [ "$had_errexit" -eq 1 ] && set -e
      [ -s "$tmp_cap_err" ] && cat "$tmp_cap_err" >>"$tmp_err"
      gh_rc=${pipe_rc[0]:-1}
      cap_rc=${pipe_rc[1]:-1}
      if [ "$gh_rc" -eq 0 ] && [ "$cap_rc" -eq 0 ]; then
        _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
        return 0
      fi
      rm -f "$out_file"
      if [ "$cap_rc" -ne 0 ] && grep -q 'exceeds size limit' "$tmp_cap_err"; then
        cat "$tmp_err" >&2
        _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
        return 1
      fi
      rc="$gh_rc"
      [ "$rc" -eq 0 ] && rc="$cap_rc"
    else
      if command -v timeout >/dev/null 2>&1; then
        timeout "$eff_timeout" gh "$@" >"$tmp_out" 2>"$tmp_err" || rc=$?
      else
        gh "$@" >"$tmp_out" 2>"$tmp_err" || rc=$?
      fi
      if [ "$rc" -eq 0 ]; then
        cat "$tmp_out"
        [ -s "$tmp_err" ] && cat "$tmp_err" >&2
        _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
        return 0
      fi
    fi

    # L7: distinguish per-attempt timeout (125) from overall GH_API_DEADLINE expiry (124).
    if [ "$rc" -eq 124 ]; then
      if [ -n "$dl" ] && { [ "$deadline_capped" = "true" ] || [ $(( dl - $(date +%s) )) -le 0 ]; }; then
        [ -s "$tmp_err" ] && cat "$tmp_err" >&2
        _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
        return 124
      fi
      echo "gh_retry: per-attempt timeout (${eff_timeout}s) on attempt $attempt" >>"$tmp_err"
      rc=125
    fi
    if grep -q 'HTTP 404' "$tmp_err"; then
      cat "$tmp_err" >&2
      _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
      return "$rc"
    fi
    if [ -n "$dl" ] && [ $(( dl - $(date +%s) )) -le 0 ]; then
      cat "$tmp_err" >&2
      _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
      return 124
    fi
    if [ "$attempt" -lt "$max_attempts" ] && [ "$delay" -gt 0 ]; then
      sleep_for="$delay"
      if [ -n "$dl" ]; then
        rem=$(( dl - $(date +%s) ))
        if [ "$rem" -le "$sleep_for" ]; then
          cat "$tmp_err" >&2
          _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
          return 124
        fi
      fi
      sleep "$sleep_for"
    fi
  done
  cat "$tmp_err" >&2
  _gh_rm_tmpfiles "$tmp_err" "$tmp_cap_err" "$tmp_out"
  return "$rc"
}

gh_retry() {
  _gh_exec_with_retry cmd "$@"
}

# M12: non-idempotent `gh workflow run` dispatch — single bounded-timeout attempt so a
# timeout or ambiguous 5xx never triggers duplicate recovery runs.
gh_workflow_run() {
  GH_API_RETRY_ATTEMPTS=1 _gh_exec_with_retry cmd workflow run "$@"
}

gh_api() {
  gh_retry api "$@"
}

# L3: fetch an optional GitHub REST resource distinguishing HTTP 404 (exit 10)
# from non-404 API/network errors (stderr printed, exit non-zero != 10).
gh_api_optional() {
  local err rc=0 out
  err=$(mktemp)
  if out=$(gh_api "$@" 2>"$err"); then
    rm -f "$err"
    printf '%s\n' "$out"
    return 0
  else
    rc=$?
  fi
  if grep -q 'HTTP 404' "$err"; then
    rm -f "$err"
    return 10
  fi
  cat "$err" >&2
  rm -f "$err"
  [ "$rc" -eq 10 ] && rc=1
  return "$rc"
}

# L2: resolve and validate a lightweight Git commit tag (exit 0 + prints 40-hex sha | 10 = HTTP 404 | 11 = annotated/invalid tag | other = API error).
gh_resolve_lightweight_tag() {
  local tag="${1:?tag required}" json rc=0 obj_type sha
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  if json=$(gh_api_optional "repos/$GITHUB_REPOSITORY/git/ref/tags/$tag"); then
    :
  else
    rc=$?
    return "$rc"
  fi
  obj_type=$(jq -r '.object.type // ""' <<<"$json")
  if [ "$obj_type" != "commit" ]; then
    echo "::error::release tag $tag must be a lightweight Git tag pointing to a commit (got type '${obj_type:-missing}')." >&2
    return 11
  fi
  sha=$(jq -r '.object.sha // ""' <<<"$json")
  if ! [[ "$sha" =~ ^[0-9a-f]{40}$ ]]; then
    echo "::error::release tag $tag returned invalid commit sha '${sha:-empty}'." >&2
    return 11
  fi
  printf '%s\n' "$sha"
}

# L2: verify a lightweight Git tag exists and points to EXPECTED_SHA.
gh_verify_lightweight_tag() {
  local tag="${1:?tag required}" expected_sha="${2:?expected sha required}" sha rc=0
  sha=$(gh_resolve_lightweight_tag "$tag") || rc=$?
  if [ "$rc" -ne 0 ]; then
    [ "$rc" -eq 10 ] && echo "::error::release tag $tag not found." >&2
    return "$rc"
  fi
  if [ "$sha" != "$expected_sha" ]; then
    echo "::error::release tag $tag points at $sha, not expected commit $expected_sha." >&2
    return 12
  fi
  printf '%s\n' "$sha"
}

# L-19: single authoritative GitHub release JSON state parser shared across
# `watch-mainnet-release.yml` (`check` + `release`) and `release-train.yml` (`propose-mainnet`).
# Consistently validates `target_commitish`, `draft`, and `prerelease` booleans!
# Populates GH_RELEASE_STATE (draft|prerelease|final), GH_RELEASE_TARGET_SHA,
# GH_RELEASE_IS_DRAFT, GH_RELEASE_IS_PRERELEASE, GH_RELEASE_PUBLISHED_AT.
gh_parse_release_json() {
  local json="${1:?release json required}" parsed
  GH_RELEASE_STATE=""
  GH_RELEASE_TARGET_SHA=""
  GH_RELEASE_IS_DRAFT="false"
  GH_RELEASE_IS_PRERELEASE="false"
  GH_RELEASE_PUBLISHED_AT=""
  parsed=$(jq -er '
    (.target_commitish | strings | select(test("^[0-9a-f]{40}$"))) as $sha
    | (.draft | if type == "boolean" then . else error("draft must be boolean") end) as $draft
    | (.prerelease | if type == "boolean" then . else error("prerelease must be boolean") end) as $pre
    | (.published_at // .created_at // "") as $pub
    | (if $draft then "draft" elif $pre then "prerelease" else "final" end) as $st
    | "\($st)\t\($sha)\t\($draft)\t\($pre)\t\($pub)"
  ' <<<"$json") || return 1
  IFS=$'\t' read -r GH_RELEASE_STATE GH_RELEASE_TARGET_SHA GH_RELEASE_IS_DRAFT GH_RELEASE_IS_PRERELEASE GH_RELEASE_PUBLISHED_AT <<<"$parsed"
  return 0
}

# Fetch and parse GitHub release metadata for TAG (HTTP 404 -> GH_RELEASE_STATE=missing, rc=0).
gh_inspect_release_tag() {
  local tag="${1:?tag required}" rel_rc=0
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  GH_RELEASE_JSON=""
  GH_RELEASE_STATE="missing"
  GH_RELEASE_TARGET_SHA=""
  GH_RELEASE_IS_DRAFT="false"
  GH_RELEASE_IS_PRERELEASE="false"
  GH_RELEASE_PUBLISHED_AT=""
  if GH_RELEASE_JSON=$(gh_api_optional "repos/$GITHUB_REPOSITORY/releases/tags/${tag}"); then
    :
  else
    rel_rc=$?
    if [ "$rel_rc" -eq 10 ]; then
      return 0
    fi
    return "$rel_rc"
  fi
  gh_parse_release_json "$GH_RELEASE_JSON"
}

# L16 + L5: stream `gh api ENDPOINT` directly to OUT_FILE through `release_archive.py stream-cap`
# using the shared retry/timeout/deadline engine without duplicating the ZIP in a stdout buffer.
gh_download_bounded() {
  _gh_exec_with_retry download "$@"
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

# L-13: paginated commit-status context lookup across all pages of `/commits/{sha}/statuses`
# (unlike `/commits/{sha}/status`, which only returns the first page of statuses).
# GitHub orders `/statuses` newest-first across pages, so `first(...)` is the latest state.
gh_commit_status_state() {
  local sha="${1:?commit sha required}" context="${2:?status context required}" repo="${3:-${GITHUB_REPOSITORY:-}}"
  : "${repo:?repository required}"
  gh_api_jq "repos/${repo}/commits/${sha}/statuses?per_page=100" \
    '(if (type == "array" and length > 0 and (.[0] | type) == "array") then [.[][]] else . end) | first(.[] | select(.context == $ctx) | .state) // ""' \
    --arg ctx "$context"
}

# M1 + L-15a: deduplicate an NDJSON items temp file keeping the LATEST observation per `.id`
# (never stale attempt-1 state) while preserving jq's exit code.
_gh_dedup_runs_ndjson() {
  local ndjson="$1" rc=0
  jq -s "$JQ_DEDUP_BY_ID" "$ndjson" || rc=$?
  rm -f "$ndjson"
  return "$rc"
}

# M1 + M5 + M9: validate each page has numeric `total_count` and array `$field` (`workflow_runs`, `jobs`, or `artifacts`),
# returning `min_tc max_tc raw_count` (never silently accepting malformed JSON or mid-pass total_count drift).
_gh_validate_collection_pages() {
  local field="$1"
  jq -r --arg f "$field" "${JQ_PAGES} "'
    [pages] as $ps
    | if ($ps | length) == 0 or any($ps[]; type != "object" or (.total_count | type) != "number" or (.[$f] | type) != "array") then
        error("malformed " + $f + " response")
      else
        "\([$ps[].total_count] | min) \([$ps[].total_count] | max) \([$ps[][$f][]] | length)"
      end
  '
}

# H3 + H5 + M1 + M5 + M9: single shared page-reconciliation helper used across workflow_runs,
# jobs, and artifacts. Requires a SINGLE internally consistent pagination pass (`min_tc == max_tc`
# and `cur_distinct >= max_tc`) — never unions items across attempts so constant-count item
# replacement cannot mask an omission or retain stale deleted entries.
# Returns: 0 = reconciled | 3 = >=1000 saturation | 4 = persistent drift | 124 = deadline | other = API error
_gh_fetch_reconciled_collection() {
  local ep="$1" field="$2" out_ndjson="$3" label="$4" branch_filter="${5:-}"
  local attempt raw rc min_tc page_tc raw_cnt cur_file cur_distinct
  cur_file=$(mktemp)
  page_tc=0
  cur_distinct=0
  for attempt in 1 2 3; do
    rc=0
    raw=$(gh_api --paginate --slurp "$ep") || rc=$?
    if [ "$rc" -ne 0 ]; then
      rm -f "$cur_file"
      return "$rc"
    fi
    if ! read -r min_tc page_tc raw_cnt < <(_gh_validate_collection_pages "$field" <<<"$raw"); then
      rm -f "$cur_file"
      return 2
    fi
    if [ "$page_tc" -ge 1000 ] || [ "$raw_cnt" -ge 1000 ]; then
      rm -f "$cur_file"
      return 3
    fi
    : >"$cur_file"
    if ! jq -c --arg f "$field" "${JQ_PAGES} pages | .[\$f][]" <<<"$raw" >"$cur_file"; then
      rm -f "$cur_file"
      return 2
    fi
    if ! cur_distinct=$(jq -s 'unique_by(.id) | length' "$cur_file"); then
      rm -f "$cur_file"
      return 2
    fi
    # M1 + M-5: accept ONLY a single complete, internally consistent snapshot (`min_tc == page_tc`
    # and `cur_distinct == page_tc`), retrying both excess and deficient counts and emitting ONLY that fresh attempt.
    if [ "$min_tc" -eq "$page_tc" ] && [ "$cur_distinct" -eq "$page_tc" ]; then
      if [ -n "$branch_filter" ]; then
        jq -c --arg br "$branch_filter" -s "${JQ_DEDUP_BY_ID}[] | select(.head_branch == \$br)" "$cur_file" >>"$out_ndjson" || { rm -f "$cur_file"; return 2; }
      else
        jq -c -s "${JQ_DEDUP_BY_ID}[]" "$cur_file" >>"$out_ndjson" || { rm -f "$cur_file"; return 2; }
      fi
      rm -f "$cur_file"
      return 0
    fi
  done
  echo "::warning::Persistent ${field} pagination drift for ${label} (distinct=${cur_distinct}, total_count=${page_tc})." >&2
  rm -f "$cur_file"
  return 4
}

_gh_fetch_reconciled_runs() {
  _gh_fetch_reconciled_collection "$1" workflow_runs "$3" "$4" "$2"
}

# L-9: single shared reconciled collection array wrapper used across jobs, artifacts, and sha-runs.
_gh_list_reconciled_array() {
  local ep="$1" field="$2" label="$3" branch_filter="${4:-}"
  local out_ndjson rc=0
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  out_ndjson=$(mktemp)
  _gh_fetch_reconciled_collection "$ep" "$field" "$out_ndjson" "$label" "$branch_filter" || rc=$?
  if [ "$rc" -eq 3 ]; then
    echo "::error::${label} listing saturated GitHub REST 1,000-result cap; failing closed." >&2
    rm -f "$out_ndjson"
    return 2
  elif [ "$rc" -eq 4 ]; then
    echo "::error::${label} listing remained incomplete after pagination reconciliation; failing closed." >&2
    rm -f "$out_ndjson"
    return 2
  elif [ "$rc" -ne 0 ]; then
    rm -f "$out_ndjson"
    return "$rc"
  fi
  _gh_dedup_runs_ndjson "$out_ndjson"
}

# H3 + M1 + M9 + L-9: paginated `/actions/runs/{id}/jobs` fetcher reconciling `total_count` vs distinct job IDs.
gh_list_run_jobs_reconciled() {
  local run_id="${1:?run id required}"
  _gh_list_reconciled_array \
    "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/jobs?filter=latest&per_page=100" \
    jobs "run ${run_id} jobs"
}

# H3 + L-9: paginated `/actions/runs/{id}/artifacts` fetcher reconciling `total_count` vs distinct artifact IDs.
gh_list_run_artifacts_reconciled() {
  local run_id="${1:?run id required}" name_filter="${2:-}"
  local ep="repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/artifacts?per_page=100"
  [ -n "$name_filter" ] && ep="repos/$GITHUB_REPOSITORY/actions/runs/${run_id}/artifacts?name=${name_filter}&per_page=100"
  _gh_list_reconciled_array "$ep" artifacts "run ${run_id} artifacts"
}

# H3 + L-9: reconciled workflow-run lookup by `head_sha` + `branch`.
gh_list_workflow_runs_for_sha() {
  local wf="${1:?workflow required}" sha="${2:?commit sha required}" branch="${3:-main}"
  _gh_list_reconciled_array \
    "repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?head_sha=${sha}&per_page=100" \
    workflow_runs "${wf} (head_sha=${sha})" "$branch"
}

# H1 + M1 + M2 + M5: enumerate all active (non-completed) runs for WORKFLOW on BRANCH in
# reverse-transition order (including `action_required` and querying `in_progress` LAST so
# forward transitions queued -> in_progress are always captured).
gh_list_active_workflow_runs() {
  local wf="${1:?workflow required}" branch="${2:-main}"
  local st ep rc out_ndjson
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  out_ndjson=$(mktemp)
  for st in requested pending waiting queued action_required in_progress; do
    ep="repos/$GITHUB_REPOSITORY/actions/workflows/${wf}/runs?branch=${branch}&status=${st}&per_page=100"
    rc=0
    _gh_fetch_reconciled_runs "$ep" "$branch" "$out_ndjson" "${wf} (status=${st})" || rc=$?
    if [ "$rc" -eq 3 ]; then
      echo "::error::Active workflow run query for ${wf} (status=${st}) saturated GitHub REST 1,000-result cap; failing closed." >&2
      rm -f "$out_ndjson"
      return 2
    elif [ "$rc" -eq 4 ]; then
      echo "::error::Active workflow run query for ${wf} (status=${st}) remained incomplete after pagination reconciliation retries; failing closed." >&2
      rm -f "$out_ndjson"
      return 2
    elif [ "$rc" -ne 0 ]; then
      rm -f "$out_ndjson"
      return "$rc"
    fi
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
  local wf="$1" branch="$2" start_ep="$3" end_ep="$4" depth="$5" out_ndjson="$6" reason="$7"
  local start_iso mid_ep
  if [ "$start_ep" -ge "$end_ep" ]; then
    start_iso=$(_epoch_to_iso "$start_ep")
    echo "::error::Workflow run query for ${wf} at ${start_iso} failed (${reason}) within 1 second; failing closed." >&2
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
  local start_iso end_iso probe_ep full_ep probe_raw probe_tc rc=0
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
  rc=0
  _gh_fetch_reconciled_runs "$full_ep" "$branch" "$out_ndjson" "${wf} (${start_iso}..${end_iso})" || rc=$?
  if [ "$rc" -eq 3 ]; then
    _gh_bisect_runs_window "$wf" "$branch" "$start_ep" "$end_ep" "$depth" "$out_ndjson" "saturated 1000-result cap"
    return $?
  elif [ "$rc" -eq 4 ]; then
    _gh_bisect_runs_window "$wf" "$branch" "$start_ep" "$end_ep" "$depth" "$out_ndjson" "persistent pagination drift"
    return $?
  fi
  return "$rc"
}

# H1 + M1 + M2 + M5: complete workflow-run enumerator across [START_ISO, END_ISO] with frozen
# upper bound, per_page=1 probe + automatic interval bisection on saturation or persistent drift.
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

# H3 + M1 + L12: shared verifier for GitHub-hosted build-provenance attestations
# (TS `manifest.json` and Python `SHA256SUMS`) via `gh_retry`, obeying timeout,
# GH_API_DEADLINE, `--deny-self-hosted-runners`, and immutable `GITHUB_REPOSITORY_ID`.
verify_train_file_attestation() {
  local file_path="${1:?file path required}"
  local release_sha="${2:?release sha required}"
  local workflow_file="${3:-release-train.yml}"
  local source_ref="${4:-refs/heads/main}"
  local out
  : "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
  local args=(
    attestation verify "$file_path"
    --repo "$GITHUB_REPOSITORY" --deny-self-hosted-runners
    --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/${workflow_file}"
    --source-ref "$source_ref" --source-digest "$release_sha"
  )
  if [ -n "${GITHUB_REPOSITORY_ID:-}" ]; then
    out=$(gh_retry "${args[@]}" --format json) || return $?
    jq -e --arg rid "$GITHUB_REPOSITORY_ID" \
      'type == "array" and length > 0 and any(.[]; .verificationResult.signature.certificate.sourceRepositoryIdentifier == $rid)' \
      <<<"$out" >/dev/null || {
      echo "::error::attestation sourceRepositoryIdentifier for ${file_path} did not match GITHUB_REPOSITORY_ID ($GITHUB_REPOSITORY_ID)" >&2
      return 1
    }
  else
    gh_retry "${args[@]}"
  fi
}

verify_train_manifest_attestation() {
  verify_train_file_attestation "$1" "$2" "release-train.yml" "refs/heads/main"
}

# L12: shared paginated poller for a sibling job in the current workflow run
# (used by both publish-python-on-enactment and publish-ts-on-enactment).
# Usage: wait_for_run_job JOB_NAME [UPSTREAM_PREFIX_RE] [POLL_DEADLINE_EPOCH]
# Exit codes: 0 = completed success | 10 = completed skipped (no failed upstream) | 1 = failure/timeout
wait_for_run_job() {
  local job_name="${1:?job name required}"
  local upstream_re="${2:-}"
  local poll_deadline="${3:-}"
  local attempt jobs_json state failed_upstream remaining sleep_for
  : "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}"
  for attempt in $(seq 1 150); do
    if [ -n "$poll_deadline" ]; then
      remaining=$(( poll_deadline - $(date +%s) ))
      if [ "$remaining" -le 0 ]; then
        echo "::error::$job_name did not finish before poll deadline." >&2
        return 1
      fi
    fi
    # H3 + M-5: use reconciled `/jobs` pagination and fail closed on ambiguous duplicate job names.
    jobs_json=$(GH_API_DEADLINE="$poll_deadline" gh_list_run_jobs_reconciled "$GITHUB_RUN_ID") \
      || jobs_json=""
    state=$(jq -r --arg name "$job_name" '
      [.[]? | select(.name == $name)] as $matches
      | if ($matches | length) > 1 then "AMBIGUOUS \($matches | length)"
        elif ($matches | length) == 1 then "\($matches[0].status) \($matches[0].conclusion // "")"
        else "" end
    ' <<<"${jobs_json:-[]}")
    case "$state" in
      AMBIGUOUS*)
        echo "::error::Ambiguous workflow jobs: found ${state#AMBIGUOUS } jobs named '$job_name' in run $GITHUB_RUN_ID; failing closed." >&2
        return 1
        ;;
      "completed success")
        echo "$job_name succeeded."
        return 0
        ;;
      "completed skipped")
        if [ -n "$upstream_re" ]; then
          failed_upstream=$(jq -r --arg upstream_re "$upstream_re" '
            [.[]?
              | select(.name | test($upstream_re))
              | select(.conclusion != null and .conclusion != "success" and .conclusion != "skipped")
              | "\(.name)=\(.conclusion)"] | join(", ")' <<<"${jobs_json:-[]}")
          if [ -n "$failed_upstream" ]; then
            echo "::error::$job_name was skipped because upstream job(s) failed ($failed_upstream)." >&2
            return 1
          fi
          return 10
        fi
        echo "::error::$job_name finished as 'skipped', so there is nothing to upload." >&2
        return 1
        ;;
      completed*)
        echo "::error::$job_name finished as '${state#completed }', so there is nothing to upload." >&2
        return 1
        ;;
    esac
    sleep_for=60
    if [ -n "$poll_deadline" ]; then
      remaining=$(( poll_deadline - $(date +%s) ))
      if [ "$remaining" -le 0 ]; then
        echo "::error::$job_name is still '${state:-not listed}' at poll deadline." >&2
        return 1
      fi
      [ "$remaining" -lt "$sleep_for" ] && sleep_for="$remaining"
      echo "$job_name is '${state:-not listed}'; waiting ($attempt/150, ${remaining}s left before poll deadline)."
    else
      echo "$job_name is '${state:-not listed}'; waiting ($attempt/150)."
    fi
    sleep "$sleep_for"
  done
  echo "::error::$job_name did not finish within 150 minutes." >&2
  return 1
}

# L12: shared mainnet npm completion check wrapper avoiding repeated CLI arg blocks across workflows.
# Usage: check_ts_complete VERSION PACKAGE_JSON [EXTRA check-ts-release.py ARGS...]
check_ts_complete() {
  local version="${1:?version required}" pkg_json="${2:?package.json path required}"
  shift 2
  local sdir args
  sdir=$(_gh_retry_script_dir)
  : "${GITHUB_REPOSITORY:?}"
  args=(
    --version "$version"
    --repository "$GITHUB_REPOSITORY"
    --environment mainnet
    --expected-tag latest
    --package-json "$pkg_json"
  )
  [ -n "${GITHUB_REPOSITORY_ID:-}" ] && args+=(--repository-id "$GITHUB_REPOSITORY_ID")
  python3 "$sdir/check-ts-release.py" "${args[@]}" "$@"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  set -euo pipefail
  case "${1:-}" in
    --gh-retry) shift; gh_retry "$@" ;;
    --api-optional) shift; gh_api_optional "$@" ;;
    --resolve-lightweight-tag) shift; gh_resolve_lightweight_tag "$@" ;;
    --verify-lightweight-tag) shift; gh_verify_lightweight_tag "$@" ;;
    --workflow-run) shift; gh_workflow_run "$@" ;;
    --download-bounded) shift; gh_download_bounded "$@" ;;
    --jq) shift; gh_api_jq "$@" ;;
    --commit-status-state) shift; gh_commit_status_state "$@" ;;
    --list-run-jobs) shift; gh_list_run_jobs_reconciled "$@" ;;
    --list-run-artifacts) shift; gh_list_run_artifacts_reconciled "$@" ;;
    --list-runs-for-sha) shift; gh_list_workflow_runs_for_sha "$@" ;;
    --verify-file-attestation) shift; verify_train_file_attestation "$@" ;;
    --verify-manifest-attestation) shift; verify_train_manifest_attestation "$@" ;;
    --ensure-python-modules) shift; ensure_python_modules "$@" ;;
    --list-active-runs) shift; gh_list_active_workflow_runs "$@" ;;
    --list-runs-complete) shift; gh_list_workflow_runs_complete "$@" ;;
    --wait-for-run-job) shift; wait_for_run_job "$@" ;;
    --check-ts-complete) shift; check_ts_complete "$@" ;;
    *) gh_api "$@" ;;
  esac
fi
