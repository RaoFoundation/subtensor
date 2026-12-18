#!/usr/bin/env bash
# Runs the transport's agents in containers.
#
# - The bridge signers (Hyperlane validators). Each validator node of the hub has one
#   signer as a sidecar: a separate process, with a key of its own that is not one of the
#   node's session keys. A signer signs what a chain's Mailbox sent, once the block is
#   final enough (env.sh: SPOKE_REORG_PERIOD, HUB_REORG_PERIOD). It runs one process for
#   each chain that it attests: one reads the hub from its own node's RPC, the other
#   reads the spoke.
# - One relayer, which delivers a message to the other chain when enough signers have
#   signed it. It asks no payment for a message: the protocol pays its gas.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

CHECKPOINTS="$RAILS_STATE/checkpoints"

containers() {
    docker ps -a --format '{{.Names}}' | grep -E '^rails-(signer-[0-9]+-|relayer$)' || true
}

stop_all() {
    local container
    for container in $(containers); do
        docker rm -f "$container" >/dev/null 2>&1 || true
    done
}

# What the agents stored belongs to the chains it was made on. New chains at the same
# addresses look like a reorganisation to a signer, and it stops signing.
forget_state() {
    # The containers wrote these files as their own user: remove them the same way.
    docker run --rm -v "$RAILS_STATE:/state" --entrypoint sh "$HYPERLANE_AGENT_IMAGE" \
        -c 'rm -rf /state/checkpoints /state/relayer-db /state/signer-db-*' >/dev/null 2>&1 || true
    rm -rf "$CHECKPOINTS" "$RAILS_STATE"/relayer-db "$RAILS_STATE"/signer-db-* 2>/dev/null || true
}

# The agents' configuration for signer `number`: the hub is the signer's own node.
signer_config() { # number
    local number="$1" config="$RAILS_AGENTS/agent-config.signer-$1.json"
    jq --arg hub "${SIGNER_HUB_RPCS[$number]}" --arg hubName "$HUB_NAME" \
        '.chains[$hubName].rpcUrls = [{http: $hub}]' \
        "$RAILS_AGENTS/agent-config.docker.json" >"$config"
    echo "$config"
}

start_signer() { # number chain metrics-port
    local number="$1" chain="$2" metrics="$3"
    local key="${SIGNER_KEYS[$number]}" name="rails-signer-$1-$2" config
    config="$(signer_config "$number")"
    mkdir -p "$CHECKPOINTS/$chain-$number" "$RAILS_STATE/signer-db-$number-$chain"
    chmod -R a+rwX "$CHECKPOINTS" "$RAILS_STATE/signer-db-$number-$chain"
    # The signers and the relayer mount the checkpoints at the same path: a signer
    # announces where its checkpoints are, and the relayer reads them there.
    docker run -d --name "$name" "${AGENT_NETWORK[@]}" \
        -v "$config:/config/agent-config.json:ro" \
        -v "$CHECKPOINTS:/checkpoints" \
        -v "$RAILS_STATE/signer-db-$number-$chain:/db" \
        -e CONFIG_FILES=/config/agent-config.json \
        "$HYPERLANE_AGENT_IMAGE" ./validator \
        --db /db \
        --metrics-port "$metrics" \
        --originChainName "$chain" \
        --checkpointSyncer.type localStorage \
        --checkpointSyncer.path "/checkpoints/$chain-$number" \
        --validator.key "$key" \
        --chains."$chain".signer.key "$key" >/dev/null
    say "started signer $number for $chain"
}

start_relayer() {
    mkdir -p "$RAILS_STATE/relayer-db"
    chmod -R a+rwX "$RAILS_STATE/relayer-db" "$CHECKPOINTS"
    # No payment is asked on the chain that a message leaves: the protocol runs this
    # relayer and funds its accounts on both chains.
    docker run -d --name rails-relayer "${AGENT_NETWORK[@]}" \
        -v "$RAILS_AGENTS/agent-config.docker.json:/config/agent-config.json:ro" \
        -v "$CHECKPOINTS:/checkpoints:ro" \
        -v "$RAILS_STATE/relayer-db:/db" \
        -e CONFIG_FILES=/config/agent-config.json \
        "$HYPERLANE_AGENT_IMAGE" ./relayer \
        --db /db \
        --metrics-port 9190 \
        --relayChains "$HUB_NAME,$SPOKE_NAME" \
        --allowLocalCheckpointSyncers true \
        --defaultSigner.key "$RELAYER_KEY" \
        --gasPaymentEnforcement '[{"type": "none"}]' >/dev/null
    say "started the relayer"
}

case "${1:-start}" in
    start)
        stop_all
        [[ "${2:-}" != "--fresh" ]] || forget_state
        # Each agent serves its metrics on its own port: on Linux they share the host's.
        for number in "${!SIGNER_KEYS[@]}"; do
            start_signer "$number" "$HUB_NAME" "$((9191 + 2 * number))"
            start_signer "$number" "$SPOKE_NAME" "$((9192 + 2 * number))"
        done
        start_relayer
        ;;
    stop)
        stop_all
        say "stopped the agents"
        ;;
    logs)
        for container in $(containers); do
            printf '===== %s =====\n' "$container"
            docker logs --tail "${2:-20}" "$container" 2>&1 || true
        done
        ;;
    *)
        die "usage: agents.sh start [--fresh] | stop | logs [lines]"
        ;;
esac
