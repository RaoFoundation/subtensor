---
title: "Warp sync after forced GRANDPA recovery"
description: "Create and distribute a trusted checkpoint signed by the recovered GRANDPA voter set."
---

# Warp sync after forced GRANDPA recovery

A forced GRANDPA rotation can resume finality without a handoff signature from the previous voters. Fresh warp-sync nodes need a trusted checkpoint after that break. Operators can generate the checkpoint from an existing, independently trusted node that followed the recovery.

1. Wait for the recovered voters to finalize an ordinary block that carries a stored GRANDPA justification. Choose a block after the forced change and before any later rotation. A node retains periodic justifications, and `chain_getBlock` exposes them under `justifications`. The GRANDPA engine ID is `0x46524e4b`.
2. Start the trusted node with `--enable-warp-sync-checkpoint-rpc`. Call `grandpa_genRecoveryWarpSyncCheckpoint` with the finalized block hash as its sole parameter. The exporter checks the canonical header, the target of the justification, and the quorum signatures using the node's actual GRANDPA set ID.
3. Compare the genesis hash, finalized block hash, signing set ID and full weighted voter roster with independent trusted recovery records. Possession of a quorum signature only establishes that the supplied voters signed the block. The chain-spec publisher establishes which voters are authorized for the recovery.
4. Copy the response's `grandpaWarpSyncCheckpoint` object into the chain spec distributed through the existing release channel. Keep the included `finalizedJustification`. Nodes loading the spec verify the signatures again and use that header as the trust point for subsequent warp proofs. Install the spec on serving peers and on fresh clients. Verify that a fresh warp-synced client finalizes past the checkpoint with the same set ID as the recovered network.

The existing `grandpa_genWarpSyncCheckpoint` RPC still exports a normal zero-delay scheduled transition. Its response omits `finalizedJustification` and uses the voters that signed the transition.
