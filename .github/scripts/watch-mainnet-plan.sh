#!/usr/bin/env bash
# Single authoritative trigger-planning engine for `watch-mainnet-release.yml`
# (executed directly by both the workflow `check` job and `test_ts_release_scripts.py`, H1 + M3).
#
# Modes:
#   watch-mainnet-plan.sh --scope
#     Inputs (env): EVENT_NAME, RETRY_TARGET, RELEASE_NEEDED, TARGET_MISMATCH
#     Outputs: promote_release, python_in_scope, ts_in_scope
#
#   watch-mainnet-plan.sh --decide
#     Inputs (env): EVENT_NAME, FINALIZE_ONLY, TRAIN_HANDOFF, RETRY_TARGET, ENABLE_NPM_PUBLISH,
#                   ANNOUNCE_DRY_RUN, RETRY_ANNOUNCE, TWEET, FORCE_TS_RETRY,
#                   TARGET_MISMATCH, RELEASE_NEEDED, PYTHON_NEEDED, PYPI_CHECK_ERROR,
#                   TS_NEEDED, TS_CHECK_ERROR, TS_ARTIFACT_ID,
#                   TRAIN_PUBLISHES_PYTHON, TRAIN_PUBLISHES_TS, PYTHON_AUTO_FALLBACK, TS_AUTO_FALLBACK
#     Outputs: promote_release, python_in_scope, ts_in_scope, ts_dispatch_eligible,
#              python_trigger, ts_trigger, ts_mode, verify_finalized_assets, check_exit_code

set -euo pipefail

mode="${1:?mode (--scope|--decide) required}"

event_name="${EVENT_NAME:-schedule}"
finalize_only="${FINALIZE_ONLY:-false}"
train_handoff="${TRAIN_HANDOFF:-false}"
retry_target="${RETRY_TARGET:-all}"
enable_npm="${ENABLE_NPM_PUBLISH:-false}"
announce_dry_run="${ANNOUNCE_DRY_RUN:-false}"
retry_announce="${RETRY_ANNOUNCE:-false}"
tweet="${TWEET:-false}"
force_ts_retry="${FORCE_TS_RETRY:-false}"
target_mismatch="${TARGET_MISMATCH:-false}"
release_needed="${RELEASE_NEEDED:-false}"

# H1 + M6 + L23: compute manual-target booleans ONCE and derive release promotion + scope from them.
# Never consume release promotion on a stale targeted single-SDK dispatch (python or ts),
# and whenever this run WILL promote the release (`promote_release=true`), keep BOTH Python
# and TS in scope so `on_finalize` fallback is never silently dropped for the other SDK.
python_manual_target=true
ts_manual_target=true
if [ "$event_name" = "workflow_dispatch" ]; then
  [ "$retry_target" = "ts" ] && python_manual_target=false
  [ "$retry_target" = "python" ] && ts_manual_target=false
fi

# M-1: never consume release promotion on ANY stale workflow_dispatch whose expected target
# spec/sha mismatches mainnet (including coalesced `retry_target=all` fallback handoffs).
promote_release="$release_needed"
if [ "$release_needed" = "true" ] && [ "$event_name" = "workflow_dispatch" ] \
    && [ "$target_mismatch" = "true" ]; then
  promote_release=false
fi

python_in_scope=true
ts_in_scope=true
if [ "$promote_release" != "true" ]; then
  python_in_scope="$python_manual_target"
  ts_in_scope="$ts_manual_target"
fi

if [ "$mode" = "--scope" ]; then
  printf 'promote_release=%s\npython_in_scope=%s\nts_in_scope=%s\n' \
    "$promote_release" "$python_in_scope" "$ts_in_scope"
  exit 0
fi

[ "$mode" = "--decide" ] || { echo "unknown mode: $mode" >&2; exit 2; }

python_needed="${PYTHON_NEEDED:-false}"
pypi_check_error="${PYPI_CHECK_ERROR:-false}"
ts_needed="${TS_NEEDED:-false}"
ts_check_error="${TS_CHECK_ERROR:-false}"
ts_artifact_id="${TS_ARTIFACT_ID:-}"
train_publishes_python="${TRAIN_PUBLISHES_PYTHON:-false}"
train_publishes_ts="${TRAIN_PUBLISHES_TS:-false}"
python_auto_fallback="${PYTHON_AUTO_FALLBACK:-false}"
ts_auto_fallback="${TS_AUTO_FALLBACK:-false}"

# M-7: automatic release-train handoffs (`train_handoff=true`) follow scheduled-recovery
# ownership (`python_auto_fallback`/`ts_auto_fallback` + `on_finalize`) instead of
# unconditional manual override, preventing duplicate builds/approvals alongside cron runs.
python_dispatch_eligible=false
if [ "$event_name" = "workflow_dispatch" ] && [ "$finalize_only" != "true" ] && [ "$train_handoff" != "true" ] \
    && [ "$python_manual_target" = "true" ] && [ "$target_mismatch" != "true" ]; then
  python_dispatch_eligible=true
