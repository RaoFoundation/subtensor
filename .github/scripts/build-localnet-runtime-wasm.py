#!/usr/bin/env python3
"""Build only the runtime wasm packaged into the Rust SDK E2E localnet image.

usage: build-localnet-runtime-wasm.py [--out PATH]

The image boots the `local` chain from this wasm (SUBTENSOR_LOCALNET_RUNTIME_WASM),
so its features must stay exactly those of the published fast localnet:
pow-faucet, metadata-hash and fast-runtime. The node binary is built
separately with the target seed's own fast-runtime command.

The cargo command selects the node package too, so feature resolution, and
with it every compiler invocation the build script needs, is identical to the
full localnet build. Cargo is stopped as soon as node-subtensor-runtime's
build script has produced the wasm: the native runtime and node crates are
not needed. The PR image job and the daily sccache warm job both run this
script, so they compile the same objects.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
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
    "--message-format=json-render-diagnostics",
]
RUNTIME_PACKAGE = re.compile(r"(^|#)node-subtensor-runtime[@ ]")
WASM_INCLUDE = re.compile(
    r'pub const WASM_BINARY: Option<&\[u8\]> = Some\(include_bytes!\("([^"]+)"\)\);'
)
WASM_NAME = "node_subtensor_runtime.compact.compressed.wasm"


def runtime_out_dir() -> Path:
    """Run cargo until the runtime build script has run; return its OUT_DIR."""
    wrapper = os.environ.get("RUSTC_WRAPPER", "")
    if Path(wrapper).name == "sccache":
        # Start the server outside cargo's process group so stopping cargo
        # leaves it alive for the cache report.
        subprocess.run([wrapper, "--start-server"], capture_output=True, check=False)

    process = subprocess.Popen(
        CARGO, stdout=subprocess.PIPE, text=True, start_new_session=True
    )
    assert process.stdout is not None
    out_dir = None
    for line in process.stdout:
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if message.get("reason") == "build-script-executed" and RUNTIME_PACKAGE.search(
            message.get("package_id", "")
        ):
            out_dir = Path(message["out_dir"])
            break

    if out_dir is not None and process.poll() is None:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=60)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
    process.wait()
    process.stdout.close()

    if out_dir is None:
        if process.returncode != 0:
            raise SystemExit(process.returncode)
        raise SystemExit("cargo finished without running the runtime build script")
    return out_dir


def main() -> int:
    parser = argparse.ArgumentParser(usage=__doc__.splitlines()[2])
    parser.add_argument("--out", type=Path, help="copy the runtime wasm here")
    args = parser.parse_args()

    wasm_binary = runtime_out_dir() / "wasm_binary.rs"
    match = WASM_INCLUDE.search(wasm_binary.read_text(encoding="utf-8"))
    if match is None:
        raise SystemExit(f"no runtime wasm recorded in {wasm_binary}")
    wasm = Path(match.group(1))
    if wasm.name != WASM_NAME or not wasm.is_file():
        raise SystemExit(f"unexpected runtime wasm {wasm}")
    print(f"runtime wasm: {wasm}", flush=True)

    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(wasm, args.out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
