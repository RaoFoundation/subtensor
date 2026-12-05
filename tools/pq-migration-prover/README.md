# PQ migration guest and statement sources

This directory contains only the reproducible RISC Zero guest build inputs for
`sdk/bittensor-core`'s optional host-only `pq-prover` feature. The client API is
`bittensor_core::pq_prover::migrate_proof`; there is no standalone prover CLI.
No RPC, extrinsic submission, deployment, or remote proving is performed.

Install the RISC Zero `risc0` Rust toolchain and its
`riscv32im-risc0-zkvm-elf` target, then rebuild the guest:

```bash
./build-guest.sh
```

The core loads `guest/target/riscv32im-risc0-zkvm-elf/release/pq-guest-r0`, wraps
it with the same v1 compatibility ELF as the original host harness, and refuses
to prove unless the computed image ID matches the runtime's
`RISC0_MIGRATION_IMAGE_ID`:
`63f36e604d0d78d979c0554f66dc6caa65f4c69c58f7cbad154ee562e05143a7`.

The same build also produces `pq-ledger-guest-r0` and `pq-evm-guest-r0`. The
Ledger guest uses the Zondax/Polkadot generic app BIP32-Ed25519 derivation (not
SLIP-10) at `m/44'/354'/account'/0'/index'`; the EVM guest uses standard BIP32
secp256k1 with hardened and non-hardened components, at most eight components.
Both take the 64-byte standard BIP-39 seed and SCALE-encoded path as private
witnesses. Their committed journals use statement byte `2` for Ledger and `0x10`
for EVM, with a 20-byte EVM address in place of the 32-byte account address. The
native helpers derive PQ ξ from that same seed, path, and a separate domain,
never from a classical leaf key. The prover checks the supplied target address
before loading the guest; an incorrect seed/path/address aborts the guest and
produces no receipt. See `BENCH-seed-proofs.md` for journal bytes, image IDs,
vectors, and local measurements.


The C-only statement proves the 98-byte journal:
`address | classical scheme | PQ scheme | BLAKE2b-256(pq_public) | genesis_hash`.
Its private witness is the 32-byte mini secret. Mnemonic parsing and Substrate
PBKDF2 happen only in the client key-derivation API. The guest does not derive
the ML-DSA key: it commits to the supplied public key by hash. This limitation
requires review before production activation.

To prove for the committed fixture mini secret and verify the resulting Borsh
succinct receipt through the pallet verifier:

```bash
cargo test -p bittensor-core --features pq-prover \
  fixture_mini_secret_receipt_passes_runtime_verifier -- --ignored --nocapture
```

Run only one local prover at a time under the host's memory limit. The original
fixture receipt is 223,371 bytes (SHA-256
`64f69789a6f078234ac4ab390aa6f9801a6e0e17dc897939a385d37cb4752691`).
The runtime unconditionally selects `Risc0Verifier`; the SDK's optional prover
feature does not change runtime activation or submit a transaction.
