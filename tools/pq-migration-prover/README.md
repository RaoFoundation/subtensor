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
`f4961242babdd54db5add0aa626d7a7fd752507e06de03302d22e50d532b01bc`.

To reproduce the shipped bytes or audit all pins:

```bash
./reproducible-build.sh verify --all
./check-guest-pins.sh
```

See [REPRODUCING.md](REPRODUCING.md) for versions, hashes, adding guests, and
security limitations. `build-guest.sh` remains a quick local-development build;
its `guest/target` output is not used by the SDK.

The statement proves the 98-byte journal:
`address | classical scheme | PQ scheme | BLAKE2b-256(pq_public) | genesis_hash`.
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
  risc0_verifies_fresh_core_receipt_and_rejects_wrong_genesis
```

Run only one local prover at a time under the host's memory limit. The runtime
unconditionally selects `Risc0Verifier`; the SDK's optional prover feature does
not change runtime activation or submit a transaction.
