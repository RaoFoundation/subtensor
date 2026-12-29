#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

log_file="clone-node.log"
ready_attempts=4500
advance_timeout_seconds=60

usage() {
  cat >&2 <<'EOF'
Usage: start-local-clone-and-wait.sh MODE

Modes:
  accelerated   Seal every 250ms and require 20 blocks of advancement
  manual        Use manual sealing and require RPC health only
  node-default  Preserve the node's default sealing and require RPC health only
  verify        Confirm an already-started clone node answers RPC health
EOF
  exit 2
}

[[ $# -eq 1 ]] || usage
mode="$1"

cd "$REPO_ROOT"
node_pid=""
case "$mode" in
  accelerated)
    nohup ./clones/scripts/start-local-clone.sh --sealing 250 </dev/null > "$log_file" 2>&1 &
    node_pid=$!
    ;;
  manual)
    nohup ./clones/scripts/start-local-clone.sh --sealing manual </dev/null > "$log_file" 2>&1 &
    node_pid=$!
    ;;
  node-default)
    nohup ./clones/scripts/start-local-clone.sh </dev/null > "$log_file" 2>&1 &
    node_pid=$!
    ;;
  verify)
    ;;
  *) usage ;;
esac

cleanup_on_failure() {
  local status=$?
  (( status != 0 )) || return
  echo "Clone node startup failed; last log lines:"
  tail -n 200 "$log_file" 2>/dev/null || true
  "$SCRIPT_DIR/stop-local-clone.sh" || true
}
trap cleanup_on_failure EXIT

rpc() {
  local method="$1"
  curl -fsS -H "Content-Type: application/json" \
    -d "{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"$method\",\"params\":[]}" \
    http://127.0.0.1:9944
}

if [[ "$mode" == verify ]]; then
  ready=false
  for ((attempt = 1; attempt <= 5; attempt++)); do
    if rpc system_health > /dev/null 2>&1; then
      ready=true
      break
    fi
    sleep 0.2
  done
  [[ "$ready" == true ]] || exit 1
  echo "Pre-booted clone node is healthy."
  trap - EXIT
  exit 0
fi

ready=false
for ((attempt = 1; attempt <= ready_attempts; attempt++)); do
  if rpc system_health > /dev/null 2>&1; then
    ready=true
    break
  fi
  kill -0 "$node_pid" 2>/dev/null || break
  sleep 0.2
done
[[ "$ready" == true ]] || exit 1

if [[ "$mode" != accelerated ]]; then
  echo "Clone node is healthy."
  trap - EXIT
  exit 0
fi

height() {
  local hex
  hex=$(rpc chain_getHeader | jq -er '.result.number')
  echo $((16#${hex#0x}))
}

first=$(height)
deadline=$(($(date +%s) + advance_timeout_seconds))
while (( $(date +%s) < deadline )); do
  current=$(height)
  if (( current >= first + 20 )); then
    echo "Clone advanced from block $first to $current."
    trap - EXIT
    exit 0
  fi
  sleep 0.2
done

exit 1
