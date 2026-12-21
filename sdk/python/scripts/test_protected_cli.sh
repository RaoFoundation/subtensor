#!/usr/bin/env bash
# Run the real btcli lifecycle against a disposable, single-validator chain.
set -euo pipefail

ROOT=$(git rev-parse --show-toplevel)
NODE=${PROTECTED_E2E_NODE:-$ROOT/target/release/node-subtensor}
RPC_PORT=${PROTECTED_E2E_PORT:-9957}
SEALING_MS=${PROTECTED_E2E_SEALING:-400}
EVIDENCE=${E2E_EVIDENCE_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/protected-cli-e2e.XXXXXX")}
mkdir -p "$EVIDENCE"
NODE_PIDS=()
NODE_LOGS=()
cleanup() {
  local status=$?
  for pid in "${NODE_PIDS[@]}"; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  if [[ "$status" != 0 ]]; then
    for log_file in "${NODE_LOGS[@]}"; do
      if [[ -f "$log_file" ]]; then
        echo "=== $log_file ===" >&2
        tail -n 80 "$log_file" >&2
      fi
    done
  fi
  exit "$status"
}
trap cleanup EXIT

start_node() {
  local name=$1
  local port=$2
  local log_file="$EVIDENCE/node-${name}.log"
  NODE_LOGS+=("$log_file")
  "$NODE" --chain dev --tmp --alice --validator --sealing "$SEALING_MS" \
    --rpc-port "$port" --port 0 --prometheus-port 0 --rpc-methods Unsafe \
    --no-telemetry --no-mdns --unsafe-force-node-key-generation >"$log_file" 2>&1 &
  NODE_PIDS+=("$!")
}

wait_node() {
  local pid=$1
  local port=$2
  local log_file=$3
  local ready=false
  for _ in $(seq 1 120); do
    kill -0 "$pid" 2>/dev/null || break
    # Never attach to an unrelated node that already occupies the requested
    # port. Our own process must have successfully published its RPC listener.
    if ! grep -Eq "Running JSON-RPC server: addr=127[.]0[.]0[.]1:${port}([, ]|$)" \
      "$log_file"; then
      sleep 0.5
      continue
    fi
    if curl --fail --silent --max-time 2 -H 'Content-Type: application/json' \
      -d '{"jsonrpc":"2.0","id":1,"method":"state_getRuntimeVersion","params":[]}' \
      "http://127.0.0.1:$port" | python3 -c \
      'import json,sys; assert "specVersion" in json.load(sys.stdin)["result"]' 2>/dev/null; then
      ready=true
      break
    fi
    sleep 0.5
  done
  [[ "$ready" == true ]] || { echo "Disposable node ($log_file) did not start" >&2; return 1; }
}

COLDKEY_PORT=$RPC_PORT
MULTISIG_LIFECYCLE_PORT=$((RPC_PORT + 1))
MULTISIG_REFILL_PORT=$((RPC_PORT + 2))
start_node coldkey "$COLDKEY_PORT"
start_node multisig-lifecycle "$MULTISIG_LIFECYCLE_PORT"
start_node multisig-refill "$MULTISIG_REFILL_PORT"
wait_node "${NODE_PIDS[0]}" "$COLDKEY_PORT" "${NODE_LOGS[0]}"
wait_node "${NODE_PIDS[1]}" "$MULTISIG_LIFECYCLE_PORT" "${NODE_LOGS[1]}"
wait_node "${NODE_PIDS[2]}" "$MULTISIG_REFILL_PORT" "${NODE_LOGS[2]}"

cd "$ROOT/sdk/python"
coldkey_out="$EVIDENCE/pytest-coldkey.log"
lifecycle_out="$EVIDENCE/pytest-multisig-lifecycle.log"
refill_out="$EVIDENCE/pytest-multisig-refill.log"
E2E_WALLET_ENDPOINT="ws://127.0.0.1:$COLDKEY_PORT" E2E_EVIDENCE_DIR="$EVIDENCE" \
  INSTA_UPDATE=no uv run --no-sync pytest tests/e2e/test_protected_cli.py -k coldkey -x -vv \
  >"$coldkey_out" 2>&1 &
pid_coldkey=$!
E2E_WALLET_ENDPOINT="ws://127.0.0.1:$MULTISIG_LIFECYCLE_PORT" E2E_EVIDENCE_DIR="$EVIDENCE" \
  INSTA_UPDATE=no uv run --no-sync pytest tests/e2e/test_protected_cli.py \
  -k "test_cli_protected_migration_cancel_execute_and_rotate and multisig" -x -vv \
  >"$lifecycle_out" 2>&1 &
pid_lifecycle=$!
E2E_WALLET_ENDPOINT="ws://127.0.0.1:$MULTISIG_REFILL_PORT" E2E_EVIDENCE_DIR="$EVIDENCE" \
  INSTA_UPDATE=no uv run --no-sync pytest tests/e2e/test_protected_cli.py \
  -k "test_cli_protected_controller_refill and multisig" -x -vv \
  >"$refill_out" 2>&1 &
pid_refill=$!

rc_coldkey=0
rc_lifecycle=0
rc_refill=0
wait "$pid_coldkey" || rc_coldkey=$?
wait "$pid_lifecycle" || rc_lifecycle=$?
wait "$pid_refill" || rc_refill=$?
echo "=== protected-cli [coldkey] ==="
cat "$coldkey_out"
echo "=== protected-cli [multisig lifecycle] ==="
cat "$lifecycle_out"
echo "=== protected-cli [multisig refill] ==="
cat "$refill_out"
(( rc_coldkey == 0 && rc_lifecycle == 0 && rc_refill == 0 ))
