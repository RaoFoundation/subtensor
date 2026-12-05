# Reproducing shipped PQ guests

The SDK ships a Docker-built plain user ELF; it does not load `guest/target` or
require a RISC Zero toolchain when proving. The registry is `guests.toml`, and
`guest-build.toml` pins the toolchain and builder image.

## Prerequisites

- Linux with Docker daemon access (the local-only Ubuntu `docker.io` package is
  sufficient; no TCP listener is needed).
- Rust/Cargo and Python 3.11+ for the image-ID and pin checks. These compile
  `risc0-binfmt` and `risc0-zkos-v1compat`, not a prover or guest toolchain.
- Network access on the first build to pull the builder and locked crates.

Rebuild one guest, or all registered guests, and compare its bytes with the
checked-in artifact:

```bash
tools/pq-migration-prover/reproducible-build.sh verify pq-guest-r0
tools/pq-migration-prover/reproducible-build.sh verify --all
tools/pq-migration-prover/check-guest-pins.sh
```

`verify` is read-only apart from writing the rebuilt copy under `target/pq-guests`:
any mismatch fails and names the guest. `check` verifies
the embedded hash, computed image ID, SDK constant, and runtime source constant
without a Docker build. A new guest starts with `PENDING` hash/ID fields and can
be initialized using `build <name>`; otherwise `build` also refuses drift rather
than silently changing security pins. Review a changed guest, then update its
artifact, manifest, runtime pin, SDK pin, and receipt fixtures together.

## Canonical mini-secret guest

- crate: `guest`, binary/embedded file: `pq-guest-r0.elf`
- SDK artifact: `sdk/bittensor-core/guests/pq-guest-r0.elf`
- builder: `risczero/risc0-guest-builder:r0.1.97.0`
- builder digest: `sha256:7ae0a27fa72b10fb5c1066005bd949ae43dc4ead8a284f2d6572b99c82ab4468`
- RISC Zero: 3.1.0; `risc0-build` 3.0.7; `cargo-risczero` 3.1.0
- Rust: `1.97.0-dev (e638c6cfe 2026-07-15)`
- image ID: `533b087dc6ce9343d211623eb9e0bc82a330791479f1fdd321df19b2e8c41acc`
- ELF SHA-256: `f560bd32121c80850da0c0a36f5f56d67b5787f8827ea26e5a8721391e1de4ed`

The Docker output is a **plain user ELF**, not an encoded `ProgramBinary`. The
builder strips `.symtab` and `.strtab` with its pinned RISC-V binutils because
Cargo workspace membership changes those non-loaded symbol names. Loaded guest
code/data and RISC Zero image IDs must be reproducible across workspace layouts.
`bittensor_core::pq_guest::migration_program_binary` wraps it once with
`risc0_zkos_v1compat::V1COMPAT_ELF`, exactly as the old local-ELF loader did.
The ID commits to that wrapped program.

## Reading and comparing the chain pin

The runtime's byte-array constants are declared in `pallets/pq-keys/src/risc0.rs`
(behind `risc0-verifier`) and re-exported by `proof.rs`. They are currently Rust
constant, **not** a `#[pallet::constant]` metadata value and not exposed through
a runtime API. Consequently it cannot be queried directly from node metadata or
an RPC. Audit the exact runtime source commit/release artifact instead. Adding a
metadata/runtime API would be a separate runtime API change and is intentionally
left out here.

For a local ELF, compute the same wrapped ID using:

```bash
cargo run --locked --manifest-path tools/pq-migration-prover/image-id/Cargo.toml -- \
  --wrap /path/to/pq-guest-r0
```

Compare both reported values with `guests.toml`; the check script additionally
compares the runtime and SDK pins. The `pq-guest-reproducibility` CI workflow
rebuilds the canonical bytes when guest sources, artifacts, or the runtime pin
change.

## Adding another guest

1. Add its crate and a `[[guest]]` row: name, crate directory, output filename,
   SDK artifact path, whether it is already a ProgramBinary, SHA-256, image ID,
   and runtime constant name. Use `package.metadata.pq-reproducible.lockfile`
   when the crate shares the guest workspace lockfile.
2. Extend `pq_guest.rs` with its `include_bytes!` and wrapper/ID check. Keep the
   runtime and SDK pin names aligned with the manifest.
3. Extend `check-guest-pins.py` if the additional guest uses a different runtime
   source file (all current constants are declared in `risc0.rs`).
4. Run `build <name>` for initial `PENDING` fields, review the pins and fixture
   receipts, then require `verify --all` and `check-guest-pins.sh`.

`build-guest.sh` remains an optional, quick **local-development** build. Its
output is not shipped and is not the canonical artifact.

## What reproducibility proves—and does not

A byte-identical rebuild establishes that reviewed sources, the lockfile, build
flags, and pinned builder produce the shipped ELF, whose wrapped image ID is the
one accepted by the runtime. It makes artifact/source substitution detectable
without trusting a developer's filesystem.

It does **not** prove the statement or guest logic correct, audit every compiler
and dependency for malicious behavior, establish safety of activating PQ
migration, or validate a receipt for a different statement/genesis. Independent
review and receipt/runtime tests remain necessary. The guest commits the PQ
public key by hash; it does not derive the ML-DSA key, and that limitation still
requires review before production activation.
