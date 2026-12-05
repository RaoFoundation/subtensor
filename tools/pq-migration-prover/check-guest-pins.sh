#!/usr/bin/env bash
# Lightweight pin audit: no guest toolchain or prover is needed.
set -euo pipefail
HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
if [[ $# -ne 0 ]]; then
  echo "usage: $0" >&2
  exit 2
fi
exec python3 "$HERE/check-guest-pins.py"
