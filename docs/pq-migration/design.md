---
title: Post-quantum key migration design
description: Prototype protocol, proof-system, and operational design for migrating Subtensor accounts to ML-DSA-65 without changing permanent addresses.
---

# PQ key migration design (prototype; not deployable)

This is an undisclosed security-adjacent prototype. No network calls, deployments, or production approval are implied. It preserves the permanent `AccountId32`; balances, stake, registrations and identity are never rotated. A binding changes only authorization for that address.

## Protocol

`PqKeys.PqKeyOf[address] = { scheme: MlDsa65, public: 1952 bytes }`; `EcFrozen` defaults to false. `PqScheme` codec index 0 is ML-DSA-65 (FIPS 204); reserve index 1 for SLH-DSA-SHA2-128s before adding any other variant. A binding is immutable. There is deliberately no unbind/rebind call: losing the PQ secret requires governance recovery, not silent rotation.

A signed-v4 PQ transaction retains the normal `Address::Id` and transaction extensions, but uses `SubtensorSignature::PqMlDsa65 { signer, sig }`, codec index 3. Classical variants retain indices 0/1/2. ML-DSA pure signatures use context `b"bittensor/pq-keys/v1/transaction"` and the complete `(call, encoded extensions, implicit)` SCALE encoding as the message. This includes genesis, mortality and nonce through the ordinary extensions; **do not shorten messages over 256 bytes with `blake2_256`**. Signature length is 3,309 bytes. Client implementations must use this definition, not FIPS pre-hash mode.

The runtime extrinsic checker requires `Address::Id == signer`, loads `PqKeyOf` using ordinary FRAME storage access, verifies the signature, then constructs a checked origin for that unchanged account. No hidden `sp_io` key encoding or global public-key hook is used. `Verify` implements legacy variants directly; its PQ variant fails closed because that trait has no storage context. Runtime `check` is therefore the only supported PQ verification entry point. A successful PQ check sets an execution-scoped `environmental` authorization marker while applying extensions; client bytes cannot set that marker.

`CheckPqBinding` rejects classical signed origins for bound addresses and, when frozen, all classical signed origins. Unsigned inherents, the unsigned migration call, and root governance are not EC authentication and remain available. PQ-signed origins are identified only by an internal checked-extrinsic flag established above, never by caller-controlled bytes. The extension's SCALE value is empty, so its addition changes metadata and client requirements but not the implicit bytes or the node's explicit empty tuple positions. Extrinsic version remains 4; `transaction_version` and `spec_version` are deliberately not changed by this task. A release must evaluate both, all metadata tooling, and downstream consumers.

### Calls

- `migrate_with_proof(address, scheme, pq_public, proof)` is unsigned and allowed during either freeze state. The mini-secret statement commits to the address, classical sr25519 scheme, PQ scheme, `BLAKE2b-256(pq_public)` and genesis hash. A substituted PQ public key invalidates the proof; genesis prevents chain replay. Duplicate binding is rejected in both dispatch and unsigned validation. Validation emits an address tag, priority 1,000 and longevity 16 blocks. Runtime config uses `DisabledVerifier` unless the `node-subtensor-runtime/risc0-verifier` feature is enabled, so **no migration proof can currently succeed in the default runtime**. Mempool resource limits must be established before enabling the real verifier.
- `bind_with_ec_signature(scheme, pq_public, pq_signature)` requires the existing signed account and an ML-DSA signature over `(genesis_hash, account, "bittensor/pq-bind").encode()`, with the same PQ transaction context. This proves PQ possession, not mnemonic knowledge, and is only available unfrozen.
- `set_ec_frozen` is gated by `EnsureRoot` in the runtime (reached through sudo/root governance, never by an ordinary signed origin) and is **reversible**: both `set_ec_frozen(true)` and `set_ec_frozen(false)` emit `EcFreezeChanged { frozen }`. Unfreezing restores EC authentication for unbound accounts and re-enables the EC fallback; an account with a PQ binding remains PQ-only. Both binding calls emit events.

The 256 KiB migration proof bound admits the benchmark's 223,371-byte Borsh succinct receipt. The runtime's 10 MiB block length has a 7.5 MiB normal-dispatch allowance, so four such receipts fit by length. The provisional weight is `2e9 + 2500 * proof_len` reference-time units and proof-size-proportional proof-size units: at the bound it reserves about 0.655 seconds per migration, keeping four within the 3-second normal weight allowance. This is a block-fit placeholder, not a measured execution weight. Unsigned migrations pay no fee: four successful migrations per block and `on_initialize` counter reset are the spam control. Both validation and dispatch enforce this cap. A full block returns `ExhaustsResources`; distinct addresses use distinct tags to avoid future-queue lockout, but clients must resubmit after the reset and sustained spam can still delay admission.

