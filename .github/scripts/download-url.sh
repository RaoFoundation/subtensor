#!/usr/bin/env bash
# Download URL to OUTPUT, starting over when the server stops sending. GitHub's
# download servers sometimes accept a request and then send nothing for two
# minutes, while a new request succeeds at once.
#
# A stalled request costs 10 s (5 s if there is no connection); after six requests
# the script fails.
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "usage: $0 URL OUTPUT [CURL_ARGUMENT...]" >&2
  exit 2
fi
url=$1
output=$2
shift 2

curl --fail --silent --show-error --location \
  --connect-timeout 5 --speed-limit 50000 --speed-time 10 \
  --retry 5 --retry-all-errors --retry-delay 1 \
  "$@" --output "$output" "$url"
