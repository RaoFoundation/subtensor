#!/usr/bin/env bash
# Shared settings of the local rails rig. Everything here is local: two chains on this
# machine, the transport between them, and well-known development keys that hold nothing.
#
# The rig is:
#   - a subtensor localnet built from this tree (fast runtime), the hub: three validator
#     nodes;
#   - an anvil chain that plays Base, the spoke;
#   - Hyperlane core contracts on both, and the agents that carry messages between them:
#     one bridge signer for each of the hub's validator nodes, and one relayer;
#   - the rails contracts: the gateway on the hub, the vault and the portal on the spoke.

RAILS_SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" &>/dev/null && pwd)"
RAILS_REPO="$(cd "$RAILS_SCRIPT_DIR/../.." &>/dev/null && pwd)"
RAILS_STATE="${RAILS_STATE:-$RAILS_REPO/.rails}"
RAILS_LOGS="$RAILS_STATE/logs"
RAILS_REGISTRY="$RAILS_STATE/registry"
RAILS_AGENTS="$RAILS_STATE/agents"
RAILS_MANIFEST="$RAILS_STATE/manifest.json"
RAILS_CONTRACTS="$RAILS_REPO/contracts/evm"

# The hub: the subtensor localnet. Its EVM chain id is set by `btcli evm setup-localnet`.
HUB_NAME="btlocal"
HUB_CHAIN_ID=945
# The transport's domain id. Not the chain id: Hyperlane already knows other chains by the
# small numbers a localnet uses.
HUB_DOMAIN=10945
HUB_WS="ws://127.0.0.1:9944"
HUB_RPC="http://127.0.0.1:9944"

# The spoke: anvil playing Base. Its chain id is not Base's 8453, so that a wallet which
# knows Base does not mistake one for the other. The transport's domain is Base's.
SPOKE_NAME="baselocal"
SPOKE_CHAIN_ID=84530
SPOKE_DOMAIN=8453
SPOKE_PORT=8545
SPOKE_RPC="http://127.0.0.1:$SPOKE_PORT"
# The bridge id the hub knows the spoke's portal by.
SPOKE_BRIDGE=8453

# When a signer attests a block.
# - On the spoke: when this many blocks are on top of it. Base's sequencer confirms a
#   block at once, and the buffer covers a reorganisation of the sequencer's chain. The
#   signers do not wait for Ethereum to finalize the block. Set SPOKE_REORG_PERIOD to
#   change the buffer: fewer blocks make the rig faster.
# - On the hub: when GRANDPA has finalized it.
SPOKE_REORG_PERIOD="${SPOKE_REORG_PERIOD:-10}"
HUB_REORG_PERIOD="finalized"

# The transport's agents run in containers and reach the chains on the host. On Linux they
# share the host's network. Elsewhere (Docker Desktop) they go through host.docker.internal.
if [[ "$(uname -s)" == "Linux" ]]; then
    AGENT_NETWORK=(--network host)
    HUB_RPC_DOCKER="$HUB_RPC"
    SPOKE_RPC_DOCKER="$SPOKE_RPC"
else
    AGENT_NETWORK=(--add-host host.docker.internal:host-gateway)
    HUB_RPC_DOCKER="http://host.docker.internal:9944"
    SPOKE_RPC_DOCKER="http://host.docker.internal:$SPOKE_PORT"
fi

# Anvil's development accounts. Public keys of no value: never use them elsewhere.
DEPLOYER_KEY="0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
DEPLOYER="0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
# The bridge signers: one for each validator node of the hub, as in production. Signer n
# is the sidecar of node n: it reads the hub from that node's own RPC. A message passes
# with the signatures of more than two thirds of them: here all three. The security
# module in hyperlane/core-config.yaml names the same three addresses.
SIGNER_KEYS=(
    "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d"
    "0x4bbbf85ce3377467afe5d46f804f221813b2bb87f24d81f60f1fcdbf7cbf4356"
    "0xdbda1821b80551c9d65939329250298aa3472ba22feea921c0cf5d620ea67b97"
)
SIGNERS=(
    "0x70997970C51812dc3A010C7d01b50e0d17dc79C8"
    "0x14dC79964da2C08b23698B3D3cc7Ca32193d9955"
    "0x23618e81E3f5cdF7f54C3d65f7FBc0aBf5B21E8f"
)
# The RPC of each validator node of the localnet (scripts/localnet.sh).
SIGNER_HUB_RPCS=("http://127.0.0.1:9944" "http://127.0.0.1:9945" "http://127.0.0.1:9946")
SIGNER_ADDRESSES="$(IFS=,; echo "${SIGNERS[*]}")"
RELAYER_KEY="0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a"
RELAYER="0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC"
# The multisig and the guardian of the rig: plain accounts, so the e2e can act as both.
MULTISIG_KEY="0x7c852118294e51e653712a81e05800f419141751be58f605c371e15141b007a6"
MULTISIG="0x90F79bf6EB2c4f870365E785982E1f101E93b906"
GUARDIAN_KEY="0x47e179ec197488593b187f80a00eb0da91f1b9d0b13f8733639f19c30a34926a"
GUARDIAN="0x15d34AAf54267DB7D7c367839AAf71A00a2C6A65"
# The keeper: it asks the gateway to send what waits in the hub's outbox.
KEEPER_KEY="0x92db14e403b83dfe3df233f83dfa3a0d7096f21ca9b0d6d6b8d88b2b4ec1564e"
KEEPER="0x976EA74026E726554dB657fA54763abd0C3a0aa9"
# The person who uses the rails in the e2e, and the swap page's test account.
USER_KEY="0x8b3a350cf5c34c9194ca85829a2df0ec3153be0318b5e2d3348e872092edffba"
USER_ADDRESS="0x9965507D1a55bcC2695C58ba16FB37d819B0A4dc"