ML-DSA verification and proof-length-proportional migration weights remain placeholders. Every weight needs reference benchmarking and a block-fit check; unknown proof costs must not be guessed into a production fee.

## Deterministic wallets

For a BIP-39 mnemonic with entropy `E` and password `p`:

1. `mini_secret = PBKDF2-HMAC-SHA512(E, "mnemonic" || p, 2048)[..32]`, exactly as `substrate-bip39::mini_secret_from_entropy`. The mnemonic words themselves and NFKD normalization are not substituted for `E`.
2. For a raw-seed wallet, its raw 32-byte seed is already `mini_secret`; do not apply PBKDF2.
3. `xi = BLAKE2b-256(mini_secret || "bittensor/ml-dsa-65")`.
4. `xi` is the exact 32-byte seed to FIPS 204 `KeyGen_internal`, not a hashed private key or a random seed.
5. Sign using the pure ML-DSA protocol and contexts specified above. Domain string lengths are exact ASCII bytes with no trailing NUL.

The mnemonic convenience helper uses `bip39` to recover entropy and `substrate-bip39` for the mini secret. `derive_pq_seed` accepts a mini secret directly for mnemonic or raw-seed wallets. Wallets must preserve the optional password. Derivation must be independently cross-checked against the committed mnemonic and raw-seed vectors and hardware wallets.

## Proof circuit: recommendation and honest estimates

The **mini-secret** statement uses the 32-byte mini secret as its private witness. For mnemonic wallets it is the first 32 bytes of the BIP-39/Substrate PBKDF2 result; raw 32-byte seeds use the same statement directly. The circuit proves that `MiniSecretKey::expand_to_keypair(ExpansionMode::Ed25519).public` equals the account address (the standard sr25519 base-key expansion), and verifies the complete 98-byte journal:

`address (32) | classical scheme (1) | pq scheme (1) | BLAKE2b-256(pq_public) (32) | genesis_hash (32)`

The classical scheme byte is 0 for sr25519; ML-DSA-65's PQ scheme byte is 1. These are raw journal protocol bytes, not SCALE enum discriminants. `MigrationProofVerifier::verify` receives the complete journal and proof bytes. The pallet constructs the journal using the native BLAKE2b-256 hash of the submitted public key, so a verifier cannot substitute any public commitment. The C-only circuit has no mnemonic or PBKDF2 path: `--mnemonic-stdin` performs checksum validation and PBKDF2 on the host solely as a convenience before proving the identical mini-secret statement. Merely proving knowledge of an sr25519 signature is not equivalent. Raw-seed keys can now derive a PQ key and use this proof path. Accounts with hard/soft derivation paths, multisig, proxy, contracts or other schemes still need explicit statements and migration policies.

**Owner decision (2026-12-04): RISC Zero with in-Wasm no_std verification; no host function.** The selected 3.1.0 guest is C-only and the succinct verifier is feature-gated. Enable it with `node-subtensor-runtime/risc0-verifier`; without that feature the runtime retains `DisabledVerifier`. The exact `risc0-zkvm` 3.1.0 and `risc0-circuit-rv32im` 4.1.0 sources are vendored with manifest-only corrections: the std-only `rrs-lib` profiler dependency is gated behind `prove`, and `bit-vec` is gated behind `execute`. Borsh explicitly uses its `hashbrown` no-std backend. The historical 604,604-byte module targeted `wasm32-unknown-unknown`, which supplies `std`; Subtensor's `wasm32v1-none` target does not, so these upstream feature leaks had to be removed. The verifier source is unchanged. Reusing audited schnorrkel/curve25519 guest code reduces the risk of hand-writing curve constraints in AIR. The complete STARK/recursion pipeline, security parameters and dependencies still require independent audit before production activation.

| Option | Advantages | Costs / decision |
| --- | --- | --- |
| Plonky3 custom AIR | Transparent hash-based FRI; control over fields and verifier; potentially compact recursive proof | A Ristretto expansion/scalar-multiplication constraint layer and runtime verifier are substantial new cryptographic engineering. Best long-term only with a dedicated proof team. |
| RISC Zero | Reuse Rust guest implementations; hash/STARK core; recursion and acceleration | Selected by owner decision. The historical C guest measured 748,665 user cycles, 81.854 s composite + succinct proving, and a 223,371-byte Borsh receipt. The rebuilt C-only fixture is also 223,371 bytes; its successful capped invocation took 1:51.63 including 29.31 s host compilation and peaked at 9,602,972 KiB RSS. Strict no_std Wasm verification module: 604,604 bytes. Median of 11: 27.095 ms with Wasmtime and 489.060 ms with Wasmi. These are engine microbenchmarks, not Substrate runtime weights. |
| Winterfell | Transparent STARK, no trusted setup, compact verifier logic | Manual curve AIR and a no_std/wasm integration remain; less reuse for the exact schnorrkel path. |

