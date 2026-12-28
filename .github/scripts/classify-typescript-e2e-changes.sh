#!/usr/bin/env bash
set -euo pipefail

# Reads the changed paths, one per line, from stdin. PULL_FILES may name a file
# with GitHub's pull-files response, which narrows down the two files that hold
# the block time among much else.
usage() {
  echo "usage: $0 [--all] OUTPUT_FILE" >&2
  exit 2
}

all=false
if [[ "${1:-}" == "--all" ]]; then
  all=true
  shift
fi
[[ $# -eq 1 ]] || usage
output_file=$1

evm=false
staking=false
coldkey_swap=false
dev=false
subnets=false
shield=false
topology_audit=false
plain_release=false
# Run the Shield suite on the production runtime with its 12 s blocks instead of
# the same runtime with 2 s blocks. The reason is the last path that asks for it.
shield_12s=false
shield_12s_reason=""

enable_all() {
  evm=true
  staking=true
  coldkey_swap=true
  dev=true
  subnets=true
  shield=true
}

# Whether the changed hunks of FILE, including their context, concern Shield or
# block timing. True when GitHub sent no hunks, as it does for very large diffs.
touches_block_timing() {
  local hunks
  hunks=$(jq -r --arg file "$1" '.[] | select(.filename == $file) | .patch // empty' "${PULL_FILES:-/dev/null}") || return 0
  [[ -z "$hunks" ]] || grep -Eiq 'shield|aura|babe|grandpa|slot|MILLISECS_PER_BLOCK' <<< "$hunks"
}

if [[ "$all" == true ]]; then
  enable_all
  plain_release=true
  shield_12s=true
else
  while IFS= read -r path; do
    [[ -n "$path" ]] || continue
    case "$path" in
      # Moonwall submits through the shared native TypeScript SDK. Run both
      # plain and metadata-hash release lanes so SDK changes cannot regress
      # non-metadata-hash local nodes.
      sdk/bittensor-ts/*|sdk/bittensor-core/*|sdk/bittensor-core-wasm/*)
        enable_all
        plain_release=true
        ;;

      # These surfaces cannot alter the node binaries or TypeScript harness.
      # Keep them explicit so the default below remains fail-closed.
      *.md|LICENSE|docs/*|website/*|sdk/*|eco-tests/*|ink-contract/*|clones/*|.maintain/*|.vscode/*|.agents/*|.claude/*)
        ;;

      # Tests that only change one suite do not need unrelated networks.
      ts-tests/suites/zombienet_evm/*)
        evm=true
        ;;
      ts-tests/suites/zombienet_staking/*)
        staking=true
        ;;
      ts-tests/suites/zombienet_coldkey_swap/*)
        coldkey_swap=true
        ;;
      ts-tests/suites/zombienet_subnets/*)
        subnets=true
        ;;
      ts-tests/suites/zombienet_shield/*)
        shield=true
        plain_release=true
        ;;
      ts-tests/suites/dev/*)
        dev=true
        plain_release=true
        ;;

      # Shard topology is proposed as data and expanded by a trusted generic
      # builder. When that contract changes, run the canonical unsharded
      # environments as an equivalence audit in addition to the fast shards.
      ts-tests/e2e-shards.json|ts-tests/e2e-suite-ownership.json|ts-tests/moonwall.config.json|ts-tests/configs/zombie_single_node.json|ts-tests/configs/zombie_extended.json|ts-tests/scripts/e2e-shard-plan.mjs|ts-tests/scripts/test-e2e-shard-plan.mjs|ts-tests/scripts/validate-e2e-config.mjs|.github/workflows/bittensor-ts-e2e.yml|.github/actions/run-typescript-e2e/*|.github/scripts/classify-typescript-e2e-changes.sh|.github/scripts/test-classify-typescript-e2e-changes.sh)
        enable_all
        topology_audit=true
        plain_release=true
        ;;

      # Shared TypeScript harness/util changes exercise both plain and
      # metadata-hash release lanes.
      ts-tests/*)
        enable_all
        plain_release=true
        ;;

      # Rust unit-test-only edits cannot change the node exercised by E2E.
      pallets/*/src/tests/*|pallets/*/src/tests.rs|pallets/*/src/mock.rs|chain-extensions/src/tests.rs|chain-extensions/src/mock.rs|precompiles/src/mock.rs|node/tests/*|runtime/tests/*|support/*/tests/*|support/procedural-fork/src/pallet/parse/tests/*)
        ;;

      # Fresh-genesis E2E networks never execute on-runtime-upgrade hooks.
      # Migration changes are covered by the cached try-runtime replays and
      # the sudo-upgraded mainnet clone instead.
      pallets/subtensor/src/migrations/*)
        ;;

      # These isolated production areas have tightly owned E2E coverage.
      precompiles/*)
        evm=true
        ;;
      pallets/shield/*|pallets/limit-orders/*)
        shield=true
        dev=true
        ;;

      # Shared chain/runtime inputs can affect any suite. Unknown paths inside
      # an E2E-relevant tree deliberately fall back to the complete matrix
      # rather than guessing. On PRs, the metadata-hash release lane already
      # covers Shield and dev identically to plain; plain release reruns stay
      # on pushes and SDK/harness PRs.
      common/*|node/*|pallets/*|primitives/*|runtime/*|support/*|chain-extensions/*|src/*|vendor/*|Cargo.toml|Cargo.lock|build.rs|rust-toolchain.toml|.github/actions/rust-setup/*|.github/actions/sccache-setup/*|.github/scripts/rust-setup-preflight.sh|.github/scripts/install-rust-toolchain.sh|.github/scripts/sccache-configure.sh|.github/scripts/sccache-config.py|.github/scripts/rustc-cache-wrapper/*|.github/scripts/sccache-report.sh|.github/scripts/extract-pull-file-paths.sh)
        enable_all
        ;;

      # Unknown files may be future build inputs. Full coverage is cheaper
      # than silently teaching a required check to pass without exercising
      # them; known-safe surfaces belong in the explicit exemption above.
      *)
        enable_all
        plain_release=true
        ;;
    esac

    # What makes a pull request run the Shield suite at 12 s. Everything else is
    # checked at 2 s, and at 12 s after the merge.
    case "$path" in
      # Prose and Rust tests that mention Shield do not reach the suite.
      *.md|docs/*|website/*|*/tests/*|*/tests.rs|*/mock.rs)
        ;;
      # Shield in the pallet, the node, the SDK, and the suite with its helpers,
      # finality waits and network.
      *shield*|*mlkem*|runtime/src/check_mortality.rs|ts-tests/utils/transactions.ts|ts-tests/configs/zombie_extended.json)
        shield_12s_reason=$path
        ;;
      # Block production and finality in the node.
      node/src/consensus/*|node/src/service.rs|node/src/service/*|node/src/conditional_evm_block_import.rs)
        shield_12s_reason=$path
        ;;
      # The same in the vendored Polkadot SDK: proposer, consensus clients and
      # primitives, consensus pallets.
      vendor/polkadot-sdk/substrate/client/basic-authorship/*|vendor/polkadot-sdk/substrate/*/consensus/*|vendor/polkadot-sdk/substrate/frame/aura/*|vendor/polkadot-sdk/substrate/frame/babe/*|vendor/polkadot-sdk/substrate/frame/grandpa/*|vendor/polkadot-sdk/substrate/frame/timestamp/*)
        shield_12s_reason=$path
        ;;
      # Block time and consensus configuration. Most runtime changes edit these
      # files elsewhere, for example to raise spec_version.
      runtime/src/lib.rs|common/src/lib.rs)
        ! touches_block_timing "$path" || shield_12s_reason=$path
        ;;
    esac
  done
  [[ -z "$shield_12s_reason" ]] || shield_12s=true
fi

e2e=false
if [[ "$evm" == true || "$staking" == true || "$coldkey_swap" == true ||
      "$dev" == true || "$subnets" == true || "$shield" == true ]]; then
  e2e=true
fi

{
  echo "e2e=$e2e"
  echo "evm=$evm"
  echo "staking=$staking"
  echo "coldkey_swap=$coldkey_swap"
  echo "dev=$dev"
  echo "subnets=$subnets"
  echo "shield=$shield"
  echo "topology_audit=$topology_audit"
  echo "plain_release=$plain_release"
  echo "shield_12s=$shield_12s"
  echo "shield_12s_reason=$shield_12s_reason"
} >> "$output_file"
