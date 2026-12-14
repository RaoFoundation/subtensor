---
title: Post-quantum key migration design
description: Prototype protocol, proof-system, and operational design for migrating Subtensor accounts to ML-DSA-65 without changing permanent addresses.
---

# PQ key migration design (prototype; not deployable)

This is an undisclosed security-adjacent prototype. No network calls, deployments, or production approval are implied. It preserves the permanent `AccountId32`; balances, stake, registrations and identity are never rotated. A binding changes only authorization for that address.

## Protocol

`PqKeys.PqKeyOf[address]` stores a scheme and its public key. `PqScheme` index 0 is ML-DSA-65 and index 1 is SLH-DSA-SHAKE-128s. `PqCommitmentOf` uses a separate `KeyAlg` encoding for rolling P-384 (0), ML-DSA-65 (1) and SLH-DSA-SHAKE-128s (2). Once ML-DSA or SLH is bound, signing requires its secret. An independent generated PQ key therefore needs its own recoverable backup. After an EC freeze, a classical ownership proof can replace a frozen P-384 commitment with an allowed PQ key. `EcFrozen` defaults to false.

A signed-v4 PQ transaction retains the normal `Address::Id` and transaction extensions, using `SubtensorSignature::PqMlDsa65 { signer, sig }` (codec index 3), `SubtensorSignature::PqSlhDsaShake128s { signer, sig }` (index 6), or `SubtensorSignature::PqMlDsa44 { signer, sig }` (index 8, e.g. for Sudo PQ protection). Classical variants retain indices 0/1/2. ML-DSA pure signatures use context `b"bittensor/pq-keys/v1/transaction"` and the complete `(MIGRATED_TX_DOMAIN, account, call, encoded extensions, implicit)` SCALE encoding as the message, where `MIGRATED_TX_DOMAIN` is the fixed 31-byte array `b"bittensor/pq-keys/account-tx/v2"` (`subtensor_hashed::MIGRATED_TX_DOMAIN`, encoded as 31 raw bytes with no length prefix) and `account` is the 32-byte permanent `AccountId32`. This includes genesis, mortality and nonce through the ordinary extensions; **do not shorten messages over 256 bytes with `blake2_256`**. Signature lengths are 3,309 bytes (ML-DSA-65) and 2,420 bytes (ML-DSA-44). Client implementations must use this definition, not FIPS pre-hash mode.

The runtime extrinsic checker requires `Address::Id == signer`, loads `PqKeyOf` using ordinary FRAME storage access, verifies the signature, then constructs a checked origin for that unchanged account. No hidden `sp_io` key encoding or global public-key hook is used. `Verify` implements legacy variants directly; its PQ variant fails closed because that trait has no storage context. Runtime `check` is therefore the only supported PQ verification entry point. A successful PQ check sets an execution-scoped `environmental` authorization marker while applying extensions; client bytes cannot set that marker.

`CheckPqBinding` rejects classical signed origins for bound addresses and, when frozen, all classical signed origins. Unsigned inherents, the unsigned migration call, and root governance are not EC authentication and remain available. PQ-signed origins are identified only by an internal checked-extrinsic flag established above, never by caller-controlled bytes. The extension's SCALE value is empty, so its addition changes metadata and client requirements but not the implicit bytes or the node's explicit empty tuple positions. Extrinsic version remains 4. This revision uses `spec_version` 501 and `transaction_version` 2. Clients must read both versions from runtime metadata; historical release notes continue to describe the versions of their respective releases.

### Calls

