#!/usr/bin/env bash
# Shared PyPI completion polling helper used after `uv publish` across
# release-train.yml, watch-mainnet-release.yml, and publish-python-stable.yml (H5, L18).
#
# Required env: SDK_VERSION, CORE_VERSION, GITHUB_REPOSITORY
# Optional env: WAIT_ATTEMPTS (default 12), WAIT_INTERVAL (default 10), JOB_DEADLINE (unix epoch seconds)

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${SDK_VERSION:?SDK_VERSION is required}"
: "${CORE_VERSION:?CORE_VERSION is required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
attempts="${WAIT_ATTEMPTS:-12}"
interval="${WAIT_INTERVAL:-10}"
deadline="${JOB_DEADLINE:-}"

for attempt in $(seq 1 "$attempts"); do
  # H5: obey shared JOB_DEADLINE so post-publish PyPI polling never runs into the 360m job timeout.
  check_cmd=(
    python3 "$script_dir/check-python-release.py"
    --sdk-version "$SDK_VERSION"
    --core-version "$CORE_VERSION"
    --repository "$GITHUB_REPOSITORY"
  )
  if [ -n "$deadline" ]; then
    rem=$(( deadline - $(date +%s) ))
    if [ "$rem" -le 0 ]; then
      echo "::error::Job deadline reached before PyPI exposed the complete attested release." >&2
      exit 1
    fi
    check_cmd+=(--deadline "$deadline")
    if command -v timeout >/dev/null 2>&1; then
      check_cmd=(timeout "$rem" "${check_cmd[@]}")
    fi
  fi
  status=0
  "${check_cmd[@]}" || status=$?
  if [ "$status" -eq 0 ]; then
    exit 0
  fi
  if [ "$attempt" -lt "$attempts" ]; then
    sleep_for="$interval"
    if [ -n "$deadline" ]; then
      rem=$(( deadline - $(date +%s) ))
      if [ "$rem" -le 0 ]; then
        echo "::error::Job deadline reached before PyPI exposed the complete attested release." >&2
        exit 1
      fi
      [ "$rem" -lt "$sleep_for" ] && sleep_for="$rem"
    fi
    echo "PyPI state not authoritative yet (attempt $attempt/$attempts); retrying."
    sleep "$sleep_for"
  fi
done
echo "PyPI did not expose the complete attested release within $(( attempts * interval )) seconds." >&2
exit 1
