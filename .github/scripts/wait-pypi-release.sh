#!/usr/bin/env bash
# Shared PyPI completion polling helper used after `uv publish` across
# release-train.yml, watch-mainnet-release.yml, and publish-python-stable.yml (L18).
#
# Required env: SDK_VERSION, CORE_VERSION, GITHUB_REPOSITORY
# Optional env: WAIT_ATTEMPTS (default 12), WAIT_INTERVAL (default 10)

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${SDK_VERSION:?SDK_VERSION is required}"
: "${CORE_VERSION:?CORE_VERSION is required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
attempts="${WAIT_ATTEMPTS:-12}"
interval="${WAIT_INTERVAL:-10}"

for attempt in $(seq 1 "$attempts"); do
  status=0
  python3 "$script_dir/check-python-release.py" \
    --sdk-version "$SDK_VERSION" \
    --core-version "$CORE_VERSION" \
    --repository "$GITHUB_REPOSITORY" || status=$?
  if [ "$status" -eq 0 ]; then
    exit 0
  fi
  if [ "$attempt" -lt "$attempts" ]; then
    echo "PyPI state not authoritative yet (attempt $attempt/$attempts); retrying."
    sleep "$interval"
  fi
done
echo "PyPI did not expose the complete attested release within $(( attempts * interval )) seconds." >&2
exit 1