**Measured on the selected C circuit:** no mnemonic, password, PBKDF2 or ML-DSA key generation executes in the guest. SHA-2 and Curve25519 acceleration are used; SHA-512 expansion is software-only. The supplied PQ public key is committed by hash, but the circuit does **not** prove it was derived from `BLAKE2b-256(mini_secret || b"bittensor/ml-dsa-65")`. This binding limitation requires explicit review before production activation.

Expected real-circuit work is **roughly 6–12 engineer-months** with proof-system, cryptography, runtime and wallet expertise, followed by independent audits. Include exact cross-client vectors, adversarial circuit review, recursion/verifier audit, native/in-Wasm integration, benchmark/weight work, and spam testing. An audited circuit could take longer; this is not a delivery commitment.

## Preconditions for any EC break or freeze

1. Freeze and PQ transaction support must be deployed, understood by every wallet/explorer, and exercised on a non-production network before it is needed.
2. Sudo, governance/triumvirate and recovery keys must migrate to usable PQ authorization, or be replaced by PQ-secured governance. Aura/GRANDPA session signing is independent of account transactions and must have a deployed PQ consensus design; this pallet does **not** make block production/finality PQ.
3. Raw-seed keys can use the mini-secret proof path; custody and institutional keys must migrate through an available proof or the EC fallback before freeze. Hotkeys, proxies, multisigs, contracts, EVM-linked accounts and offchain signers need separate audited migration plans.
4. Test block building, fee payment, nonce/era handling, staking, governance and recovery after binding and freeze. Ensure node operators and clients do not fall back to a native runtime without the PQ rules.
5. The freeze should not be enabled until validator continuity and governance recovery are demonstrated. Root itself must not become irrecoverably dependent on an EC account.

## REAL vs STUBBED

| Component | Status |
| --- | --- |
| Account binding storage, immutable addresses, events and reversible sudo/root freeze control | Real prototype code; unaudited |
| ML-DSA-65 key parsing, signatures and deterministic ξ derivation | Real, using repository `fips204`; unaudited integration |
| Custom signature and runtime storage-backed PQ checking | Real prototype; requires end-to-end and consensus testing |
| Classical rejection and freeze extension | Real prototype; requires nested-call/origin review |
| EC fallback PQ-possession check | Real prototype |
| `MigrationProofVerifier` interface and public inputs | Real interface |
| `MockVerifier` | Test-only stub, never a production proof |
| `DisabledVerifier` | Default fail-closed runtime configuration; migrations are unavailable without the feature |
| RISC Zero C-only circuit, local prover and in-Wasm no_std succinct verifier | Implemented prototype behind `risc0-verifier`; unaudited and not production-weighted |
| Benchmarks, production weights, fees and resource limits | Placeholders; not implemented |
| BTCLI command and proof generation | Documentation/pseudocode only |
| PQ consensus/session signatures, Ledger/explorer support | Not implemented |

## Owner decisions / open questions

- Is the complete RISC Zero pipeline independently acceptable as PQ-sound? Are recursive wrappers permitted?
- Owner decision (2026-12-04): RISC Zero only; verify in the Wasm runtime without a host function. Keep the verifier feature off by default until activation review. Use a 256 KiB proof bound and four migrations per block; unsigned migrations pay no fee.
- What production weight, mempool admission policy and resubmission behavior are safe for unpaid proofs?
- Owner decision (2026-12-04): ML-DSA-65 is retained. Freeze is reversible and restricted to sudo/root governance; operational runbooks must cover both freezing and unfreezing.
- Owner decision (2026-12-04): derive PQ keys from the 32-byte Substrate mini secret, use the mini-secret sr25519 proof statement and 98-byte journal, and permit raw-seed migration.
- Can all clients support a 3.3 KiB signature, increased fees and changed metadata? Explicitly coordinate btcli/SDK, explorers, indexers, exchanges, Ledger and custody providers.
- Should migration permit delegated/hashed, proxy, multisig and hotkey accounts, and how are those ownership statements proved?
- Should an eventual PQ recovery path support key replacement without permitting EC takeover?
