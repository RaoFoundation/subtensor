#!/usr/bin/env python3
"""Build only the runtime wasm packaged into the Rust SDK E2E localnet image.

usage: build-localnet-runtime-wasm.py [--out PATH]

The image boots the `local` chain from this wasm (SUBTENSOR_LOCALNET_RUNTIME_WASM),
so its features must stay exactly those of the published fast localnet:
pow-faucet, metadata-hash and fast-runtime. The node binary is built
separately with the target seed's own fast-runtime command.

The cargo command selects the node package too, so feature resolution, and
with it every compiler invocation the build script needs, is identical to the
full localnet build. build-node-reusing-base.py --wasm-only stops cargo once
node-subtensor-runtime's build script has produced the wasm. The PR image job
and the daily sccache warm job both run this script, so they compile the same
objects.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

CARGO = [
    "cargo",
    "build",
    "--locked",
    "--profile",
    "release",
    "--features",
    "pow-faucet metadata-hash fast-runtime",
    "--package",
    "node-subtensor",
    "--package",
    "node-subtensor-runtime",
]
BUILDER = Path(__file__).with_name("build-node-reusing-base.py")


def main() -> None:
    parser = argparse.ArgumentParser(usage=__doc__.splitlines()[2])
    parser.add_argument("--out", type=Path, help="copy the runtime wasm here")
    args = parser.parse_args()
    out = [] if args.out is None else ["--wasm-out", str(args.out)]
    command = [sys.executable, str(BUILDER), "--wasm-only", *out, "--", *CARGO]
    os.execv(sys.executable, command)


if __name__ == "__main__":
    main()
