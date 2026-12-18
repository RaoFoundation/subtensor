---
title: "Native Proof-of-Personhood Attestations"
description: "Open on-chain proof-of-personhood attestation primitive, read-only EVM precompile, and batched SDK reads."
---

# Native Proof-of-Personhood Attestations

Status: Draft

## Summary

This proposal adds an open proof-of-personhood primitive to Subtensor:

1. `pallet-personhood` (runtime index `37`): one storage map (`Attestations[attester, coldkey]`) and three extrinsics (`attest`, `revoke`, `unlink`). Any account can attest that a coldkey belongs to a non-zero 32-byte `person_id`, with an optional expiry block and a refundable `0.001 TAO` storage hold.
2. Read-only EVM precompile `IPersonhood` (index `2070`, `0x0000000000000000000000000000000000000816`): exposes `getAttestation(attester, coldkey)` so smart contracts can read humanhood in the same transaction. Contract-origin writes use the existing `Dispatch` precompile (`0x06`).
3. Python SDK batch read (`subnet_personhood`): composes existing block-pinned `query_batch` (`state_queryStorageAt`) over `metagraph.coldkeys` in one RPC call, requiring no new runtime API.

V1 leaves `pallet-subtensor` registration, UID pruning, `swap_coldkey`, `swap_hotkey`, and dissolution unchanged. Subnets enforce uniqueness through validator weights (`set_weights`); optional on-chain registration gating, if needed later, belongs in a follow-up proposal.

```mermaid
flowchart LR
    Attester["Attester"] -->|attest / revoke| Pallet["pallet-personhood"]
    ZK["EVM ZK contract"] -->|"Dispatch (0x06)"| Pallet
    Coldkey["Coldkey"] -->|unlink| Pallet
    Pallet -->|query_batch| Validators["Validators & SDK"]
    Pallet -->|IPersonhood| Contracts["EVM contracts"]
```

## Motivation

Mechanism builders need to count unique humans for dataset collection, outreach measurement, sybil-resistant mining, and governance weighting.

An isolated EVM contract forces every validator to run EVM RPC wiring, ABI decoding, and per-UID `eth_call`s each tempo, fragments schemas across providers, and gives Substrate tools (`btcli`, Python SDK, multisigs, proxies) no shared interface.

Uniqueness across enrolled humans relies on either an off-chain registry (Yanez / SN54) or a ZK verification circuit (World ID, ZKPassport, Humanity Protocol). All of them reduce to one 32-byte identifier per unique human (`person_id` pseudonym or scoped `nullifierHash`) plus optional expiry. Keeping attesters permissionless lets Yanez operate on day 1 with no sudo allowlist, lets live subnet emissions red-team sybil resistance, and lets ZK-verifier contracts write to the exact same table with no runtime upgrade.

| Provider | Uniqueness source | `person_id` (`[u8; 32]`) | Write path |
| --- | --- | --- | --- |
| Yanez (SN54) | YID biometric + registry | Stable pseudonym per `yid` | Signed `attest` |
| World ID | Orb Merkle ZK proof | Scoped `nullifierHash` | Adapted verifier contract (BN254 add at `0x09`) via `Dispatch` (`0x06`) |
| ZKPassport | NFC passport ZK proof | Scoped nullifier (+ passport expiry) | Adapted verifier contract (BN254 add at `0x09`) via `Dispatch` (`0x06`) |
| Humanity Protocol | Palm biometric + registry | Unique human ID hash | Signed `attest` or contract via `0x06` |

## 1. On-Chain Design (`pallet-personhood`)

### Data model and deposit

```rust
pub type PersonId = [u8; 32];

pub struct Attestation {
    pub person_id: PersonId,
    /// Inclusive expiry block (`now <= expires_at`). `None` means no expiry.
    pub expires_at: Option<u64>,
    /// Refundable hold placed on `attester` when this row was created.
    pub deposit: TaoBalance,
}
```

Storage is a single `StorageDoubleMap` keyed by `(attester: AccountId, coldkey: AccountId) -> Option<Attestation>` (`Blake2_128Concat` on both keys for per-attester enumeration).

Each new row places a direct refundable hold of `AttestationDeposit = 1_000_000 rao (0.001 TAO)` on `attester` (`HoldReason::Attestation`), released with exact precision on `revoke` or `unlink`. Storing `deposit` on the row keeps refunds exact if a future runtime upgrade changes the constant. At `0.001 TAO` per row, 10,000 attested coldkeys hold `10 TAO` (refundable), while 1 GB of state spam (~5M rows) requires `5,000 TAO` held plus transaction fees.

