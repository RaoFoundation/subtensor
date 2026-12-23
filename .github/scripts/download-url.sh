#!/usr/bin/env bash
# Download URL to OUTPUT and check it against SHA256 (64 hex digits), starting over
# when the server stops sending. GitHub's download servers sometimes accept a
# request and then send nothing for two minutes, while a new request succeeds at
# once.
#
# A stalled request costs 10 s (5 s if there is no connection); after six requests
# the script fails. It leaves no OUTPUT whose digest differs.
set -euo pipefail

if [[ $# -lt 3 || ! "$2" =~ ^[0-9a-f]{64}$ ]]; then
  echo "usage: $0 URL SHA256 OUTPUT [CURL_ARGUMENT...]" >&2
  exit 2
fi
url=$1
sha256=$2
output=$3
shift 3

curl --fail --silent --show-error --location \
  --connect-timeout 5 --speed-limit 50000 --speed-time 10 \
  --retry 5 --retry-all-errors --retry-delay 1 \
  "$@" --output "$output" "$url"
actual=$(sha256sum "$output")
if [[ "${actual%% *}" != "$sha256" ]]; then
  rm -f "$output"
  echo "$url has the SHA-256 ${actual%% *}, not $sha256" >&2
  exit 1
fi
