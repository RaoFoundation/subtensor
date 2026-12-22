#!/usr/bin/env bash
# Scrape a try-runtime state snapshot that provably matches a finalized block.
#
#   resolve: check the endpoint's genesis hash, pin its finalized block and
#            record the header's stateRoot and runtime version as outputs.
#   create:  scrape that block with `try-runtime create-snapshot --at` through
#            try-runtime-keys-proxy.py and fail unless the scraped state's
#            storage root equals the pinned stateRoot, so a scrape that dropped
#            or truncated keys can never be used.

set -euo pipefail

usage() {
  cat >&2 <<'EOF'
Usage:
  try-runtime-verified-snapshot.sh resolve NETWORK WS_URI GENESIS_HASH OUTPUT_FILE
  try-runtime-verified-snapshot.sh create NETWORK WS_URI BLOCK_HASH STATE_ROOT SNAPSHOT_FILE

resolve appends block-hash, block-number, state-root, spec-name and
spec-version to OUTPUT_FILE. create needs TRY_RUNTIME_BIN and opens
SNAPSHOT_RPC_CLIENTS (default 1) RPC clients through the keys proxy.
EOF
  exit 2
}

resolve() {
  [[ $# -eq 4 ]] || usage
  local network="$1" ws_uri="$2" expected_genesis="$3" output_file="$4"
  local http_uri="${ws_uri/#wss:/https:}"
  http_uri="${http_uri/#ws:/http:}"

  rpc() {
    curl -fsS -m 30 --retry 4 --retry-delay 5 --retry-all-errors \
      -H 'Content-Type: application/json' \
      -d "{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"$1\",\"params\":$2}" \
      "$http_uri"
  }

  local genesis
  genesis=$(rpc chain_getBlockHash '[0]' | jq -er '.result')
  echo "endpoint genesis: $genesis"
  if [[ "$genesis" != "$expected_genesis" ]]; then
    echo "::error::$network endpoint $http_uri serves genesis $genesis, expected $expected_genesis"
    exit 1
  fi

  local finalized_hash header number_hex finalized_number state_root
  finalized_hash=$(rpc chain_getFinalizedHead '[]' | jq -er '.result')
  if [[ ! "$finalized_hash" =~ ^0x[0-9a-fA-F]{64}$ ]]; then
    echo "::error::$network endpoint returned invalid finalized block hash: $finalized_hash" >&2
    exit 1
  fi
  header=$(rpc chain_getHeader "[\"$finalized_hash\"]")
  number_hex=$(jq -er '.result.number' <<< "$header")
  if [[ ! "$number_hex" =~ ^0x[0-9a-fA-F]{1,16}$ ]]; then
    echo "::error::$network header at $finalized_hash returned invalid block number: $number_hex" >&2
    exit 1
  fi
  finalized_number=$((16#${number_hex#0x}))
  state_root=$(jq -er '.result.stateRoot' <<< "$header")
  if [[ ! "$state_root" =~ ^0x[0-9a-f]{64}$ ]]; then
    echo "::error::$network header at $finalized_hash returned invalid stateRoot: $state_root" >&2
    exit 1
  fi

  local runtime_version spec_name spec_version
  runtime_version=$(rpc state_getRuntimeVersion "[\"$finalized_hash\"]")
  spec_name=$(jq -er '.result.specName' <<< "$runtime_version")
  if [[ ! "$spec_name" =~ ^[A-Za-z0-9._-]+$ ]]; then
    echo "::error::$network runtime at $finalized_hash returned invalid specName: $spec_name" >&2
    exit 1
  fi
  spec_version=$(jq -er '.result.specVersion' <<< "$runtime_version")
  if [[ ! "$spec_version" =~ ^[0-9]+$ ]]; then
    echo "::error::$network runtime at $finalized_hash returned invalid specVersion: $spec_version" >&2
    exit 1
  fi

  echo "finalized block: $finalized_number ($finalized_hash, stateRoot=$state_root)"
  echo "runtime: $spec_name/$spec_version"
  {
    echo "block-hash=$finalized_hash"
    echo "block-number=$finalized_number"
    echo "state-root=$state_root"
    echo "spec-name=$spec_name"
    echo "spec-version=$spec_version"
  } >> "$output_file"
}

create() {
  [[ $# -eq 5 ]] || usage
  local network="$1" ws_uri="$2" block_hash="$3" expected_state_root="$4" snapshot="$5"
  : "${TRY_RUNTIME_BIN:?TRY_RUNTIME_BIN must point at the try-runtime binary}"
  local clients="${SNAPSHOT_RPC_CLIENTS:-1}"
  if [[ ! "$clients" =~ ^[1-9][0-9]*$ ]]; then
    echo "invalid SNAPSHOT_RPC_CLIENTS: $clients" >&2
    exit 2
  fi
  if [[ ! "$block_hash" =~ ^0x[0-9a-fA-F]{64}$ ]]; then
    echo "invalid BLOCK_HASH: $block_hash" >&2
    exit 2
  fi
  if [[ ! "$expected_state_root" =~ ^0x[0-9a-f]{64}$ ]]; then
    echo "invalid STATE_ROOT: $expected_state_root" >&2
    exit 2
  fi

  local log_dir="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
  local create_log="$log_dir/$network-create-snapshot.log"
  # Global: the EXIT trap reads proxy_pid and proxy_log.
  proxy_log="$log_dir/$network-keys-proxy.log"
  local proxy_script
  proxy_script="$(dirname "${BASH_SOURCE[0]}")/try-runtime-keys-proxy.py"

  # try-runtime-cli v0.10.1 expects state_getKeysPaged to return its start
  # key, but nodes exclude it, so keys that sit exactly on one of its range
  # starts would be missing from the snapshot. Scrape through a local proxy
  # that returns existing start keys (see the proxy script).
  local proxy_port=9944
  uv run --quiet --locked --script "$proxy_script" \
    "$ws_uri" "$proxy_port" > "$proxy_log" 2>&1 &
  proxy_pid=$!
  trap 'kill "$proxy_pid" 2>/dev/null || true; grep -v "^listening on " "$proxy_log" || true' EXIT
  for _ in $(seq 120); do
    grep -q '^listening on ' "$proxy_log" && break
    kill -0 "$proxy_pid" 2>/dev/null || break
    sleep 1
  done
  if ! grep -q '^listening on ' "$proxy_log"; then
    echo "::error::state_getKeysPaged proxy did not start"
    exit 1
  fi

  # v0.10.1 exposes parallelism only through the number of URI values; each
  # client creates four remote-externalities value-fetch workers. The
  # positional path must precede --uri because --uri is variadic.
  local rpc_uri="ws://127.0.0.1:$proxy_port"
  local rpc_uris=()
  for ((client = 0; client < clients; client++)); do
    rpc_uris+=("$rpc_uri")
  done
  RUST_LOG=remote-ext=debug "$TRY_RUNTIME_BIN" create-snapshot \
    "$snapshot" \
    --uri "${rpc_uris[@]}" \
    --at "$block_hash" \
    2>&1 | tee "$create_log"

  # The scraped state's trie root must equal the block header's stateRoot, so
  # a partial or truncated scrape is never used.
  local actual_state_root
  actual_state_root=$(
    sed -nE 's/.*initialized state externalities with storage root (0x[0-9a-f]{64}) .*/\1/p' "$create_log" \
      | tail -n 1
  )
  if [[ -z "$actual_state_root" ]]; then
    echo "::error::$network snapshot log did not report a storage root; refusing to use an unverified snapshot"
    exit 1
  fi
  if [[ "$actual_state_root" != "$expected_state_root" ]]; then
    echo "::error::$network snapshot storage root $actual_state_root does not match block header stateRoot $expected_state_root"
    exit 1
  fi
  echo "Verified snapshot storage root matches block header stateRoot: $actual_state_root"
}

[[ $# -ge 1 ]] || usage
command="$1"
shift
case "$command" in
  resolve) resolve "$@" ;;
  create) create "$@" ;;
  *) usage ;;
esac
