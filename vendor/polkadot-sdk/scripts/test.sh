#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/ci-package-excludes.sh"

export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-always}"
export RUST_BACKTRACE="${RUST_BACKTRACE:-full}"
export RUSTFLAGS="${RUSTFLAGS:--Cdebug-assertions=y}"

echo "RUSTFLAGS=${RUSTFLAGS}"
echo

cargo nextest run --release --workspace --no-fail-fast \
	"${CI_PACKAGE_EXCLUDES[@]}" \
	"$@"
