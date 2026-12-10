---
title: Algorithm-tagged commitments and rolling P-384 authorization
description: Protocol for rolling P-384 and committed ML-DSA account authorization in the local PQ migration prototype.
---

# Algorithm-tagged commitments and rolling P-384 authorization

This document describes the local `pq-rolling-commitment` prototype. It is not a deployment approval, a measured-weight certification, or a request to enable this behavior on a public network.

## Commitments

A commitment is `KeyCommitment { alg: KeyAlg, hash: H256 }`, with

```text
hash = Blake2_256("bittensor/pq-keys/commitment/v1" || alg_byte || public_key_bytes)
```

The algorithm byte is the stable SCALE variant index:

| Index | Algorithm | Status |
| ---: | --- | --- |
| 0 | `P384Rolling` | Compressed SEC1 key, 49 bytes |
| 1 | `MlDsa65` | Existing ML-DSA-65 public key, 1,952 bytes |
| 2 | `SlhDsaShake128s` | Reserved for direct bindings |
| 3 | `MlDsa44` | Reserved for direct bindings (`bind_with_ec_signature`, `bind_sudo_pq_key`) |

The unsigned proof migration calls (`migrate_with_proof`, `migrate_with_seed_proof`, `migrate_h160_with_proof`) are active only when `EcFrozen` is enabled and migrate accounts in place on their permanent address to `HashedAccounts` V1 rotating Sr25519 or Ed25519 wallets (using journal target bytes 3 and 4). The commitment migration calls (`migrate_with_commitment`, `migrate_with_seed_commitment`, `migrate_h160_with_commitment`) remain available for algorithm-tagged commitments (`P384Rolling` and `MlDsa65`). The host proof establishes the classical account owner's authorization and genesis binding. **It does not prove possession of the committed PQ secret or that the key was derived from recovery material.** The EC or zk account-owner authorization is the intentional authorization boundary for a new commitment; requiring a second commitment-possession proof would duplicate the same key's authorization rather than add an independent recovery guarantee.

## ML-DSA reveal

A committed ML-DSA account has no `PqKeyOf` entry until its first successful authorization check. Wire signature variant 5 carries the account signer, a length-bounded 1,952-byte public key, and a length-bounded 3,309-byte signature. The public key must match the commitment. The signature uses the same context and complete `(call, transaction extensions, implicit)` payload as variant 3, without hash-shortening payloads over 256 bytes.

A valid first-use reveal creates the ordinary ML-DSA binding before inner dispatch. Later transactions use existing signature variant 3. The reveal persists even if the inner call fails; this is a state transition of the authenticated signature, not a revocable effect of the call.

## Rolling P-384

A rolling account remains a commitment throughout its life. Signature variant 4 contains:

- the current compressed SEC1 public key (49 bytes),
- a deterministic RFC6979 P-384 ECDSA signature encoded as low-S `r || s` (96 bytes), and
- the algorithm-tagged commitment to the next public key (32 bytes).

For all migrated-account transaction variants, `full_transaction_payload` is the literal bytes `bittensor/pq-keys/account-tx/v2`, the permanent 32-byte native AccountId, and the SCALE-encoded call, signed extensions and implicit data, in order. Unsubmitted signatures from the previous format must be signed again.

The signature message is `SHA-384("bittensor/p384-rolling/v1/transaction" || full_transaction_payload || next_commitment_hash)`. The complete transaction payload is signed directly, including the next commitment, genesis, nonce, mortality, and other ordinary extension implicit data. `next == current_commitment_hash`, an old key, or a key that does not match the stored commitment fails.

The runtime verifies the signature and advances the stored commitment before inner dispatch (inside the outer validity transaction so a validity-rejected extrinsic rolls back without mutating the commitment, while a valid extrinsic whose inner call fails still commits the rotation). Retrying after failed dispatch requires the next index and a new nonce. The pool tag is constructed by `ValidTransaction::with_tag_prefix("PqKeys:P384Rolling")`; both the prefix and the byte-vector tag are SCALE encoded by that builder. Rolling transactions provide the **current** commitment tag `(b"p384-current", account, current)` being consumed, so at most one rolling transaction per commitment can sit in the mempool at a time. Wait for inclusion before submitting the successor rolling transaction, or transition to `MlDsa65` via additive signature variant 7 (`P384RollingTransition`, signing `"bittensor/p384-rolling/v1/transition" || payload || [next_alg] || next_hash`) if mempool pipelining is needed.

The generic seed derivation is deterministic and recoverable. Wallets search indices `0..scan_limit`, with a default limit of 100,000 (configurable via `BT_PQ_ROLLING_SCAN_LIMIT` or the `max_scan` parameter). An account rotated beyond that bound needs a larger scan bound or restored wallet state; an unbounded scan is not implicit.

## Mirrors and freeze

Native and H160 commitment maps use the same transition logic. H160 commitments also maintain their native mirrors and reverse lookup. Committed P-384 and ML-DSA accounts reject classical authorization before the EC freeze. Non-ECC PQ authorization modes remain usable during the freeze, while P-384 rolling accounts are frozen until upgraded via a ZK proof or root governance recovery (`PqKeys.governance_recover` / `btcli wallet recover-pq`) to ML-DSA-65 or SLH-DSA-SHAKE-128s. Unbound accounts are unaffected except for the normal freeze rules.

## Compatibility and weights

Existing calls, signature variants 0–3, storage, errors, and binding behavior keep their numbering. The new unsigned/signed calls and errors are appended. The `spec_version` is unchanged in this branch pending the separately supplied pq-full integration SHA.

Targeted benchmark definitions are present. Any provisional weight aliases or constants are **not reference measurements** and must not be presented as deployment-safe weights. CI/reference hardware must provide measured values and block-fit validation.

## Recovery material and finality

New in-place V1 migrations derive a rotating master from the source recovery material, the preserved AccountId, the chain genesis hash and the destination algorithm. Back up the original recovery material and record all three public parameters. Previously migrated wallets retain their original derivation. Online recovery checks the finalized descriptor before restoring a legacy keyfile. Anyone who obtains the original secret can derive these keys. The migration proof authorizes a destination commitment and provides no protection against theft of that secret.

Receive payments to a migrated wallet at its preserved SS58 address. A descriptor-only address identifies a different account. Submit one rotating transaction at a time and wait for finality. An included dispatch failure can still consume the generation. After a timeout or reorg, check the finalized nonce, generation, commitment and account balance. If the original generation is still current, prefer rebroadcasting the identical signed transaction while its era is valid. A broadcast already revealed that generation's public key, even if the transaction never finalized.
