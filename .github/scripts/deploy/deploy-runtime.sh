#!/usr/bin/env bash
# Upgrades devnet or testnet and succeeds once the chain runs this wasm.
#
# A finished upgrade is what counts, and only the chain tells: the connection can
# drop before the transaction arrives, or after it. So the chain is read after
# every attempt, and a lost transaction is sent again. A second one cannot take
# effect twice: until the first is in a block both use the same nonce, and after
# it the chain refuses the same spec_version.
#
# Usage: DEPLOY_SEED=<seed> deploy-runtime.sh <ws-url> <https-url> <spec_version> <wasm-file> [option of deploy-wasm-pq.py]

set -euo pipefail

ws="${1:?WebSocket RPC URL required}"
https="${2:?https RPC URL required}"
spec="${3:?spec_version required}"
wasm=$(realpath "${4:?wasm file required}")
shift 4
attempts="${ATTEMPTS:-3}"

cd "$(dirname "$0")"
python="${PYTHON:-../../../sdk/python/.venv/bin/python}"

for ((attempt = 1; attempt <= attempts; attempt++)); do
  # Waiting for the confirmation has hung for up to an hour before, so it is cut
  # off after five minutes; a deploy normally takes one.
  status=0
  PYTHONUNBUFFERED=1 timeout --kill-after=10 300 "$python" deploy-wasm-pq.py "$@" "$ws" "$wasm" || status=$?
  [ "$status" -eq 0 ] || echo "::warning::attempt $attempt of $attempts: the deploy script ended with status $status (124: cut off after five minutes); the chain decides."

  # Only the deploy script gets the key. On non-final attempts, fail early after
  # RETRY_BEST_WAIT_SECONDS (default 60 s) if even the best block still does not
  # run this wasm, while keeping the full WAIT_SECONDS when already included.
  best_deadline=()
  if [ "$attempt" -lt "$attempts" ]; then
    best_deadline=(BEST_DEADLINE_SECONDS="${RETRY_BEST_WAIT_SECONDS:-60}")
  fi
  wait_status=0
  env -u DEPLOY_SEED "${best_deadline[@]}" ../await-chain-runtime.sh "$https" "$spec" "$wasm" || wait_status=$?
  [ "$wait_status" -eq 0 ] && exit 0
  [ "$wait_status" -eq 3 ] && exit 3
done
exit 1