### Extrinsics

| Index | Call | Origin | Behavior |
| --- | --- | --- | --- |
| `0` | `attest(coldkey, person_id, expires_at)` | Signed (`attester`) | Rejects `person_id == [0; 32]` (`InvalidPersonId`) and `expires_at == Some(e)` with `e <= now` (`InvalidExpiry`). On insert, holds `AttestationDeposit` on `attester` and writes the row. On update, keeps the existing `deposit` (no balance change) and overwrites `person_id` and `expires_at`. |
| `1` | `revoke(coldkey)` | Signed (`attester`) | Removes `Attestations[attester, coldkey]` (`AttestationNotFound` if absent) and releases `deposit` to `attester`. |
| `2` | `unlink(attester)` | Signed (`coldkey`) | Removes `Attestations[attester, coldkey]` (`AttestationNotFound` if absent) and releases `deposit` to `attester` (never to `coldkey`). |

Using `attester` as the origin of `attest` requires no signature verification inside the pallet, works for every coldkey type (sr25519, ed25519, ecdsa, multisig, proxy, hashed accounts, and ML-DSA-65), allows gasless onboarding for 0-TAO coldkeys, and lets EVM contracts attest in one call via `Dispatch` (`0x06`).

### Events

- `Attested { attester, coldkey, person_id, expires_at }`
- `Revoked { attester, coldkey, person_id }`
- `Unlinked { attester, coldkey, person_id }`

### Authority, proxy policy, and weights

- Calls are classified in an inventory-only `PersonhoodCalls` group (callable directly, via `Any` proxy, or via multisig; excluded from existing restricted proxies and from classical `EcFrozen` execution). If dedicated hot-key delegation is added later, a narrow `ProxyType::Personhood` must allow only `attest` and `revoke` (never `unlink`, which would let an attester operator remove attestations issued to the principal by other providers).
- Each call performs `O(1)` storage reads and writes (insert and removal touch `Attestations`, `System::Account`, and `Balances::Holds`; in-place updates skip balance writes). Final weights come from pallet benchmarks.

## 2. EVM Read Precompile (`IPersonhood`)

Address: `0x0000000000000000000000000000000000000816` (index `2070`, `PrecompileEnum::Personhood`).

```solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

interface IPersonhood {
    /// `valid` is true iff a row exists and is not expired at the current block.
    /// `personId == bytes32(0)` indicates no row exists; `expiresAt == 0` indicates no expiry.
    function getAttestation(bytes32 attester, bytes32 coldkey) external view returns (
        bool valid,
        bytes32 personId,
        uint64 expiresAt
    );
}
```

The precompile stays read-only because selectors are permanent and EVM contract writes already work through `Dispatch` (`0x06`).

## 3. Provider and Validator Semantics

1. **Attester-scoped uniqueness:** Within an attester's namespace, each distinct human maps to one non-zero `person_id`, shared across all coldkeys attested for that human. Distinct verification standards (e.g. phone vs. hardware biometric) use separate attester accounts.
2. **Privacy:** `person_id` publicly links all coldkeys attested to the same human under one attester; users isolate unrelated funds on unattested coldkeys. Attesters should not publish raw or unkeyed-hash cross-app IDs (use a keyed MAC or random Bittensor-scoped ID).
3. **Coldkey control and swaps:** Before calling `attest`, an attester must verify the user controls `coldkey` (via signature or EVM caller check). Attestations do not move on `swap_coldkey`; users re-attest the new coldkey and may `unlink` (or ask the attester to `revoke`) the old one. If an attester itself executes `swap_coldkey`, existing attestations and their refundable holds remain on the original attester account.
4. **Validator weight setting:** Validators read `Attestations` for all distinct `metagraph.coldkeys` in one block-pinned `query_batch` call, pin their trusted attester(s), and deduplicate emissions by `person_id`. Subnets filtering miners by personhood must handle the case where fewer than `min_allowed_weights` attested miners exist so weight normalization does not pad non-zero weights onto unattested UIDs.
5. **Live presence / step-up approvals:** Out of scope for V1 storage. Providers with biometric step-up flows (such as Yanez YID's 3-tier BLS keys, Pulse receipts, and BioWallet/Gate over EIP-2537 `0x0b`..`0x11`) keep those protocols at the application or EVM layer.
