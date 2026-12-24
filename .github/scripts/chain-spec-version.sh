#!/usr/bin/env bash
# Prints the spec_version a chain runs now. One dropped connection must not
# stop a release, so the query is tried ATTEMPTS times.
#
# Usage: chain-spec-version.sh <https-rpc-url>

set -euo pipefail

url="${1:?usage: chain-spec-version.sh <https-rpc-url>}"
attempts="${ATTEMPTS:-5}"

for attempt in $(seq 1 "$attempts"); do
  if spec=$(curl -sSf --connect-timeout 10 --max-time 30 \
      -H "Content-Type: application/json" \
      -d '{"id":1,"jsonrpc":"2.0","method":"state_getRuntimeVersion","params":[]}' \
      "$url" | jq -er '.result.specVersion | numbers'); then
    echo "$spec"
    exit 0
  fi
  echo "could not read the spec_version of $url (attempt $attempt of $attempts)" >&2
  [ "$attempt" -eq "$attempts" ] || sleep "${RETRY_SECONDS:-3}"
done
exit 1
