# PQ migration guest and statement sources

This directory contains the reproducible RISC Zero guest build inputs for
`sdk/bittensor-core`'s optional host-only `pq-prover` feature. The client API is
`bittensor_core::pq_prover::migrate_proof`; there is no standalone prover CLI.
No RPC, extrinsic submission, deployment, or remote proving is performed.

The core ships the Docker-built `pq-guest-r0` ELF under
`sdk/bittensor-core/guests`. A clean SDK installation does **not** need a local
guest build or RISC Zero toolchain. The core wraps that ELF once with the v1
compatibility kernel and refuses to prove unless its computed image ID matches
`RISC0_MIGRATION_IMAGE_ID`:
`c33151b70012df873340fae01cd7be808f8e804d9153eeb9be4fb7a34657ea70`.

To reproduce the shipped bytes or audit all pins:

```bash
./reproducible-build.sh verify --all
./check-guest-pins.sh
```

See [REPRODUCING.md](REPRODUCING.md) for versions, hashes, adding guests, and
security limitations. `build-guest.sh` remains a quick local-development build;
its `guest/target` output is not used by the SDK.

The reproducible registry also produces `pq-ledger-guest-r0` and `pq-evm-guest-r0`. The
Ledger guest uses the Zondax/Polkadot generic app BIP32-Ed25519 derivation (not
SLIP-10) at `m/44'/354'/account'/0'/index'`; the EVM guest uses standard BIP32
secp256k1 with hardened and non-hardened components, at most eight components.
Both take the 64-byte standard BIP-39 seed and packed little-endian `u32` path
bytes (4 bytes per component; host PQ-seed derivation separately uses
`scale_path`) as private witnesses. Their committed journals use statement byte `2` for Ledger and `0x10`
for EVM, with a 20-byte EVM address in place of the 32-byte account address. The
native helpers derive PQ ξ from that same seed, path, and a separate domain,
never from a classical leaf key. The prover checks the supplied target address
before loading the guest; an incorrect seed/path/address aborts the guest and
produces no receipt. Seed guests commit the algorithm-tagged key commitment but do not prove its
derivation. See `BENCH-seed-proofs.md` for journal bytes, image IDs, vectors,
and local measurements.

The C-only statement proves the 98-byte journal:
`address | classical scheme | key algorithm | commitment hash | genesis_hash`.
The commitment is `BLAKE2b-256("bittensor/pq-keys/commitment/v1" || alg_byte || public)`.
Its private witness is the 32-byte mini secret. Mnemonic parsing and Substrate
PBKDF2 happen only in the client key-derivation API. The guest does not derive
the ML-DSA key: it commits to the supplied public key by hash. This limitation
requires review before production activation.

To produce a fresh receipt and verify it through the pallet verifier:

```bash
export PQ_RECEIPT_PATH=/tmp/pq-receipt.borsh
export PQ_JOURNAL_PATH=/tmp/pq-journal.bin
cargo test -p bittensor-core --features pq-prover \
  fixture_mini_secret_receipt_passes_host_verifier -- --ignored --nocapture
cargo test -p pallet-pq-keys --features risc0-verifier \
  risc0_verifies_fresh_core_receipt_and_rejects_wrong_genesis -- --ignored --nocapture
```

Run only one local prover at a time under the host's memory limit. The runtime
selects `Risc0Verifier` but currently disables all proof-based migration calls
while the 3.2 upgrade is reviewed. The SDK's optional prover feature does not
change runtime activation or submit a transaction.