fi

ts_dispatch_eligible=false
if [ "$event_name" = "workflow_dispatch" ] && [ "$finalize_only" != "true" ] && [ "$train_handoff" != "true" ] \
    && [ "$ts_manual_target" = "true" ] && [ "$target_mismatch" != "true" ] \
    && { [ "$train_publishes_ts" != "true" ] || [ "$force_ts_retry" = "true" ]; }; then
  ts_dispatch_eligible=true
fi

# H1 + M5 + M6: `retry_target` only scopes manual `now` retries; `on_finalize` still runs for
# whichever SDK is not actively published by the train when `promote_release=true`, and
# scheduled post-finalization runs use bounded `python_auto_fallback` / `ts_auto_fallback`.
python_trigger=none
if [ "$announce_dry_run" != "true" ] && [ "$python_in_scope" = "true" ] && [ "$python_needed" = "true" ] \
    && { [ "$promote_release" = "true" ] || [ "$pypi_check_error" != "true" ]; }; then
  if [ "$python_auto_fallback" = "true" ] || [ "$python_dispatch_eligible" = "true" ]; then
    python_trigger=now
  elif [ "$promote_release" = "true" ] && [ "$train_publishes_python" != "true" ]; then
    python_trigger=on_finalize
  fi
fi

ts_trigger=none
ts_mode=skip
if [ "$enable_npm" = "true" ] && [ "$announce_dry_run" != "true" ] && [ "$ts_in_scope" = "true" ] \
    && [ "$ts_needed" = "true" ] && { [ "$promote_release" = "true" ] || [ "$ts_check_error" != "true" ]; }; then
  if [ "$ts_auto_fallback" = "true" ] || [ "$ts_dispatch_eligible" = "true" ]; then
    ts_trigger=now
  elif [ "$promote_release" = "true" ] && [ "$train_publishes_ts" != "true" ]; then
    ts_trigger=on_finalize
  fi
  if [ "$ts_trigger" != "none" ]; then
    if [ -n "$ts_artifact_id" ]; then
      ts_mode=reuse
    else
      ts_mode=build
    fi
  fi
fi

verify_finalized_assets=false
if [ "$release_needed" = "false" ] && {
  [ "$python_trigger" != "none" ] || [ "$ts_mode" != "skip" ] \
    || [ "$retry_announce" = "true" ] || [ "$announce_dry_run" = "true" ] || [ "$tweet" = "true" ]
}; then
  verify_finalized_assets=true
fi

check_exit_code=0
if [ "$promote_release" = "false" ]; then
  if [ "$event_name" = "schedule" ] && { [ "$pypi_check_error" = "true" ] || [ "$ts_check_error" = "true" ]; }; then
    # L-5: check whether real downstream work is actually scheduled (`*_trigger != none`),
    # not raw `*_auto_fallback` (which can be true when a target is disabled/out of scope).
    if { [ "$ts_trigger" != "none" ] && [ "$ts_check_error" != "true" ]; } \
        || { [ "$python_trigger" != "none" ] && [ "$pypi_check_error" != "true" ]; }; then
      check_exit_code=0
    else
      check_exit_code=2
    fi
  elif [ "$event_name" = "workflow_dispatch" ]; then
    if [ "$retry_target" = "python" ] && [ "$pypi_check_error" = "true" ]; then
      check_exit_code=2
    elif [ "$retry_target" = "ts" ] && [ "$ts_check_error" = "true" ]; then
      check_exit_code=2
    else
      pypi_err_rel=false; ts_err_rel=false; has_work=false
      [ "$pypi_check_error" = "true" ] && [ "$python_in_scope" = "true" ] && pypi_err_rel=true
      [ "$ts_check_error" = "true" ] && [ "$ts_in_scope" = "true" ] && ts_err_rel=true
      if [ "$retry_announce" = "true" ] || [ "$announce_dry_run" = "true" ] || [ "$tweet" = "true" ] \
          || [ "$python_trigger" != "none" ] || [ "$ts_mode" != "skip" ]; then
        has_work=true
      fi
      if { [ "$pypi_err_rel" = "true" ] || [ "$ts_err_rel" = "true" ]; } && [ "$has_work" = "false" ]; then
        check_exit_code=2
      fi
    fi
  fi
fi

cat <<EOF
release_needed=$release_needed
promote_release=$promote_release
python_in_scope=$python_in_scope
ts_in_scope=$ts_in_scope
ts_dispatch_eligible=$ts_dispatch_eligible
python_trigger=$python_trigger
ts_trigger=$ts_trigger
ts_mode=$ts_mode
verify_finalized_assets=$verify_finalized_assets
check_exit_code=$check_exit_code
EOF
