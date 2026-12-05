#!/usr/bin/env bash
# Quick local-development build. This is NOT the canonical artifact: use
# reproducible-build.sh build/verify for the checked-in, auditable ELF.
set -euo pipefail

cd "$(dirname "$0")/guest"
R0_FLAGS=$'-C\x1fpasses=lower-atomic\x1f-C\x1flink-arg=-Ttext=0x00200800\x1f-C\x1flink-arg=--fatal-warnings\x1f-C\x1fpanic=abort\x1f--cfg\x1fgetrandom_backend="custom"'
export RUSTUP_TOOLCHAIN=risc0
export RISC0_FEATURE_bigint2=1
export CARGO_ENCODED_RUSTFLAGS="$R0_FLAGS"
cargo build --locked --workspace --release --target riscv32im-risc0-zkvm-elf
