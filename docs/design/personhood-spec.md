---
title: "Native Proof-of-Personhood Attestations"
description: "Open on-chain proof-of-personhood attestation primitive, read-only EVM precompile, and batched SDK reads."
---

# Native Proof-of-Personhood Attestations

Status: Draft

## Summary

This proposal adds an open proof-of-personhood primitive to Subtensor:

1. `pallet-personhood` (runtime index `37`): one storage map (`Attestations[attester, coldkey]`) and three extrinsics (`attest`, `revoke`, `unlink`). Any account can attest that a coldkey belongs to a non-zero 32-byte `person_id`, with an optional expiry block and a refundable `0.001 TAO` storage hold. Proposed, not in the pallet yet: an optional delay on `unlink`.
2. Read-only EVM precompile `IPersonhood` (index `2070`, `0x0000000000000000000000000000000000000816`): exposes `getAttestation(attester, coldkey)` so smart contracts can read humanhood in the same transaction. Contract-origin writes use the existing `Dispatch` precompile (`0x06`).
3. Python SDK batch read (`subnet_personhood`): composes existing block-pinned `query_batch` (`state_queryStorageAt`) over `metagraph.coldkeys` in one RPC call, requiring no new runtime API.
4. Contract providers: a provider that already keeps its links in a contract on Bittensor writes no rows. The contract exposes `personOf(bytes32 coldkey)`, and the same SDK reads ask it through the existing `EthereumRuntimeRPCApi`, up to 256 coldkeys in one call and also with no new runtime API (section 4).

V1 leaves `pallet-subtensor` registration, UID pruning, `swap_coldkey`, `swap_hotkey`, and dissolution unchanged. Subnets enforce uniqueness through validator weights (`set_weights`); optional on-chain registration gating, if needed later, belongs in a follow-up proposal.

```mermaid
flowchart LR
    Attester["Attester"] -->|attest / revoke| Pallet["pallet-personhood"]
    ZK["EVM ZK contract"] -->|"Dispatch (0x06)"| Pallet
    Coldkey["Coldkey"] -->|unlink| Pallet
    Pallet -->|query_batch| Validators["Validators & SDK"]
    Links["Provider contract"] -->|personOf| Validators
    Pallet -->|IPersonhood| Contracts["EVM contracts"]
```

## Motivation

Mechanism builders need to count unique humans for dataset collection, outreach measurement, sybil-resistant mining, and governance weighting.

An isolated EVM contract forces every validator to run EVM RPC wiring, ABI decoding, and per-UID `eth_call`s each tempo, fragments schemas across providers, and gives Substrate tools (`btcli`, Python SDK, multisigs, proxies) no shared interface. Section 4 answers this with one shared function and one shared read for a whole subnet, so a provider that has a contract can keep it as the only place its links live.

Uniqueness across enrolled humans relies on either an off-chain registry (Yanez / SN54) or a ZK verification circuit (World ID, ZKPassport, Humanity Protocol). All of them reduce to one 32-byte identifier per unique human (`person_id` pseudonym or scoped `nullifierHash`) plus optional expiry. Keeping attesters permissionless lets Yanez operate on day 1 with no sudo allowlist, lets live subnet emissions red-team sybil resistance, and lets ZK-verifier contracts write to the exact same table with no runtime upgrade.

