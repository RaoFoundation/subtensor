#!/usr/bin/env bash
# Fail-closed, complete (interval-bisecting) check for single scheduled
# watch-mainnet-release SDK fallback (TS and Python: H1, H2, M3, M4, M5, M7, L-1, L-15a, L-15c).
# Usage: ts-watcher-fallback-state.sh [--target ts|python|python,ts] [RELEASE_TAG] [RELEASE_PUBLISHED_AT_ISO]

set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}"
raw_targets=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --target)
      raw_arg="${2:?--target requires ts, python, or comma-separated list}"
      IFS=',' read -r -a split_args <<<"$raw_arg"
      for t in "${split_args[@]}"; do
        [ -n "$t" ] && raw_targets+=("$t")
      done
      shift 2
      ;;
    --) shift; break ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) break ;;
  esac
done
if [ "${#raw_targets[@]}" -eq 0 ]; then
  raw_targets=("ts")
fi
targets=()
for t in "${raw_targets[@]}"; do
  case "$t" in
    ts|python)
      already=false
      for existing in ${targets[@]+"${targets[@]}"}; do
        [ "$existing" = "$t" ] && already=true
      done
      [ "$already" = "true" ] || targets+=("$t")
      ;;
    *) echo "invalid --target: $t (expected ts or python)" >&2; exit 2 ;;
  esac
done

release_tag="${1:-}"
published_at="${2:-}"
# Backward compatibility: single ISO-timestamp argument means no release_tag.
if [ -n "$release_tag" ] && [ -z "$published_at" ] && [[ "$release_tag" == *T*Z ]]; then
  published_at="$release_tag"
  release_tag=""
fi

# M7 + M4: bound per-pass /jobs queries so an outage never burns >1,000 REST requests/hr,
# and cap cache at 4096 entries evicting stale other-release entries FIRST so scans of
# large failed-run histories progress monotonically without cycling.
max_job_queries="${TS_FALLBACK_MAX_JOB_QUERIES:-40}"
cache_max_entries="${TS_FALLBACK_CACHE_MAX_ENTRIES:-4096}"
cache_file="${TS_FALLBACK_CACHE_FILE:-}"
cache_dir=""
if [ -n "$cache_file" ]; then
  cache_dir=$(dirname "$cache_file")
  mkdir -p "$cache_dir"
fi

# Key watcher SDK jobs by release tag `(v<spec>)` so failures from another release
# never suppress this release's fallback, while still handling legacy untagged job names
# via `($legacy_ok)`. Also treat an active `Cut GitHub release <tag>` job OR an active
# peer run whose `check` succeeded before downstream jobs materialized (M3) as blocking.
# L-1: use `ltrimstr` instead of regex escaping with broken `\1` backreference.
sdk_job_def='
def match_prefixes($prefixes):
  . as $n | any($prefixes[]; . as $p | $n == $p or ($n | startswith($p + " / ")));
def match_tagged_prefixes($prefixes):
  . as $n | ($tag != "") and any($prefixes[]; . as $p |
    $n == ($p + " (" + $tag + ")") or ($n | startswith($p + " (" + $tag + ") / ")));
def match_any_prefixes($prefixes):
  . as $n | any($prefixes[]; . as $p |
    $n == $p or ($n | startswith($p + " ")) or ($n | startswith($p + " (")));
def is_target_sdk_job:
  .name | if $tag == "" then match_any_prefixes($sdk_prefixes)
  else (match_tagged_prefixes($sdk_prefixes) or ($legacy_ok and match_prefixes($sdk_prefixes)))
  end;
def is_target_release_job:
  if $tag == "" then (.name | startswith($rel_pfx + " "))
  else (.name == ($rel_pfx + " " + $tag))
  end;