# Who pays for the messages: the protocol, on both chains. A payer pays nothing but what
# its order pays with.
# - PORTAL_TRANSPORT_FUND: the coin that the rig pays into the portal at the start, in
#   wei. The portal pays the transport's charge for each order from it.
# - TRANSPORT_FEE: what the rig's transport charges for one message, in rao. It is the
#   protocol fee in hyperlane/core-config.yaml: keep the two the same. On the spoke the
#   same number of wei times 10^9.
# - MESSAGE_RESERVE: what the hub sets aside for one message to the spoke, in rao. The
#   spoke's account on the hub holds this for each queued message, and an exit pays it in.
# - MESSAGE_CEILING: the most the hub pays for one message to the spoke, in rao. Above the
#   reserve it pays from what the spoke's account can spare.
# - MESSAGE_BUDGET: what the rig pays into the spoke's account at the start, in rao.
# - ORDER_SLOTS: the most orders that the spoke's portal can have on their way before an
#   answer arrives. The hub keeps a place in its queue and a reserve for each. Few here,
#   so that the e2e can use them all up.
# - LIMIT_PATIENCE: how many seconds the keeper gives the transport to carry the hub's
#   order limit to the portal before it has the hub send the limit again.
PORTAL_TRANSPORT_FUND=1000000000000000000
TRANSPORT_FEE=1000
MESSAGE_RESERVE=1000000
MESSAGE_CEILING=2000000
MESSAGE_BUDGET=1000000000
ORDER_SLOTS=4
LIMIT_PATIENCE=15

# The portal's hard ceiling, in whole dollars: the most that it lets the hub's limits be.
# Ten times the limits that a chain starts with on the hub. The hub's root widens the
# hub's limits under this ceiling while the pool's first liquidity crosses the bridge,
# and then sets the first limits again: the e2e runs under them.
CEILING_ESCROW=500000
CEILING_MESSAGE=20000
CEILING_CHAIN_HOURLY=50000
CEILING_NETUID_HOURLY=20000
CEILING_BASKET_HOURLY=20000

# Pinned versions of the transport's tooling. The CLI is pinned by the lockfile in
# hyperlane/package-lock.json. The image of the agents is pinned by its digest: a tag can
# be moved to another image, and the agents run with the rig's state mounted. The tag
# only says which release the digest is.
HYPERLANE_AGENT_IMAGE="gcr.io/abacus-labs-dev/hyperlane-agent:agents-v1.4.0@sha256:d7f5453a00e47b5a596910d6628df0babfd945b33862ef8c7c599611c13cbe3b"

# The node that scripts/localnet.sh builds and runs.
NODE_BINARY="$RAILS_REPO/target/fast-runtime/release/node-subtensor"

export PATH="$HOME/.foundry/bin:$HOME/.local/bin:$PATH"
mkdir -p "$RAILS_STATE" "$RAILS_LOGS" "$RAILS_REGISTRY" "$RAILS_AGENTS"

# The rig's Python scripts read these settings from the environment.
export RAILS_STATE RAILS_MANIFEST HUB_WS HUB_RPC HUB_CHAIN_ID HUB_DOMAIN \
    SPOKE_NAME SPOKE_RPC SPOKE_BRIDGE SPOKE_DOMAIN SPOKE_CHAIN_ID SPOKE_REORG_PERIOD \
    DEPLOYER_KEY DEPLOYER SIGNER_ADDRESSES RELAYER MULTISIG_KEY MULTISIG GUARDIAN_KEY GUARDIAN \
    KEEPER_KEY KEEPER USER_KEY USER_ADDRESS PORTAL_TRANSPORT_FUND TRANSPORT_FEE MESSAGE_RESERVE \
    MESSAGE_CEILING MESSAGE_BUDGET ORDER_SLOTS LIMIT_PATIENCE \
    CEILING_ESCROW CEILING_MESSAGE CEILING_CHAIN_HOURLY CEILING_NETUID_HOURLY \
    CEILING_BASKET_HOURLY

# Runs one of the rig's Python scripts in the SDK's environment.
rails_python() { # script [arguments]
    local script="$1"
    shift
    (cd "$RAILS_REPO/sdk/python" && uv run --no-sync python "$RAILS_SCRIPT_DIR/$script" "$@")
}

say() { printf '[rails] %s\n' "$*"; }
die() { printf '[rails] error: %s\n' "$*" >&2; exit 1; }

# Waits until an Ethereum JSON-RPC endpoint answers.
wait_for_rpc() { # url name [tries]
    local url="$1" name="$2" tries="${3:-120}" i
    for ((i = 0; i < tries; i++)); do
        if curl -sf -m 3 -X POST -H 'Content-Type: application/json' \
            --data '{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}' "$url" |
            grep -q result; then
            say "$name answers at $url"
            return 0
        fi
        sleep 1
    done
    die "$name at $url did not answer"
}

rpc_up() { # url
    curl -sf -m 3 -X POST -H 'Content-Type: application/json' \
        --data '{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}' "$1" >/dev/null 2>&1
}
