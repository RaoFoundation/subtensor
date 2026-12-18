#!/usr/bin/env bash
# Restrict the live OIDC bearer token to the reviewed Worker HTTPS origin.
set -euo pipefail

EXPECTED_WORKER_URL='https://bittensor-release-tweet.inti-gate.workers.dev'
[ "${WORKER_URL:-}" = "$EXPECTED_WORKER_URL" ] || {
  echo "RELEASE_TWEET_WORKER_URL must exactly equal $EXPECTED_WORKER_URL" >&2
  exit 1
}