| Provider | Uniqueness source | `person_id` (`[u8; 32]`) | Write path |
| --- | --- | --- | --- |
| Yanez (SN54) | YID biometric + registry | Stable pseudonym per `yid` | None, the reads ask its contract (`personOf`, section 4) |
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
    /// Proposed, not in the pallet yet. Blocks the row keeps counting after the coldkey calls
    /// `unlink`. Zero removes it at once.
    pub unlink_delay: u32,
    /// Refundable hold placed on `attester` when this row was created.
    pub deposit: TaoBalance,
}
```

Storage is a single `StorageDoubleMap` keyed by `(attester: AccountId, coldkey: AccountId) -> Option<Attestation>` (`Blake2_128Concat` on both keys for per-attester enumeration).

Each new row places a direct refundable hold of `AttestationDeposit = 1_000_000 rao (0.001 TAO)` on `attester` (`HoldReason::Attestation`), released with exact precision on `revoke` or `unlink`. Storing `deposit` on the row keeps refunds exact if a future runtime upgrade changes the constant. At `0.001 TAO` per row, 10,000 attested coldkeys hold `10 TAO` (refundable), while 1 GB of state spam (~5M rows) requires `5,000 TAO` held plus transaction fees.

### Extrinsics

| Index | Call | Origin | Behavior |
| --- | --- | --- | --- |
| `0` | `attest(coldkey, person_id, expires_at)` | Signed (`attester`) | Rejects `person_id == [0; 32]` (`InvalidPersonId`) and `expires_at == Some(e)` with `e <= now` (`InvalidExpiry`). On insert, holds `AttestationDeposit` on `attester` and writes the row. On update, keeps the existing `deposit` (no balance change) and overwrites `person_id` and `expires_at`. Proposed: a fourth argument, `unlink_delay`, refused above `MaxUnlinkDelay` (`UnlinkDelayTooLong`) and overwritten on update too. |
| `1` | `revoke(coldkey)` | Signed (`attester`) | Removes `Attestations[attester, coldkey]` (`AttestationNotFound` if absent) and releases `deposit` to `attester`. |
| `2` | `unlink(attester)` | Signed (`coldkey`) | Removes `Attestations[attester, coldkey]` (`AttestationNotFound` if absent) and releases `deposit` to `attester` (never to `coldkey`). Proposed: if the row has an `unlink_delay` and has not ended, it stays, and `expires_at` becomes the earlier of its current value and `now + unlink_delay`. |

Using `attester` as the origin of `attest` requires no signature verification inside the pallet, works for every coldkey type (sr25519, ed25519, ecdsa, multisig, proxy, hashed accounts, and ML-DSA-65), allows gasless onboarding for 0-TAO coldkeys, and lets EVM contracts attest in one call via `Dispatch` (`0x06`).

### Leaving after a delay

This part is a proposal, the pallet does not have it yet: `unlink_delay`, `MaxUnlinkDelay`, `UnlinkDelayTooLong`, and `UnlinkRequested`.

If leaving counts at once, one person can go from coldkey to coldkey (link A, unlink A, link B), and a subnet that only looks at who is linked now never sees two of them under one `person_id`. `unlink_delay` lets an attester keep the row counting for a while after the person leaves. It slows this down; a subnet that pays once per person should still remember who it paid.

- `unlink` can only bring `expires_at` forward, never push it back, and calling it again does not move the end. The row counts until then, so no read changes.
- Once the row has ended, `unlink` or `revoke` removes it and releases the hold to `attester`.
- `revoke` is always immediate, so an attester can fix a wrong link.
- `MaxUnlinkDelay` (a pallet constant, value open) is the longest delay a row can have, because `attest` needs no signature from the coldkey.
- An `attest` during the delay overwrites the row, as it can today right after an `unlink`. So leaving still depends on the attester respecting it, and an attester that renews its rows should stop renewing one after `UnlinkRequested`.

### Events

- `Attested { attester, coldkey, person_id, expires_at }`
- `Revoked { attester, coldkey, person_id }`
- `UnlinkRequested { attester, coldkey, person_id, ends_at }` (proposed, only when there is a delay)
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

The precompile stays read-only because selectors are permanent and EVM contract writes already work through `Dispatch` (`0x06`). It reads rows only: a contract that trusts a contract provider (section 4) calls `personOf` on it directly.

## 3. Provider and Validator Semantics

1. **Attester-scoped uniqueness:** Within an attester's namespace, each distinct human maps to one non-zero `person_id`, shared across all coldkeys attested for that human. Distinct verification standards (e.g. phone vs. hardware biometric) use separate attester accounts.
2. **Privacy:** `person_id` publicly links all coldkeys attested to the same human under one attester; users isolate unrelated funds on unattested coldkeys. Attesters should not publish raw or unkeyed-hash cross-app IDs (use a keyed MAC or random Bittensor-scoped ID).
3. **Coldkey control and swaps:** Before calling `attest`, or linking a coldkey in its own contract (section 4), an attester must verify the user controls `coldkey` (via signature or EVM caller check, or, for a smart-contract wallet run by the attester's own product, via that product's current record of who controls it; the attester should document which it uses). Attestations do not move on `swap_coldkey`; users re-attest the new coldkey and may `unlink` (or ask the attester to `revoke`) the old one. If an attester itself executes `swap_coldkey`, existing attestations and their refundable holds remain on the original attester account.
4. **Validator weight setting:** Validators read `Attestations` for all distinct `metagraph.coldkeys` in one block-pinned `query_batch` call (or ask the provider's contract, section 4), pin their trusted attester(s), and deduplicate emissions by `person_id`. Subnets filtering miners by personhood must handle the case where fewer than `min_allowed_weights` attested miners exist so weight normalization does not pad non-zero weights onto unattested UIDs.
5. **Live presence / step-up approvals:** Out of scope for V1 storage. Providers with biometric step-up flows (such as Yanez YID's medium and high assurance BLS keys, Pulse receipts, and BioWallet/Gate over EIP-2537 `0x0b`..`0x11`) keep those protocols at the application or EVM layer.

## 4. Contract Providers

A provider is either an attester account that writes rows, or a contract that is asked directly. A contract provider exposes one function:

```solidity
interface IPersonhoodProvider {
    /// The person `coldkey` is linked to right now, or `bytes32(0)` if there is none.
    /// `coldkey` is the raw 32-byte account id behind the ss58 address, as in `getAttestation`.
    function personOf(bytes32 coldkey) external view returns (bytes32);
}
```

1. **Naming the provider:** `attestation`, `attestations_for_coldkeys`, and `subnet_personhood` take either an ss58 account (read its rows) or a `0x` contract address (ask that contract).
2. **The call:** `EthereumRuntimeRPCApi.call` at the pinned block, with a gas limit. Up to 256 coldkeys go in one call through Multicall3 (`0xcA11bde05977b3631167028862bE2a173976CA11`), which is already on mainnet and testnet, and a longer list is split. The answer must depend only on the coldkey and the chain state at that block, never on the caller or on the order of a batch.
3. **The answer:** A non-zero 32-byte value is the `person_id`, and 32 zero bytes mean not linked. A call that fails, an address with no code, or any other output raises an error, so a validator does not take a broken read for a subnet with nobody linked. There is no `deposit`, and `expires_at` is not given: the contract applies its own end dates, so an answer holds for that block only and must not be read as "no expiry".
4. **What stays with rows:** Providers that have no contract, and `attester_attestations`. `personOf` cannot list a provider's coldkeys; for a contract that list would come from its events.
5. **Rules:** Section 3 applies to both kinds. How and when a person can leave is the contract's own rule. A subnet should know who can change the contract it names.
6. **If the runtime has to ask, later:** On-chain registration gating would need the same call from inside the runtime, with a gas cap and a rollback. Native code cannot start a second EVM run while a contract is already running, so it needs care. Like the gating itself, it belongs in a follow-up proposal.
