# bittensor-core

The chain-defined compute core for Bittensor clients, as a single Python
extension module (`import bittensor_core`). Built from the bittensor monorepo
against the same crate revisions as the subtensor runtime itself.

What lives here (one rule): everything whose right answer is defined by the
chain — sp-core key primitives (sr25519/ed25519, SS58), keyfile
encryption/decryption, drand timelock encryption, ML-KEM-768, the SCALE
codec and runtime-metadata engine, extrinsic assembly, and the RFC-0078
merkleized-metadata digest. Product decisions (intents, policy, CLI UX,
transports) stay in the Python SDK.

This package replaces and supersedes `py-sp-core` and `bittensor-drand`.

## Install

```
pip install bittensor-core
```

Wheels ship for manylinux (x86_64, aarch64) and macOS (arm64, x86_64); the
sdist builds anywhere with a Rust toolchain.

Ledger support (`LedgerDevice`, HID) is compiled into every wheel. On Linux
the HID transport talks to hidraw directly (no libudev, no C), so the
manylinux wheels carry it too; you only need the usual
[udev rules](https://github.com/LedgerHQ/udev-rules) so the device is
accessible from userspace.

## Development

The Rust logic lives in the sibling `bittensor-core` crate; this crate is
bindings only. Build a development wheel from the repo root:

```
uvx maturin develop -m sdk/bittensor-core-py/Cargo.toml
```

## PQ migration keys

`PqMigrationKeypair.from_mnemonic(phrase, password=None)` and
`from_mini_secret(bytes)` derive the runtime-compatible ML-DSA-65 key. `save`
and `load` use the existing encrypted NaCl keyfile envelope; the file stores
only the derived PQ seed, public key and original bound address. `signer(address)`
returns a signer for the original `AccountId32` using wire signature version 3.
Pass that 32-byte account as `account=` to `Runtime.pq_signature_payload`. The
signed bytes are the fixed domain `bittensor/pq-keys/account-tx/v2`, the account,
and the full SCALE encoding of `(call, extensions, implicit)`, in that order.

Local receipt generation is **opt-in** via the `pq-prover` Cargo feature; published
and default wheels enable only `ledger` (`default = ["ledger"]`). Build with local
proving support from the repo root:

```bash
uvx maturin develop -m sdk/bittensor-core-py/Cargo.toml --features pq-prover
```

When built with `--features pq-prover`, the module exposes
`migrate_proof(mini_secret, pq_public, key_alg, genesis_hash, classical_scheme=0)`
(`key_alg`: `0` = P-384 rolling, `1` = ML-DSA-65; `classical_scheme`: `0` = Sr25519,
`1` = Ed25519) along with the Ledger and EVM seed-proof entry points. The pinned guest
ELFs under `sdk/bittensor-core/guests/*.elf` are checked-in reproducible artifacts, so
rebuilding guests under `tools/pq-migration-prover` is only required to reproduce or
modify them. All proving runs strictly in memory on the local CPU and performs no RPC
or submission.
