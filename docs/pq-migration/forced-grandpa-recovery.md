---
title: "Warp sync after forced GRANDPA recovery"
description: "Create and distribute a trusted checkpoint signed by the recovered GRANDPA voter set."
---

# Warp sync after forced GRANDPA recovery

## Before the first PQ rotation

Upgrade the validators that will continue authoring and voting before the first mixed handoff. A v498 node can miss the tagged GRANDPA digest and stop following the chain. On upgrade the client rechecks locally stored unfinalized headers and requests the handoff justification from peers.

Register each replacement Aura and GRANDPA key pair using `AdminUtils::register_slh_authority`. Submit `swap_authorities` and `schedule_grandpa_change` together in a Root `Utility::batch_all`, in that order, with the complete desired rosters, original voting weights, `in_blocks = 0` and `forced = None`. Retain every unaffected authority. The change block is authored and finalized by the previous set. Subsequent slots and rounds use the replacement rosters. Before rotating another batch, verify the new set ID, authorship and advancing finalized head. Size batches against voting weight. If unavailable voters hold one third or more of total weight, finality can stop.

Have each validator generate its consensus keys using the local unsafe `author_generatePqConsensusKeys` RPC. Check the tagged Aura and GRANDPA public keys individually with `author_hasKey` using `aura` and `gran`, verify the proofs of possession against the staged roster, and confirm readiness with each operator. The generic `author_rotateKeys` session API cannot provision these keys. When using the separately scheduled full-roster activation, choose an Aura slot far enough ahead to confirm the roster and include a cancellation transaction. The runtime minimum of two slots leaves one intervening slot, which can be missed. Cancellation closes when Aura activates. Restoring block production after the entire authoring set becomes unavailable requires coordination outside the chain.

The binary-upgrade regression uses an isolated, single-validator development genesis. Set `V498_NODE_BINARY` and `UPGRADED_NODE_BINARY` to the respective executable paths and run `pytest sdk/python/tests/e2e/test_validator_late_upgrade.py` with the paired Python SDK installed. It starts a v498 observer before the change, confirms it imported the handoff header, then replaces its binary and checks that the same database and peer identity reach post-rotation finality.

## Trust for fresh nodes

Full sync from genesis and warp sync without an authenticated checkpoint both rely on the classical genesis authorities. To bootstrap from a post-quantum trust root, distribute an independently authenticated chain spec with a finalized PQ checkpoint and use warp sync. Verify the genesis hash, finalized block hash, signing set ID and weighted PQ roster through the release channel. A full replay from genesis needs an independent comparison against the authenticated checkpoint.

## Forced recovery

A forced GRANDPA rotation can resume finality without a handoff signature from the previous voters. Fresh warp-sync nodes need a trusted checkpoint after that break. Operators can generate the checkpoint from an existing, independently trusted node that followed the recovery.

1. Wait for the recovered voters to finalize an ordinary block that carries a stored GRANDPA justification. Choose a block after the forced change; a pruned node must export before any later rotation, while an archive node retaining state at that block can also export after a subsequent rotation. A node retains periodic justifications, and `chain_getBlock` exposes them under `justifications`. The GRANDPA engine ID is `0x46524e4b`.
2. Start the trusted node with `--enable-warp-sync-checkpoint-rpc`. Call `grandpa_genRecoveryWarpSyncCheckpoint` with the finalized block hash as its sole parameter. The exporter checks the canonical header, the target of the justification, and the quorum signatures using the node's actual GRANDPA set ID.
3. Compare the genesis hash, finalized block hash, signing set ID and full weighted voter roster with independent trusted recovery records. Possession of a quorum signature only establishes that the supplied voters signed the block. The chain-spec publisher establishes which voters are authorized for the recovery.
4. Copy the response's `grandpaWarpSyncCheckpoint` object into the chain spec distributed through the existing release channel. Keep the included `finalizedJustification`. Nodes loading the spec verify the signatures again and use that header as the trust point for subsequent warp proofs. Install the spec on serving peers and on fresh clients. Verify that a fresh warp-synced client finalizes past the checkpoint with the same set ID as the recovered network.

The existing `grandpa_genWarpSyncCheckpoint` RPC still exports a normal zero-delay scheduled transition. Its response omits `finalizedJustification` and uses the voters that signed the transition.


A warp target inside the delay of a pending GRANDPA change cannot initialize the new node's voter state from the signing roster alone. Use a finalized target after enactment. The historical rolling-restart and clone results at Subtensor `26126564a`, and the runtime artifact built at `712022090`, cover those revisions only. Record both repository revisions, the binary and Wasm hashes, and the observed finality across the rotation when qualifying a new release.
