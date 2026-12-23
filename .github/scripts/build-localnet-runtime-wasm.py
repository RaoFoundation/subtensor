#!/usr/bin/env python3
"""Build only the runtime wasm packaged into the Rust SDK E2E localnet image.

usage: build-localnet-runtime-wasm.py [--out PATH | --bundle DIR [--base-node ARTIFACT]]

The image boots the `local` chain from this wasm (SUBTENSOR_LOCALNET_RUNTIME_WASM),
so its features must stay exactly those of the published fast localnet:
pow-faucet, metadata-hash and fast-runtime. The node binary is built
separately with the target seed's own fast-runtime command.

The cargo command selects the node package too, so feature resolution, and
with it every compiler invocation the build script needs, is identical to the
full localnet build. build-node-reusing-base.py stops cargo once
node-subtensor-runtime's build script has produced the wasm. The PR job and the
daily sccache warm job both run this script, so they compile the same objects.

--out copies the wasm to PATH, for workflows that build their own node. --bundle
and --base-node are those of build-node-reusing-base.py. pow-faucet
adds a `faucet` call to the localnet runtime. No node is built with that feature,
neither the base node nor one built here when the base node cannot run the wasm.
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
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--out", metavar="PATH")
    target.add_argument("--bundle", metavar="DIR")
    parser.add_argument("--base-node", metavar="ARTIFACT", default="")
    args = parser.parse_args()
    mode = ["--wasm-only"]
    if args.out:
        mode += ["--wasm-out", args.out]
    if args.bundle:
        mode = ["--bundle", args.bundle, "--node-features", "fast-runtime"]
        mode += ["--feature-call", "faucet"]
        mode += ["--base-artifact", "node-subtensor-fast", "--base-node", args.base_node]
    os.execv(sys.executable, [sys.executable, str(BUILDER), *mode, "--", *CARGO])


if __name__ == "__main__":
    main()