def job_release_tag:
  (.name // "") as $n
  | if ($n | startswith($rel_pfx + " ")) then
      ($n | ltrimstr($rel_pfx + " ") | capture("^(?<t>v[0-9]+)$") | .t) // null
    else
      ($n | capture("\\((?<t>v[0-9]+)\\)(?:$| / )") | .t) // null
    end;
'

# H1 + L2 + L24 + L-8: reuse `_iso_to_epoch`/`_epoch_to_iso` from gh-api-retry.sh and bound
# `clean_before_iso` by `min(pass_now_epoch, upper_bound_epoch) - 60` so pinned/past upper bounds
# never advance the clean window past `upper_bound`.
pass_now_epoch=$(date +%s)
upper_bound="${TS_FALLBACK_UPPER_BOUND_ISO:-$(_epoch_to_iso "$pass_now_epoch")}"
upper_epoch=$(_iso_to_epoch "$upper_bound")
clean_ref_epoch="$pass_now_epoch"
[ "$upper_epoch" -lt "$clean_ref_epoch" ] && clean_ref_epoch="$upper_epoch"
clean_before_iso=$(_epoch_to_iso $(( clean_ref_epoch - 60 )))
if [ -n "$published_at" ]; then
  created_floor=$(_epoch_to_iso $(( $(_iso_to_epoch "$published_at") - 48 * 3600 )))
else
  created_floor="${TS_FALLBACK_START_ISO:-2024-01-01T00:00:00Z}"
fi

# H2 + M1 + M7 + L-15a + L-15c: fetch workflow-run inventory ONCE even when evaluating both
# Python and TypeScript, deduplicate with shared JQ_DEDUP_BY_ID, and memoize per-run /jobs
# responses in a temporary directory across targets.
work_tmp=$(mktemp -d)
trap 'rm -rf "$work_tmp"' EXIT
active_file="$work_tmp/active.json"
window_file="$work_tmp/window.json"
jobs_memo_dir="$work_tmp/jobs"
mkdir -p "$jobs_memo_dir"
gh_list_active_workflow_runs "watch-mainnet-release.yml" main >"$active_file"
gh_list_workflow_runs_complete "watch-mainnet-release.yml" main "$created_floor" "$upper_bound" >"$window_file"

run_rows=$(jq -rs \
  --argjson self "$GITHUB_RUN_ID" \
  --arg tag "$release_tag" \
  --arg pub "$published_at" "
  if length != 2 or (.[0] | type) != \"array\" or (.[1] | type) != \"array\" then
    error(\"expected two JSON arrays of workflow runs\")
  else
    [(.[0] + .[1]) | (${JQ_DEDUP_BY_ID})[] | select(.head_branch == \"main\" and .id != \$self)] as \$runs
    | (
        [\$runs[] | select(.status != \"completed\")] | sort_by(.id) | reverse
        | .[] | \"active\t\(.id)\t\(.status)\t\(.updated_at // \"\")\"
      ),
      (
        [\$runs[]
          | select(.status == \"completed\")
          | select(.conclusion == \"failure\" or .conclusion == \"cancelled\" or .conclusion == \"timed_out\")
          | select(\$tag != \"\" or \$pub == \"\" or (.updated_at // \"\") >= \$pub)
        ] | sort_by(.id) | reverse
        | .[] | \"failed\t\(.id)\t\(.conclusion)\t\(.updated_at // \"\")\"
      )
  end
" "$active_file" "$window_file")

cache_lookup() {
  local key="$1"
  [ -n "$cache_file" ] && [ -f "$cache_file" ] || return 1
  jq -er --arg k "$key" 'if type == "object" and has($k) and (.[$k] | type) == "string" then .[$k] else error("miss") end' "$cache_file" 2>/dev/null
}

clean_window_hit() {
  local wk="$1" rid="$2" rupd="$3"
  [ -n "$cache_file" ] && [ -f "$cache_file" ] && [ -n "$rupd" ] || return 1
  jq -e --arg wk "$wk" --argjson id "$rid" --arg upd "$rupd" '
    type == "object"
    and (.__clean_windows | type == "object")
    and any(.__clean_windows[$wk][]?; .lo <= $id and $id <= .hi and ($upd < .before))
  ' "$cache_file" >/dev/null 2>&1
}

# L-9: single atomic JSON cache updater shared by `cache_store` and `clean_window_flush`.
_cache_update_json() {
  local jq_existing="$1" jq_init="$2"
  shift 2
  local tmp_c
  [ -n "$cache_file" ] || return 0
  tmp_c=$(mktemp "${cache_dir}/.fb-cache.XXXXXX")
  if [ -f "$cache_file" ] && jq -e 'type == "object"' "$cache_file" >/dev/null 2>&1; then
    jq "$@" "$jq_existing" "$cache_file" >"$tmp_c" && mv "$tmp_c" "$cache_file" || rm -f "$tmp_c"
  else
    jq -n "$@" "$jq_init" >"$tmp_c" && mv "$tmp_c" "$cache_file" || rm -f "$tmp_c"
  fi
}

# M4: prioritize keeping entries belonging to the active (target_sdk, release_tag) window
# over stale entries from older releases, while preserving compact __clean_windows ranges.
cache_store() {
  local tgt="$1" key="$2" val="$3" cur_pfx
  [ -n "$cache_file" ] || return 0
  cur_pfx="|${tgt}|${release_tag}|"
  _cache_update_json \
    '(.__clean_windows // {}) as $cw
      | del(.__clean_windows)
      | .[$k] = $v
      | (to_entries
         | if length <= $cap then from_entries
           else ([.[] | select(.key | contains($pfx) | not)] + [.[] | select(.key | contains($pfx))])[-$cap:] | from_entries
           end)
      | if ($cw | length) > 0 then .__clean_windows = $cw else . end' \
    '{($k): $v}' \
    --arg k "$key" --arg v "$val" --arg pfx "$cur_pfx" --argjson cap "$cache_max_entries"
}

# M4: persist verified clean failed-run ID interval [seg_lo, seg_hi] (strictly before clean_before_iso)
# so subsequent passes skip already-scanned ranges in O(1) even when entries exceed cache_max_entries.
clean_window_flush() {
  local wk="$1" lo="$2" hi="$3"
  [ -n "$cache_file" ] && [ -n "$lo" ] && [ -n "$hi" ] || return 0
  _cache_update_json \
    '.__clean_windows = (.__clean_windows // {})
      | .__clean_windows[$wk] = (
          ((.__clean_windows[$wk] // []) + [{lo: $lo, hi: $hi, before: $before}])
          | sort_by(.lo, .hi)
          | reduce .[] as $w ([];
              if length == 0 then [$w]
              elif (.[-1].hi + 1) >= $w.lo then
                .[-1] = {
                  lo: .[-1].lo,
                  hi: (if $w.hi > .[-1].hi then $w.hi else .[-1].hi end),
                  before: (if .[-1].before < $w.before then .[-1].before else $w.before end)
                }
              else . + [$w]
              end)
          | .[-32:]
        )' \
    '{__clean_windows: {($wk): [{lo: $lo, hi: $hi, before: $before}]}}' \
    --arg wk "$wk" --argjson lo "$lo" --argjson hi "$hi" --arg before "$clean_before_iso"
}

target_job_queries=0
FETCHED_JOBS_FILE=""
# C-1 + M-11: fail closed on ANY `/jobs` API or pagination failure (never return 0 under
# caller `|| return 1`, never leave/memoize a 0-byte or non-array memo), and enforce a
# fresh per-target `max_job_queries` budget so combined `--target python,ts` stays isolated.
fetch_jobs_cached() {
  local rid="$1" kind_label="$2" wk="$3" lo="$4" hi="$5"
  local memo="$jobs_memo_dir/${rid}.json"
  local tmp_memo="$jobs_memo_dir/.${rid}.tmp.$$"
  if [ -f "$memo" ]; then
    FETCHED_JOBS_FILE="$memo"
    return 0
  fi
  target_job_queries=$(( target_job_queries + 1 ))
  if [ "$target_job_queries" -gt "$max_job_queries" ]; then
    clean_window_flush "$wk" "$lo" "$hi"
    echo "::error::Exceeded max job-list queries ($max_job_queries) while scanning ${kind_label} watcher runs; failing closed." >&2
    return 1
  fi
  if ! gh_list_run_jobs_reconciled "$rid" >"$tmp_memo"; then
    rm -f "$tmp_memo"
    return 1
  fi
  if ! jq -e 'type == "array"' "$tmp_memo" >/dev/null 2>&1; then
    echo "::error::Malformed non-array /jobs response for watcher run $rid; failing closed." >&2
    rm -f "$tmp_memo"
    return 1
  fi
  mv "$tmp_memo" "$memo"
  FETCHED_JOBS_FILE="$memo"
  return 0
}

evaluate_target() {
  local target_sdk="$1"
  local output_key="${target_sdk}_auto_fallback"
  local label_sdk sdk_prefixes_json win_key seg_lo="" seg_hi="" decided=""
  target_job_queries=0
  label_sdk=$([ "$target_sdk" = "python" ] && echo "Python" || echo "TypeScript")
  if [ "$target_sdk" = "python" ]; then
    sdk_prefixes_json=$(jq -cn \
      --arg a "$PY_WATCH_NOTES_JOB_PREFIX" \
      --arg b "$PY_WATCH_CORE_JOB_PREFIX" \
      --arg c "$PY_WATCH_BUILD_JOB_PREFIX" \
      --arg d "$PY_WATCH_PUBLISH_JOB_PREFIX" \
      '[$a, $b, $c, $d]')
  else
    sdk_prefixes_json=$(jq -cn \
      --arg a "$TS_WATCH_NATIVE_JOB_PREFIX" \
      --arg b "$TS_WATCH_BUILD_JOB_PREFIX" \
      --arg c "$TS_WATCH_PUBLISH_JOB_PREFIX" \
      '[$a, $b, $c]')
  fi
  local jq_common=(
    --arg tag "$release_tag"
    --arg check_job "$TS_WATCH_CHECK_JOB"
    --arg rel_pfx "$TS_WATCH_RELEASE_JOB_PREFIX"
    --argjson sdk_prefixes "$sdk_prefixes_json"
  )
  win_key="${target_sdk}|${release_tag}|${published_at}"

  while IFS=$'\t' read -r kind run_id state_val run_updated; do
    [ -n "$run_id" ] || continue
    if [ "$kind" = "active" ]; then
      fetch_jobs_cached "$run_id" "active" "$win_key" "$seg_lo" "$seg_hi" || return 1
      # M3 + M8: treat an active peer run whose `check` job succeeded (before downstream
      # jobs materialize) as `scheduling`, EXCEPT never let a peer run that already owns
      # jobs tagged for another release (e.g., an older release waiting on approval) or an
      # unrelated SDK-only run suppress automatic recovery for THIS `$release_tag`.
      verdict=$(jq -r "${jq_common[@]}" --argjson legacy_ok true \
        "${sdk_job_def} . as \$all
         | (any(\$all[]; .name == \$check_job and .status == \"completed\" and .conclusion == \"success\")) as \$check_ok
         | (any(\$all[]; is_target_sdk_job)) as \$has_sdk_job
         | ((\$tag != \"\") and any(\$all[]; (job_release_tag) as \$jt | \$jt != null and \$jt != \$tag)) as \$has_other_release_job
         | if (\$all | length) == 0 then \"empty\"
           elif any(\$all[]; (.name == \$check_job and .status != \"completed\") or (is_target_release_job and .status != \"completed\") or (is_target_sdk_job and .status != \"completed\")) then \"active\"
           elif any(\$all[]; is_target_sdk_job and (.conclusion == \"failure\" or .conclusion == \"cancelled\" or .conclusion == \"timed_out\")) then \"failed_in_active_run\"
           elif \$check_ok and (\$has_sdk_job | not) and ((\$tag == \"\") or ((\$has_other_release_job | not) and all(\$all[]; .name == \$check_job or is_target_release_job))) then \"scheduling\"
           else \"\" end" "$FETCHED_JOBS_FILE")
      if [ -n "$verdict" ]; then
        echo "Another watcher run ($run_id, status=$state_val, state=$verdict) already owns or attempted ${label_sdk} recovery; skipping duplicate fallback." >&2
        echo "${output_key}=false"
        decided=true
        break
      fi
    else
      legacy_ok=false
      if [ -z "$published_at" ] || [ -z "$run_updated" ] || [[ ! "$run_updated" < "$published_at" ]]; then
        legacy_ok=true
      fi
      ckey="${run_id}|${run_updated}|${target_sdk}|${release_tag}|${legacy_ok}"
      if clean_window_hit "$win_key" "$run_id" "$run_updated"; then
        failed=""
      elif cached=$(cache_lookup "$ckey"); then
        failed="$cached"
      else
        fetch_jobs_cached "$run_id" "historical failed" "$win_key" "$seg_lo" "$seg_hi" || return 1
        failed=$(jq -r "${jq_common[@]}" --argjson legacy_ok "$legacy_ok" \
          "${sdk_job_def} first(.[] | select(is_target_sdk_job and (.conclusion == \"failure\" or .conclusion == \"cancelled\" or .conclusion == \"timed_out\")) | \"\(.name)=\(.conclusion)\") // \"\"" \
          "$FETCHED_JOBS_FILE")
        cache_store "$target_sdk" "$ckey" "$failed"
      fi
      if [ -n "$failed" ]; then
        echo "Prior watcher run $run_id already attempted ${label_sdk} recovery ($failed); dispatch watch-mainnet-release.yml (retry_target=${target_sdk}) manually to retry." >&2
        echo "${output_key}=false"
        decided=true
        break
      fi
      if [ -n "$run_updated" ] && [[ "$run_updated" < "$clean_before_iso" ]]; then
        [ -z "$seg_hi" ] && seg_hi="$run_id"
        seg_lo="$run_id"
      fi
    fi
  done <<< "$run_rows"

  if [ -z "$decided" ]; then
    clean_window_flush "$win_key" "$seg_lo" "$seg_hi"
    echo "${output_key}=true"
  fi
}

any_target_err=false
for target_sdk in "${targets[@]}"; do
  if ! evaluate_target "$target_sdk"; then
    echo "${target_sdk}_auto_fallback=error"
    any_target_err=true
  fi
done
[ "$any_target_err" = "true" ] && exit 1
exit 0