- `migrate_with_proof(address, descriptor, proof)` (as well as `migrate_with_seed_proof` and `migrate_h160_with_proof`) is unsigned and **rejected until `EcFrozen` is enabled by Sudo** (`Error::MigrationNotActive` / `InvalidTransaction::Call`). Once `EcFrozen` is active, it migrates the account **in place** on its permanent `AccountId` to a `pallet-hashed-accounts` V1 rotating `Sr25519` or `Ed25519` wallet (`subtensor_hashed::Descriptor`). The statement commits to the address, classical scheme, V1 rotating target tag (3 or 4), domain-separated initial-commitment digest, and genesis hash. A substituted descriptor invalidates the proof; genesis prevents chain replay. Duplicate migration is rejected in both dispatch and unsigned validation. Validation emits an address tag, priority 1,000 and longevity 16 blocks. **The production runtime unconditionally uses `Risc0Verifier`, so real migration verification is active on runtime upgrade.** There is no production feature switch that silently substitutes `DisabledVerifier`.
- `bind_sudo_pq_key(scheme, pq_public, pq_signature)` (call index 15) is root-only and binds an `MlDsa44`, `MlDsa65`, or `SlhDsaShake128s` PQ key directly into `PqKeyOf` for the active `Sudo::Key` account. **Use this only when `Sudo::Key` is a single-key account (e.g., devnet/testnet), never when `Sudo::Key` is a multisig (such as mainnet's 2-of-3 triumvirate):** `HashedMultisigPolicy::allows_multisig_dispatch` returns `!PqKeys::is_bound(multisig) && !PqKeys::is_migrated(multisig)` (`DispatchError::Other("MultisigAccountBound")`), and `pallet-pq-keys` has no unbind, so binding `PqKeyOf` on a multisig address permanently disables multisig dispatch for that address (breaking both direct Sudo approvals and nested proxy approvals such as the mainnet deployment multisig).
  - **`set_ec_frozen(true)` requirement (`PqBindingGuard::ensure_can_freeze` -> `ensure_freeze_sudo` -> `can_authorize_during_freeze`):** `Sudo::Key` must be able to authorize during an EC freeze via one of:
    1. direct non-ECC PQ protection (`PqKeys::is_non_ecc_pq_bound`, i.e. `PqKeyOf` or `PqCommitmentOf` with `KeyAlg::MlDsa65`—not V1 `MigratedAccounts` and not `P384Rolling`), or `HashedAccounts::is_registered_mldsa` (`MlDsaAccounts`) / `is_stateless_pq_authority` / active `pq_outer_signer` within `MAX_SUDO_WRAPPER_DEPTH = 8`; or
    2. a `HashedAccounts.DerivedAuthorities` record: for `DerivedDescriptor::Multisig { threshold, signatories }`, `HashedMultisigPolicy::allows_multisig_dispatch` must hold and at least `threshold` signatories must recursively satisfy `can_authorize_during_freeze`.
  - **Multisig Sudo procedure:** each signer binds or migrates their **own** account to a non-ECC PQ key/commitment (pre-freeze via `bind_with_commitment` for `ml-dsa-65` or `bind_with_ec_signature` for `slh-dsa-shake-128s`/`ml-dsa-44`; post-freeze via `migrate_with_commitment` / `migrate_with_seed_commitment` with `MlDsa65`—not V1 `MigratedAccounts` or `p384-rolling`), and the multisig itself dispatches `HashedAccounts.register_derived(descriptor)` (call index 2) or `register_derived_sponsored(descriptor, deposit_payer)` (call index 3, requiring `origin == descriptor.account_id()` and consent `account == sponsor`, composed e.g. via `bittensor.multisig.Multisig.protection_call(deposit_payer=...)`) with `DerivedDescriptor::Multisig { threshold, signatories }`. Replaying an identical registration succeeds without another deposit, and `HashedAccounts.check_derived(descriptor)` (index 4) verifies it.
  - **Recovery if `bind_sudo_pq_key` was run on a multisig Sudo:** the holder of the bound `PqKeyOf[sudo]` key signs `Sudo.sudo(Sudo.set_key(new_sudo))` targeting a fresh multisig address (altered signatory set, threshold, or `safe` derivation `subtensor_hashed::safe::safe_derived_account` instead of `blake2_256("modlpy/utilisuba", signatories, threshold)`, since the bound address cannot regain multisig dispatch; if `EcFrozen` is true, `ensure_key_change` requires `new_sudo` to already satisfy `ensure_freeze_sudo`), then re-creates the deployment multisig's `SudoUncheckedSetCode` proxy on the new Sudo key.
- `bind_with_ec_signature(scheme, pq_public, pq_signature)` requires the existing signed account and an ML-DSA signature over `(genesis_hash, account, "bittensor/pq-bind").encode()`, with the same PQ transaction context. This proves PQ possession, not mnemonic knowledge, and is only available unfrozen.
- `set_ec_frozen` is gated by `EnsureRoot` in the runtime (reached through sudo/root governance, never by an ordinary signed origin) and is **reversible**: both `set_ec_frozen(true)` and `set_ec_frozen(false)` emit `EcFreezeChanged { frozen }`. Unfreezing restores EC authentication for unbound accounts and re-enables the EC fallback; an account with a PQ binding remains PQ-only. Both binding calls emit events.
- `governance_recover(target, scheme, pq_public)` (call index 14) is **root-only** (`ensure_root` directly in `pallet-pq-keys`, classified under `ColdkeySwapCalls`) and binds or replaces an account's `PqScheme::MlDsa65` or `PqScheme::SlhDsaShake128s` key without an owner proof, regardless of `EcFrozen` or prior bindings/commitments. It accepts `RecoveryTarget::Native(AccountId32)` (index 0) or `RecoveryTarget::H160(H160)` (index 1) and emits `PqKeyRecovered` / `PqH160Recovered`:
  - **Lost-seed native accounts and frozen P-384 commitments**: replaces any prior key/commitment, cleans linked H160 commitment indices, and increments `sufficients` at most once. Rejects the zero `AccountId32`.
  - **Safes and EVM smart contracts (`RecoveryTarget::H160`)**: rejects `H160::zero()` and configured EVM precompiles, clears 23-byte EIP-7702 EOA delegations (`0xef0100...`) while **preserving** real contract bytecode (`AccountCodes`) and storage, and binds both `PqKeyOfH160[address]` and `PqKeyOf[mapped]`. Frontier's runner grants a narrow EIP-3607 exception (`AddressMapping::allow_contract_origin`) strictly when `PqKeyOfH160[source]` is set, allowing recovered Safes to rescue assets or invoke `msg.sender == address(this)` admin functions via `PqKeys::evm_call` while keeping EIP-3607 active for all other contracts and keeping `ethereum.transact` / `pallet_evm::call` blocked.
  - **`EvmAliases` and `HashedAccounts` owners**: `RecoveryTarget::H160(alias)` resolves via `EvmAddressMapping::into_account_id(alias)` directly to the registered `EvmAliases` owner (not the legacy `blake2("evm:" || alias)` address) and binds both `PqKeyOfH160[alias]` and `PqKeyOf[owner]`. `AccountTxExtension` permits exact outer `PqKeys`-authenticated signers to supersede `HashedAccounts`, old `HashedV1`/`Falcon`/`MlDsa` credentials are rejected immediately once `PqKeyOf` is set, and `compatible_authority` upgrades recovered `HashedV1` accounts to `SecurityFloor::PqRequired`. `RecoveryTarget::Native(owner)` recovers native (and `pallet_evm::call`) access without setting `PqKeyOfH160` unless already present.

The runtime checks account state before admitting a migration proof. A system provider or sufficient, a nonzero EVM nonce, a hotkey ownership record, a coldkey’s owned or staking hotkeys, an existing key commitment, or the Sudo key qualifies. H160 checks use the mapped native account. A registered hotkey can qualify with a zero balance.

The 256 KiB migration proof bound admits the benchmark's 223,371-byte Borsh succinct receipt. The runtime's 10 MiB block length has a 7,864,320-byte normal-dispatch allowance, so four such receipts fit by length. Unsigned migrations pay no fee: four successful migrations per block and `on_initialize` counter reset are the spam control. Both validation and dispatch enforce this cap. A full block returns `ExhaustsResources`; distinct addresses use distinct tags to avoid future-queue lockout, but clients must resubmit after the reset and sustained spam can still delay admission.

The call and transaction-extension weights are generated from local FRAME measurements; this server is **not reference hardware**. `migrate_with_proof` uses the fixed real receipt rather than an artificial length range and measures both the `pre_dispatch` verification and the subsequent dispatch verification, which are the two executions in an applied unsigned migration. PQ-signed checked extrinsics additionally reserve the measured `pq_signature_verify` weight, parameterized by encoded call size through the 10 MiB absolute block bound; the benchmark intercept approximately covers the small extension/implicit payload. Reference-hardware measurements and block-fit checks remain mandatory before deployment.

### Local benchmark measurements (2026-12-04)

The production-profile node and compiled Wasm runtime ran `pallet_pq_keys` with 50 steps, 20 repeats, the benchmark genesis preset and the repository weight template. These results were **measured under contention conditions**: unrelated compilation was active shortly before the run, although the recorded start/end process snapshots contained no `rustc` or `cargo` processes. Start load was 0.55/3.77/10.68 and end load was 1.24/3.29/9.91 on this 16-vCPU AMD server. The values below include the generated RocksDB read/write additions for the runtime's `()` weight implementation. Ref-time is in milliseconds, not seconds.

| Benchmark | Ref-time (ms) | Estimated proof size (bytes) | Notes |
| --- | ---: | ---: | --- |
| `migrate_with_proof` | 58.303084 | 5,468 | Real 223,371-byte receipt; includes pre-dispatch and dispatch verification |
| `bind_with_ec_signature` | 0.535239 | 5,468 | Real ML-DSA-65 verification |
| `set_ec_frozen` | 0.103431 | 0 | Root-only storage write |
| `pq_signature_verify(n = 0)` | 0.326379171 | 5,468 | Full bound-key lookup and ML-DSA-65 verification |
| `pq_signature_verify(n = 10,485,760)` | 35.967477411 | 5,468 | 10 MiB upper range; normal-dispatch length is smaller |
| `check_pq_binding` | 0.053240 | 5,468 | Unbound signed origin; `EcFrozen` and `PqKeyOf` reads |

The signature model is `0.326379171 ms + 0.000003399 ms/byte`. At the 7,864,320-byte normal-dispatch length it evaluates to 27.057202851 ms, and at 10 MiB to 35.967477411 ms. A full-block PQ call is bounded by the same block weight as other calls, but its real runtime cost requires reference-hardware confirmation. The benchmark's independently allocated payload approximates the production call/extensions/implicit payload; it is not a claim of byte-for-byte setup equivalence.

The normal block ref-time allowance is 3 seconds. Four migrations plus four ordinary 125-microsecond extrinsic-base charges total approximately 233.712336 ms: 7.790% of normal ref-time and 77.904% of the 10% target. Five such migrations would be 292.140420 ms, still below 10%; six would exceed it. The 10%-target floor is therefore five migrations, while the configured cap remains **4**. Four real receipts occupy 893,484 bytes before call/extrinsic overhead, about 11.361% of the 7,864,320-byte normal length allowance. `MaxMigrationsPerBlock = 4` is supported as a conservative cap by these local measurements, not as a deployment certification.

## EVM authorization and H160 binding

`bind_h160_with_ec_signature(address, scheme, pq_public, eth_signature, pq_signature)` is an unsigned call (index 5). It binds an Ethereum H160 and mirrors the same `BoundPqKey` into `PqKeyOfH160[address]` and `PqKeyOf[AddressMapping::into_account_id(address)]`. The shared `do_bind_h160` helper enforces valid public keys, mapping compatibility and duplicate rejection; all H160 binding paths must use it. Bindings are permanent and an existing hashed-alias owner or later alias registration cannot remap a bound address. The unsigned validator and dispatch both enforce the freeze, duplicate, per-block cap and signature checks. Validation uses the ordinary migration priority/longevity, `MaxMigrationsPerBlock` and a distinct `("pq-h160", address)` tag.

The EIP-191 statement is the exact UTF-8/ASCII text below, with lowercase hexadecimal, `0x` prefixes, newline separators and no trailing newline:

```text
bittensor/pq-bind-h160
genesis: 0x<32-byte genesis hash>
address: 0x<20-byte h160>
scheme: ml-dsa-65
pq_key: 0x<BLAKE2b-256(pq_public)>
```

Ethereum signs Keccak-256 of `"\x19Ethereum Signed Message:\n" || decimal_message_length || statement`. Recovery accepts IDs 0/1/27/28, rejects high-s and compares the Keccak-derived uncompressed secp256k1 address with `address`. The independent ML-DSA signature covers `(genesis_hash, address, b"bittensor/pq-bind-h160").encode()` using the normal PQ transaction context; the final domain is a fixed 22-byte array, not a length-prefixed vector.

The production runtime uses `evm_origin::HashedAddressMapping`. An ordinary H160 maps to the legacy BlakeTwo256 hash of `b"evm:" || H160`; a registered alias instead maps to its complete alias-owner account. `CallOrigin` is `EnsureAddressTruncatedNonZero` (native `evm.call/create/create2` cannot use a PQ-bound H160, and freeze closes their ordinary legacy routes for classical native signers), while `WithdrawOrigin` is `EnsureWithdrawAddressTruncatedNonZero` so a registered `EvmAliases` owner retains permission to sweep delayed TAO payouts from the legacy backing account even after `PqKeyOfH160` or `MigratedH160` is installed (while non-alias H160 withdrawals keep the strict `EnsureAddressTruncatedNonZero` rules). A pre-existing protected hashed alias retains its native route and cannot be self-bound through user H160 migration, but can be recovered by root governance via `PqKeys::governance_recover(RecoveryTarget::H160(alias), ...)` or `RecoveryTarget::Native(owner)`.

`ethereum.transact` is self-contained. Ordinary signed extensions, including `CheckPqBinding`, do not normally execute for these transactions. The runtime therefore rejects them at self-contained signature checking, validation and pre-dispatch: custom invalid-transaction code **220** means the recovered H160 is PQ-bound; **221** means the transaction carries native value (or an EIP-7702 delegation authority) while EC authorization is frozen. A final apply-phase authorization check prevents a binding admitted later from bypassing those earlier checks. An unbound Ethereum transaction works unfrozen, and during the freeze it keeps everything that does not move funds, mirroring native classical signers.

During `EcFrozen`, the freeze rule for EVM execution is keyed to the outer transaction's authorization, not `msg.sender`: execution that is not PQ-authorized (`ethereum.transact`, RPC simulation) cannot move TAO or alpha anywhere in its call tree. Two runtime choke points enforce it. (1) Frontier's single EVM value-transfer path (`AddressMapping::is_value_transfer_allowed`) refuses every non-zero native transfer, covering the transaction value, CALL/CALLCODE, CREATE/CREATE2 endowments and SELFDESTRUCT payouts at any depth. (2) Every runtime call a precompile dispatches, through the generic Dispatch precompile or the shared subtensor dispatch helper, runs in the EVM context and passes the runtime base call filter, which applies the same `FrozenEcAllowedCalls` allowlist native classical signers use; so weights, commit/reveal, serving, hyperparameters, child keys, takes, identity and commitments work from the EVM exactly as natively, and stake, transfer, burn, proxy and crowdloan calls are refused. The only precompile state that authorizes fund movement without dispatching a runtime call, staking allowance grants (`approve` with a non-zero amount and `increaseAllowance`), has its own freeze gate; revoking stays available. EIP-7702 authorizations from classical keys stay rejected during the freeze in every path (a delegated EOA could later be drained by a PQ-authorized call). Cryptographic precompiles (ecrecover, BN128, BLS12-381, ed25519/sr25519 verify) are pure computation, move no funds and are never frozen, for classical and PQ-authorized execution alike. PQ-authorized execution (`PqKeys::evm_call`, hashed PQ/rotating native EVM calls) keeps full functionality, including fund movement. Contract-internal token balances (ERC-20 storage, wrapped TAO) are contract state, not native funds, and are not frozen for classical signers. This closes ECDSA refusal independently of native origin checks. Frontier's Geth-style pool-error formatter would otherwise erase either custom code as `unknown error`, so its `eth_sendRawTransaction` response preserves both codes explicitly in the error message.

The signed `evm_call` (index 6) carries source, target, input, value, gas limit, max fee/priority fee and access list. Its origin must be exactly the mapped native account and `PqKeyOfH160[source]` must exist. The configured Frontier runner executes with `msg.sender == source`, configured gas/fee behavior and `GasPaidExecution`; it remains available during freeze. Native outer nonces supply replay protection; the configured `NoncePreservingAccountProvider` advances the shared native/EVM account nonce on successful execution, so clients use the next outer nonce rather than an independent EVM nonce. EVM transfers to H160 use the value field; SS58 transfers use the existing balance-transfer precompile. `ColdkeySwapCalls` contains both new calls.

The mnemonic client uses BIP39 plus BIP32, defaulting to `m/44'/60'/0'/0/0`, with `--index N` selecting the final component. Its PQ seed is:

```text
xi = BLAKE2b-256(bip39_seed(64) || "bittensor/ml-dsa-65/evm-secp256k1" || SCALE(path as Vec<u32>))
```

For a raw 32-byte secp256k1 key, the client generates a fresh PQ mnemonic and displays it once with a backup warning before storing the PQ wallet in the existing encrypted keyfile format and submitting the binding. Secret input is limited to hidden prompts or stdin. Rust `bittensor-core` owns derivation and signatures; PyO3 only forwards these operations. The `btcli evm bind`, `transfer`, raw `call --pq-wallet.name ... --target ...`, and `pq-status` commands check the on-chain binding before use; bind verifies both mirrored storage records after inclusion. A refused preflight or dry run does not create wallet files.


## Deterministic wallets

For a BIP-39 mnemonic with entropy `E` and password `p`:

1. `mini_secret = PBKDF2-HMAC-SHA512(E, "mnemonic" || p, 2048)[..32]`, exactly as `substrate-bip39::mini_secret_from_entropy`. The mnemonic words themselves and NFKD normalization are not substituted for `E`.
2. For a raw-seed wallet, its raw 32-byte seed is already `mini_secret`; do not apply PBKDF2.
3. `xi = BLAKE2b-256(mini_secret || "bittensor/ml-dsa-65")`.
4. `xi` is the exact 32-byte seed to FIPS 204 `KeyGen_internal`, not a hashed private key or a random seed.
5. Sign using the pure ML-DSA protocol and contexts specified above. Domain string lengths are exact ASCII bytes with no trailing NUL.

The mnemonic convenience helper uses `bip39` to recover entropy and `substrate-bip39` for the mini secret. `derive_pq_seed` accepts a mini secret directly for mnemonic or raw-seed wallets. Wallets must preserve the optional password. Derivation must be independently cross-checked against the committed mnemonic and raw-seed vectors and hardware wallets.

## Proof circuit: recommendation and honest estimates

The **mini-secret** statement uses the 32-byte mini secret as its private witness. For mnemonic wallets it is the first 32 bytes of the BIP-39/Substrate PBKDF2 result; raw 32-byte seeds use the same statement directly. The circuit supports both standard Sr25519 base keys (`MiniSecretKey::expand_to_keypair(ExpansionMode::Ed25519).public`, scheme byte `0`) and ordinary Substrate Ed25519 keys (RFC 8032 `ed25519_dalek::SigningKey::from_bytes(mini).verifying_key()`, scheme byte `1`), proving the derived classical public key equals the account address and committing the complete 98-byte journal:

`address (32) | classical scheme (1) | key algorithm (1) | commitment_hash (32) | genesis_hash (32)`

The classical scheme byte is `0` for Sr25519 and `1` for ordinary Substrate Ed25519 (`2` for Ledger BIP32-Ed25519 and `0x10` for EVM secp256k1 in the dedicated seed guests). The key algorithm byte is `0` for P-384 rolling commitments, `1` for ML-DSA-65 and `2` for SLH-DSA-SHAKE-128s, and `commitment_hash = BLAKE2b-256("bittensor/pq-keys/commitment/v1" || alg_byte || pq_public)` (legacy pre-commitment receipts committed raw `BLAKE2b-256(pq_public)`). These are raw journal protocol bytes, not SCALE enum discriminants. `MigrationProofVerifier::verify` receives the complete journal and proof bytes. The pallet constructs the journal using the native BLAKE2b-256 commitment of the submitted public key, so a verifier cannot substitute any public commitment. The C-only circuit has no mnemonic or PBKDF2 path: `--mnemonic-stdin` performs checksum validation and PBKDF2 on the host solely as a convenience before proving the identical mini-secret statement. Merely proving knowledge of a classical signature is not equivalent. Both Sr25519 and ordinary Ed25519 mnemonic/raw-seed keys can derive a PQ key and use this proof path before or after `EcFrozen` is enabled. Accounts with hard/soft derivation paths, multisig, proxy, contracts or other schemes still need explicit statements and migration policies.

**Owner decision (2026-12-04): RISC Zero with in-Wasm no_std verification; no host function.** The selected 3.1.0 guest is C-only and its succinct verifier is unconditionally enabled by the production runtime dependency and configuration. The vendored `risc0-zkvm` 3.1.0 and `risc0-circuit-rv32im` 4.1.0 crates remove upstream `no_std` feature leaks (gating `rrs-lib` behind `prove`, `bit-vec` behind `execute`, Groth16 proving behind `groth16-prove`, and removing `rzup`, with Borsh using its `hashbrown` no-std backend) and carry audited Rust source patches documented in root `Cargo.toml`: `vendor/risc0-zkvm/src/receipt/merkle.rs` validates Baby Bear canonical digest field bounds in `MerkleProof::verify`, `vendor/risc0-zkvm/src/host/server/session.rs` writes `FileSegmentRef` temp files with mode `0o600` and zero-overwrites them on `Drop`, `vendor/risc0-zkvm/src/host/{client/prove/mod.rs,server/exec/gdb.rs,server/prove/mod.rs}` removes `rzup` lookups and gates Groth16 proving behind `groth16-prove`, and `vendor/risc0-circuit-rv32im/src/execute/executor.rs` gates `RISC0_DUMP_PATH` dumps behind `witgen_debug`. The historical 604,604-byte module targeted `wasm32-unknown-unknown`, which supplies `std`; Subtensor's `wasm32v1-none` target does not, so the upstream feature leaks had to be removed. Reusing audited schnorrkel/curve25519 guest code reduces the risk of hand-writing curve constraints in AIR. The complete STARK/recursion pipeline, security parameters and dependencies still require independent audit before production activation.

| Option | Advantages | Costs / decision |
| --- | --- | --- |
| Plonky3 custom AIR | Transparent hash-based FRI; control over fields and verifier; potentially compact recursive proof | A Ristretto expansion/scalar-multiplication constraint layer and runtime verifier are substantial new cryptographic engineering. Best long-term only with a dedicated proof team. |
| RISC Zero | Reuse Rust guest implementations; hash/STARK core; recursion and acceleration | Selected by owner decision. The historical C guest measured 748,665 user cycles, 81.854 s composite + succinct proving, and a 223,371-byte Borsh receipt. The rebuilt C-only fixture is also 223,371 bytes; its successful capped invocation took 1:51.63 including 29.31 s host compilation and peaked at 9,602,972 KiB RSS. Strict no_std Wasm verification module: 604,604 bytes. Median of 11: 27.095 ms with Wasmtime and 489.060 ms with Wasmi. These are engine microbenchmarks, not Substrate runtime weights. |
| Winterfell | Transparent STARK, no trusted setup, compact verifier logic | Manual curve AIR and a no_std/wasm integration remain; less reuse for the exact schnorrkel path. |

**Measured on the selected C circuit:** no mnemonic, password, PBKDF2 or ML-DSA key generation executes in the guest. SHA-2 and Curve25519 acceleration are used; SHA-512 expansion is software-only. The supplied PQ public key is committed by hash, but the circuit does **not** prove it was derived from `BLAKE2b-256(mini_secret || b"bittensor/ml-dsa-65")`. This binding limitation requires explicit review before production activation.

Expected real-circuit work is **roughly 6–12 engineer-months** with proof-system, cryptography, runtime and wallet expertise, followed by independent audits. Include exact cross-client vectors, adversarial circuit review, recursion/verifier audit, native/in-Wasm integration, benchmark/weight work, and spam testing. An audited circuit could take longer; this is not a delivery commitment.

## MEV Shield during Aura rotation

Schedule a Shield maintenance interval before rotating an Aura roster. Shield selects the author two slots ahead. `MevShield.NextKey` can first disappear two slots before activation. The new authority must author a block and announce its process’s ML-KEM key before that key can be advertised. Missed slots or a restarted validator can extend the interval.

Pause submissions that need confidentiality before the interval and use `--mev-shield` or `shielded=True` when resuming. At finalized heads, check `MevShield.AuthorKeys` for each new Aura identity and check `MevShield.NextKey` and `MevShield.NextKeyExpiresAt` across a full rotation. Resume once each upcoming author advertises a current key. After a PQ roster is scheduled, the SDK stops default-shielded registrations when the Shield key is missing and the CLI requires an explicit choice to send in the clear.

## GRANDPA justification wire formats

Within a single mixed GRANDPA authority set ID (containing both legacy Ed25519 and PQ voters), stored and gossiped justifications use two encodings depending on the precommits present in that specific commit (`GrandpaJustification::encode_with_legacy` / `decode_with_legacy`):

- **Legacy encoding**: when every signed precommit in the commit is classical Ed25519, each precommit encodes a raw 64-byte signature and raw 32-byte authority ID (byte-for-byte compatible with v498).
- **Tagged encoding**: when at least one signed precommit in the commit is PQ, every precommit uses standard derived enum SCALE encoding for `AuthoritySignature` and `PqAuthorityId`.

External light clients, warp-sync consumers, finality-proof verifiers, and indexers must accept both formats (attempting tagged decode and falling back to legacy decode, or vice versa as in `GrandpaJustification::decode_with_legacy`) even within the same set ID.

## Preconditions for any EC break or freeze

1. Freeze and PQ transaction support must be deployed, understood by every wallet/explorer, and exercised on a non-production network before it is needed.
2. Sudo, governance/triumvirate and recovery keys must migrate to usable PQ authorization, or be replaced by PQ-secured governance. Once `EcFrozen` is set, the ordinary `CheckPqBinding` extension rejects an EC-signed sudo envelope too: an operational freeze/unfreeze drill must first migrate Sudo (directly binding a single-key Sudo with `bind_sudo_pq_key`, or for a multisig Sudo binding/migrating at least `threshold` signers to non-ECC PQ keys and recording `DerivedAuthorities` via quorum-dispatched `register_derived` / `register_derived_sponsored`) and submit both `sudo(PqKeys::set_ec_frozen(true))` and `sudo(PqKeys::set_ec_frozen(false))` with PQ authorization. Aura/GRANDPA session signing is independent of account transactions: PQ Aura/GRANDPA consensus ships alongside `pallet-pq-keys` in this release, but remains dormant until rotated via `AdminUtils`, so operators must complete the validator PQ consensus rollout before any EC freeze.
3. Both Sr25519 and ordinary Substrate Ed25519 mnemonic/raw-seed keys can use the mini-secret proof path (including post-freeze ZK recovery); custody and institutional keys with custom derivation paths must migrate through an available proof or the EC fallback before freeze. Hotkeys, proxies, multisigs, contracts, EVM-linked accounts and offchain signers need separate audited migration plans.
4. Test block building, fee payment, nonce/era handling, staking, governance and recovery after binding and freeze. Ensure node operators and clients do not fall back to a native runtime without the PQ rules.
5. The freeze should not be enabled until validator continuity and governance recovery are demonstrated. Root itself must not become irrecoverably dependent on an EC account.

## REAL vs STUBBED

| Component | Status |
| --- | --- |
| Account binding storage, immutable addresses, events, reversible sudo/root freeze control, and root-only `governance_recover` (lost-seed, Safe/contract, and `EvmAlias` recovery) | Real prototype code; unaudited |
| ML-DSA-65 key parsing, signatures and deterministic ξ derivation | Real, using repository `fips204`; unaudited integration |
| Custom signature and runtime storage-backed PQ checking | Real prototype; requires end-to-end and consensus testing |
| Classical rejection and freeze extension | Real prototype; requires nested-call/origin review |
| EC fallback PQ-possession check | Real prototype |
| `MigrationProofVerifier` interface and public inputs | Real interface |
| `MockVerifier` | Test-only stub, never a production proof |
| `DisabledVerifier` | Fail-closed implementation retained for tests, but never selected by the production runtime |
| RISC Zero C-only circuit, local prover and in-Wasm no_std succinct verifier | Implemented and unconditionally active in the runtime; unaudited |
| Benchmarks, weights and block limits | FRAME benchmarks and local measured weights; not reference hardware, deployment requires reference measurements |
| BTCLI migration and EVM commands | Real client prototype; local-chain E2E coverage, no remote-network approval |
| Aura and GRANDPA post-quantum signing | Implemented in the pinned SDK and this runtime. Operators must validate their authority rotation and recovery procedures. |

## Upgrading existing derived PQ authorities

When upgrading a chain with pre-version-1 `HashedAccounts.DerivedAuthorities` records, the runtime rechecks the stored quorum evidence against each member’s permanent signature scheme. Until a record is verified, it cannot serve as a PQ-required proxy, owner, or parent. New registrations record verified status immediately.

`HashedAccounts.DerivedPqVerification` tracks one record per block in dependency-depth order. Each record has at most 100 direct dependencies. A pass ends with one additional block, and the runtime runs at most 16 passes. Pallet storage version 1 installs the scheme-aware authorization checks and the verification worker. An intervening runtime upgrade resumes at the saved cursor. A valid nested authority regains PQ-required authorization when its own pass sets `HashedAccounts.VerifiedDerivedPq`. Completion clears the cursor.

A quorum that depended on rolling P-384 stays ineligible until sufficient recorded members acquire permanent PQ bindings. After those members migrate, replay the existing `HashedAccounts.register_derived` registrations from the leaves toward the root. Each replay checks the immutable descriptor and restores an eligible quorum’s marker without reserving a second deposit.

## Owner decisions / open questions

- Is the complete RISC Zero pipeline independently acceptable as PQ-sound? Are recursive wrappers permitted?
- Owner decision (2026-12-04): RISC Zero only; verify in the Wasm runtime without a host function. Activate `Risc0Verifier` unconditionally on runtime upgrade; no production fallback to `DisabledVerifier`. Use a 256 KiB proof bound and four migrations per block; unsigned migrations pay no fee.
- What production weight, mempool admission policy and resubmission behavior are safe for unpaid proofs?
- Owner decision (2026-12-04): ML-DSA-65 is retained. Freeze is reversible and restricted to sudo/root governance; operational runbooks must cover both freezing and unfreezing.
- Owner decision (2026-12-04): derive PQ keys from the 32-byte Substrate mini secret, use the mini-secret sr25519 proof statement and 98-byte journal, and permit raw-seed migration.
- Can all clients support a 3.3 KiB signature, increased fees and changed metadata? Explicitly coordinate btcli/SDK, explorers, indexers, exchanges, Ledger and custody providers.
- Should migration permit delegated/hashed, proxy, multisig and hotkey accounts, and how are those ownership statements proved?
- Governance key replacement without permitting EC takeover is implemented via root-only `PqKeys::governance_recover(RecoveryTarget::{Native, H160}, PqScheme::{MlDsa65, SlhDsaShake128s}, pq_public)`; operational governance criteria and off-chain identity verification procedures still require policy sign-off before mainnet activation.

### Freeze, recovery and release policy

Root can enable and reverse the EC freeze. An existing V1 registration or in-place migration can spend using its verified rotating Sr25519 or Ed25519 commitment, including while the ordinary hashed-account switch is paused. First-use V1 registration through a signed spend and direct classical signatures remain blocked during freeze. Owner-proof migration accepts a V1 rotating destination or a supported conventional PQ commitment. P-384 commitment destinations remain blocked while frozen.

Root may replace a live native, H160, Safe or registered alias authorization, including outside a freeze, without an owner proof. Existing delegates remain subject to the runtime's protected-account filters. The configured Aura fee recipient retains its AccountId across coldkey swaps.

This PR targets its current main base. If release-500 ships first, reconcile its transaction version and signing fixtures before releasing this runtime.
