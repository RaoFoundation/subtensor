# Local mini-secret migration prover

This isolated tool reproduces the RISC Zero guest used by the runtime-enabled
`pallet-pq-keys/risc0-verifier`. It is not a Subtensor workspace member and performs no RPC,
extrinsic submission, deployment, or remote proving. Install the RISC Zero `risc0` Rust toolchain
and its `riscv32im-risc0-zkvm-elf` target, then build locally:

```sh
./build-guest.sh
```

The pinned C-only image ID is
`63f36e604d0d78d979c0554f66dc6caa65f4c69c58f7cbad154ee562e05143a7`. Reproduce it with
`cargo run --bin compute-image-id --
guest/target/riscv32im-risc0-zkvm-elf/release/pq-guest-r0`. The CLI, pallet constant, fixtures and
this README identify the same build. The guest uses RISC Zero `risc0-zkvm` 3.1.0, the lockfile
in `guest/Cargo.lock`, and the accelerator patch tags `sha2-v0.10.9-risczero.0`,
`curve25519-4.1.3-risczero.0`, and `v0.5.5-risczero.0`. `RISC0_FEATURE_bigint2=1` is mandatory.
The statement and guest contain only the mini-secret statement; PBKDF2 is host-only and ML-DSA key
generation is not in the circuit. The guest enables RISC Zero's supported `std` feature; runtime
receipt verification remains a separate strict no-std dependency of the pallet.

The CLI accepts a raw mini secret as 64 hex characters on stdin, or a mnemonic on stdin. Secrets
must not be passed as command-line arguments or written to logs. The mnemonic path uses an empty
password; this reference CLI has no password option.

```sh
pq-prover prove --mini-secret-stdin --pq-pubkey pq-public.bin --genesis <64-hex> --out proof.bin
pq-prover prove --mnemonic-stdin --pq-pubkey pq-public.bin --genesis <64-hex> --out proof.bin
```

The command builds a composite receipt, compresses it to a succinct receipt, verifies it, and writes
Borsh serialization to `--out`. It refuses a guest whose image ID differs from the pinned constant.
The PQ public key is supplied as a 1,952-byte public input. **Variant C does not perform ML-DSA key
generation in-circuit** and therefore does not prove the supplied key was derived from
`BLAKE2b-256(mini_secret || b"bittensor/ml-dsa-65")`. That stronger binding is remaining work.

The rebuilt C-only fixture receipt is 223,371 bytes (SHA-256
`64f69789a6f078234ac4ab390aa6f9801a6e0e17dc897939a385d37cb4752691`). Its capped local run
completed successfully in 1:51.63 wall time, including 29.31 seconds of host compilation, with
9,602,972 KiB peak RSS. Proving began with no `rustc` processes active. Runtime calldata, block-size,
execution weight, and malformed-input resource bounds need review before production deployment. The
runtime unconditionally selects `Risc0Verifier`; the optional pallet dependency feature is enabled
by its runtime dependency, not left as a production activation switch.
