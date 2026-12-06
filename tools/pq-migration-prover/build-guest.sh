#!/usr/bin/env bash
# Quick local-development build. This is NOT the canonical artifact: use
# reproducible-build.sh build/verify for the checked-in, auditable ELF.
set -euo pipefail

TOOLS=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
read -r EXPECTED_RUST < <(python3 - "$TOOLS/guest-build.toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as pins:
    print("rustc " + tomllib.load(pins)["rust"])
PY
)
export RUSTUP_TOOLCHAIN="${RISC0_RUST_TOOLCHAIN:-risc0}"
actual_rust=$(rustc +"$RUSTUP_TOOLCHAIN" --version)
[[ $actual_rust == "$EXPECTED_RUST" ]] || {
    printf 'install the pinned RISC Zero toolchain: expected %s, found %s\n' "$EXPECTED_RUST" "$actual_rust" >&2
    exit 1
}
cd "$TOOLS/guest"
R0_FLAGS=$'-C\x1fpasses=lower-atomic\x1f-C\x1flink-arg=-Ttext=0x00200800\x1f-C\x1flink-arg=--fatal-warnings\x1f-C\x1fpanic=abort\x1f--cfg\x1fgetrandom_backend="custom"'
export RISC0_FEATURE_bigint2=1
export CARGO_ENCODED_RUSTFLAGS="$R0_FLAGS"
cargo build --locked --workspace --release --target riscv32im-risc0-zkvm-elf
