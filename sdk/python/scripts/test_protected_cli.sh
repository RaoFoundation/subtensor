#!/usr/bin/env bash
# Run the real btcli lifecycles, each against its own disposable, single-validator chain.
set -euo pipefail

ROOT=$(git rev-parse --show-toplevel)
NODE=${PROTECTED_E2E_NODE:-$ROOT/target/release/node-subtensor}
# The node may come from another commit, so the chains boot the runtime next to it
# and not the one it carries.
export SUBTENSOR_LOCALNET_RUNTIME_WASM=${SUBTENSOR_LOCALNET_RUNTIME_WASM:-$(dirname "$NODE")/wbuild/node-subtensor-runtime/node_subtensor_runtime.compact.compressed.wasm}
RPC_PORT=${PROTECTED_E2E_PORT:-9957}
SEALING_MS=${PROTECTED_E2E_SEALING:-400}
EVIDENCE=${E2E_EVIDENCE_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/protected-cli-e2e.XXXXXX")}
mkdir -p "$EVIDENCE"

# Every test runs at the same time as the others, on a chain of its own.
LIFECYCLE=test_cli_protected_migration_cancel_execute_and_rotate
REFILL=test_cli_protected_controller_refill
NAMES=(coldkey-lifecycle coldkey-refill multisig-lifecycle multisig-refill)
TESTS=("${LIFECYCLE}[coldkey]" "${REFILL}[coldkey]" "${LIFECYCLE}[multisig]" "${REFILL}[multisig]")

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
  for _ in $(seq 1 600); do
    kill -0 "$pid" 2>/dev/null || break
    # Never attach to an unrelated node that already occupies the requested
    # port. Our own process must have successfully published its RPC listener.
    if ! grep -Eq "Running JSON-RPC server: addr=127[.]0[.]0[.]1:${port}([, ]|$)" \
      "$log_file"; then
      sleep 0.1
      continue
    fi
    if curl --fail --silent --max-time 2 -H 'Content-Type: application/json' \
      -d '{"jsonrpc":"2.0","id":1,"method":"state_getRuntimeVersion","params":[]}' \
      "http://127.0.0.1:$port" | python3 -c \
      'import json,sys; assert "specVersion" in json.load(sys.stdin)["result"]' 2>/dev/null; then
      ready=true
      break
    fi
    sleep 0.1
  done
  [[ "$ready" == true ]] || { echo "Disposable node ($log_file) did not start" >&2; return 1; }
}

assert_runtime() {
  local port=$1
  curl --fail --silent --show-error --max-time 10 -H 'Content-Type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"state_getStorageHash","params":["0x3a636f6465"]}' \
    "http://127.0.0.1:$port" | python3 -c '
import hashlib, json, sys
with open(sys.argv[1], "rb") as wasm:
    code = hashlib.blake2b(wasm.read(), digest_size=32).hexdigest()
if json.load(sys.stdin).get("result") != f"0x{code}":
    sys.exit(f"the chain does not run {sys.argv[1]}")' "$SUBTENSOR_LOCALNET_RUNTIME_WASM"
}

for i in "${!NAMES[@]}"; do
  start_node "${NAMES[i]}" "$((RPC_PORT + i))"
done
for i in "${!NAMES[@]}"; do
  wait_node "${NODE_PIDS[i]}" "$((RPC_PORT + i))" "${NODE_LOGS[i]}"
  assert_runtime "$((RPC_PORT + i))"
done

cd "$ROOT/sdk/python"
TEST_PIDS=()
for i in "${!NAMES[@]}"; do
  E2E_WALLET_ENDPOINT="ws://127.0.0.1:$((RPC_PORT + i))" E2E_EVIDENCE_DIR="$EVIDENCE/${NAMES[i]}" \
    INSTA_UPDATE=no uv run --no-sync pytest "tests/e2e/test_protected_cli.py::${TESTS[i]}" -x -vv \
    >"$EVIDENCE/pytest-${NAMES[i]}.log" 2>&1 &
  TEST_PIDS+=("$!")
done

failed=0
for i in "${!NAMES[@]}"; do
  wait "${TEST_PIDS[i]}" || failed=1
  echo "=== protected-cli [${NAMES[i]}] ==="
  cat "$EVIDENCE/pytest-${NAMES[i]}.log"
  # pytest also exits with success when it skipped the test.
  grep -q ' PASSED ' "$EVIDENCE/pytest-${NAMES[i]}.log" || failed=1
done
(( failed == 0 ))
