# pallet-shield

FRAME pallet for opt-in, per-block ephemeral-key encrypted transactions (MEV shielding).

## Overview

Block authors rotate ML-KEM-768 key pairs every slot via a mandatory inherent. Users encrypt their extrinsics to the next block author's encapsulation key, preventing front-running and sandwich attacks.

### Key rotation

Each block includes an `announce_next_key` inherent that rotates the key pipeline in four steps:

1. `CurrentKey <- PendingKey` (proposer's decryption target).
2. `PendingKey <- NextKey` (staged one block ahead).
3. `NextKey <- AuthorKeys[next_next_author]` (user-facing, N+2 author's key).
4. `AuthorKeys[current_author] <- announced key` (updated after rotations for consistent reads).

This gives users a full 12-24s submission window (two block periods) instead of 0-12s, eliminating block-boundary timing issues.

### Key expiration

`PendingKeyExpiresAt` and `NextKeyExpiresAt` expose the block number at which each user-facing key stops being valid (exclusive upper bound). Clients can read these directly to know how long a key remains usable.

### Encrypted transaction flow

1. User reads `NextKey` from storage (ML-KEM-768 encapsulation key, 1184 bytes).
2. User encrypts a signed extrinsic with ML-KEM-768 + XChaCha20-Poly1305, producing:

   ```
   ciphertext = key_hash(16) || kem_len(2) || kem_ct || nonce(24) || aead_ct
   ```

3. User submits `submit_encrypted(ciphertext)` signed with their account, using a short mortal era (<=8 blocks). A proxy delegate may instead submit `Proxy::proxy(real, submit_encrypted(ciphertext))` (see [Carrier locations](#carrier-locations)).
4. The block author decrypts and includes the inner extrinsic in the same block.

### Carrier locations

`Config::CarrierLocator` decides which signed outer calls carry a ciphertext. The transaction extension, the proposer's recognizer, and the runtime's mortality check all use it, so they agree on what a carrier is. The default `()` accepts only a top-level `submit_encrypted`.

The subtensor runtime's `ShieldCarrierLocator` also accepts `submit_encrypted` wrapped in exactly one `Proxy::proxy`. The wrapped carrier dispatches as the real account, where it only emits an event, so the real's `RealPaysFee` opt-in can cover the carrier fee. The decrypted inner extrinsic is applied separately and needs its own signature and proxy authorization. `Proxy::proxy` returns success even when it rejects the carrier, and the proposer unshields a carrier once it is included, so the runtime's `CarrierLocator::reaches_carrier` dispatches the proxied carrier on a rolled-back copy of the state during validation. A carrier from an account that is not a delegate of the real, or whose proxy type filters out `submit_encrypted`, is rejected as invalid and never included or unshielded. `proxy_announced`, nested proxies, and batches are not carriers. Every proxy type that admits recipient guards (all non-deprecated types except `Validate` and `Weights`) is granted `submit_encrypted`; `store_encrypted` stays `Any`-only.

The Python SDK builds either shape: `submit_shielded(..., proxy_for=real, proxied_carrier=True)`, or `btcli ... --proxy-for real --proxied-carrier` on the CLI.

### Transaction extension

`CheckShieldedTxValidity` rejects malformed ciphertext (unparseable structure) at pool validation time, and carriers that `CarrierLocator::reaches_carrier` reports would not be dispatched. Key hash matching is handled by the block proposer, not the extension.

### Mortal era enforcement

`CheckMortality` (in the runtime) wraps Substrate's `CheckMortality` and rejects carriers (top-level or proxied, as `CarrierLocator` finds them) with immortal or >8-block eras. This ensures stale encrypted transactions are evicted from the pool within a few blocks.

## Storage

| Item | Description |
|------|-------------|
| `CurrentKey` | Current block author's encapsulation key (internal, not for encryption) |
| `PendingKey` | N+1 block author's key, staged before promoting to `CurrentKey` |
| `NextKey` | N+2 block author's key (user-facing, encrypt to this) |
| `AuthorKeys` | Per-authority latest announced encapsulation key |
| `PendingKeyExpiresAt` | Block number at which `PendingKey` is no longer valid |
| `NextKeyExpiresAt` | Block number at which `NextKey` is no longer valid |

## Dependencies

- [`stp-shield`](https://github.com/RaoFoundation/polkadot-sdk) — shared types (`ShieldedTransaction`, `ShieldEncKey`, `InherentType`)
- `ml-kem` / `chacha20poly1305` — cryptographic primitives for in-WASM decryption
