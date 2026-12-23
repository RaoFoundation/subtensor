#!/usr/bin/env python3
"""Build a node and its runtime wasm, reusing the base commit's node if it can run the wasm.

usage: build-node-reusing-base.py --wasm-only [--wasm-out PATH] -- cargo build ...
       build-node-reusing-base.py --bundle DIR [--base-artifact NAME --base-node ARTIFACT]
           [--node-features FEATURES [--feature-call NAME]] -- cargo build ...

With --wasm-only it stops cargo as soon as node-subtensor-runtime's build
script has produced the runtime wasm, and builds neither the native runtime
crate nor the node. Name the node package in the cargo command so the native
dependencies keep the feature set of the node build (and of the hydrated
target directory) instead of the runtime crate's narrower one. It fails, with
no fallback build, unless the build script recorded the compact compressed
wasm; --wasm-out copies that file to PATH. Do not pass cargo -q: it hides the
message that tells this script about a failed build.

With --bundle it fills DIR with what the jobs that run the node need: the wasm
at DIR/wbuild/node-subtensor-runtime/ and the node at DIR/node-subtensor.
Without --base-node it runs the cargo command unchanged and takes both from it.

--base-node (from find-base-node-artifact.sh) names the base commit's node, which
is downloaded while the wasm compiles. The cargo command stays the same, so every
compiler invocation keeps its sccache key, but it stops like --wasm-only does;
that skips the native runtime crate, the node crate and the final link.
verify-base-node-runtime.py then proves the base node can run the new wasm. If it
can, DIR gets no node: every job takes that same base node with
fetch-base-node.sh. On any failure the node is built from this revision and put
in DIR, so the jobs never test a weaker artifact than before.

--node-features is for a cargo command whose wasm runs on a node built without
that command's features. DIR then holds the wasm directly, and a node (built with
FEATURES, which may be empty) only if the base node cannot run it. Without
--base-node another job builds the node.

The runtime build script writes the wasm of every feature set to the same
directory, target/<profile>/wbuild, so a hydrated target directory holds only the
last one built and Cargo reruns the script (and rebuilds the native runtime and
the node on top) for all others, even when no runtime source changed. The
seed therefore also keeps each feature set's files in
wbuild-variants/<features>; the matching set is put in place before cargo runs.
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
import tempfile
import threading
import time
from pathlib import Path
from typing import IO

RUNTIME_PACKAGE = re.compile(r"(^|#)node-subtensor-runtime[@ ]")
WASM_INCLUDE = re.compile(
    r'pub const WASM_BINARY: Option<&\[u8\]> = Some\(include_bytes!\("([^"]+)"\)\);'
)
VERIFIER = Path(__file__).with_name("verify-base-node-runtime.py")
FETCHER = Path(__file__).with_name("fetch-base-node.sh")
RUNTIME_WASM_NAME = "node_subtensor_runtime.compact.compressed.wasm"
WASM_DIRECTORY = Path("wbuild/node-subtensor-runtime")


def notice(level: str, message: str) -> None:
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print(f"::{level}::{message}", flush=True)
    else:
        print(f"{level}: {message}", flush=True)


def append(env_name: str, text: str) -> None:
    path = os.environ.get(env_name)
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(text)


def option(cargo: list[str], name: str, default: str = "") -> str:
    """The value of a cargo option given as `--name value` or `--name=value`."""
    for index, argument in enumerate(cargo):
        if argument == name:
            return cargo[index + 1]
        if argument.startswith(f"{name}="):
            return argument.partition("=")[2]
    return default


def profile_directory(cargo: list[str]) -> str:
    return "release" if "--release" in cargo else option(cargo, "--profile")


def restore_runtime_variant(cargo: list[str]) -> None:
    """Put the seed's wasm files for this feature set where cargo expects them."""
    profile = profile_directory(cargo)
    features = sorted(option(cargo, "--features").replace(",", " ").split())
    output = Path("target", profile)
    variant = output / "wbuild-variants" / ("+".join(features) or "default")
    if not profile or not variant.is_dir():
        return
    # Cargo compares modification times, so they must survive the copy.
    shutil.copytree(variant, output / "wbuild", dirs_exist_ok=True)


def full_build(cargo: list[str]) -> None:
    started = time.monotonic()
    code = subprocess.run(cargo, check=False).returncode
    if code != 0:
        raise SystemExit(code)
    append(
        "GITHUB_STEP_SUMMARY",
        f"### Node binary\n- Built from this revision in {time.monotonic() - started:.0f}s\n",
    )


def build_runtime_wasm(cargo: list[str]) -> Path | None:
    """Run cargo until the runtime build script finishes; return the wasm path."""
    if os.environ.get("RUSTC_WRAPPER"):
        # Start the server outside cargo's process group so stopping cargo
        # leaves it alive for the cache report.
        subprocess.run(["sccache", "--start-server"], capture_output=True, check=False)

    process = subprocess.Popen(
        [*cargo, "--message-format=json-render-diagnostics"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
        # Keeps native crates from competing with the wasm; see
        # rustc-cache-wrapper/sccache.py.
        env={**os.environ, "CI_WASM_ONLY": "1"},
    )
    out_dir = None
    assert process.stdout is not None and process.stderr is not None

    def relay_errors(errors: IO[str]) -> None:
        for line in errors:
            print(line, end="", file=sys.stderr, flush=True)
            # Cargo has printed the error and now waits for the jobs that still
            # run. Those are the native crates, which sleep for minutes.
            if "build failed, waiting for other jobs to finish" in line:
                os.killpg(process.pid, signal.SIGTERM)

    relay = threading.Thread(target=relay_errors, args=(process.stderr,), daemon=True)
    relay.start()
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
    relay.join(timeout=10)
    process.stdout.close()

    if out_dir is None:
        if process.returncode != 0:
            # Negative if it was stopped above; 101 is cargo's own status then.
            raise SystemExit(process.returncode if process.returncode > 0 else 101)
        notice("warning", "cargo finished without reporting the runtime build script")
        return None
    match = WASM_INCLUDE.search(
        (out_dir / "wasm_binary.rs").read_text(encoding="utf-8")
    )
    if match is None:
        notice("warning", f"no runtime wasm recorded in {out_dir / 'wasm_binary.rs'}")
        return None
    wasm = Path(match.group(1))
    return wasm if wasm.is_file() else None


def wasm_only(cargo: list[str]) -> Path:
    started = time.monotonic()
    wasm = build_runtime_wasm(cargo)
    if wasm is None or wasm.name != RUNTIME_WASM_NAME:
        notice("error", f"cargo did not produce {RUNTIME_WASM_NAME} (recorded: {wasm})")
        raise SystemExit(1)
    append(
        "GITHUB_STEP_SUMMARY",
        f"### Runtime wasm\n- Built in {time.monotonic() - started:.0f}s ({wasm})\n",
    )
    return wasm


def base_node_runs(node: Path, wasm: Path, feature_call: str | None) -> bool:
    command = [sys.executable, str(VERIFIER), "--node", str(node), "--wasm", str(wasm)]
    if feature_call:
        command += ["--feature-call", feature_call]
    return subprocess.run(command, check=False).returncode == 0


def bundle(args: argparse.Namespace, cargo: list[str], token: str) -> None:
    separate_node = args.node_features is not None
    wasm_out = args.bundle / ("" if separate_node else WASM_DIRECTORY)
    shutil.rmtree(args.bundle, ignore_errors=True)
    wasm_out.mkdir(parents=True)
    output = Path("target", profile_directory(cargo))
    node_cargo = cargo
    if separate_node:
        node_cargo = ["cargo", "build", "--profile", output.name, "-p", "node-subtensor"]
        if args.node_features:
            node_cargo[4:4] = ["--features", args.node_features]

    if args.base_node:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory, "node")
            fetch = subprocess.Popen(
                [str(FETCHER), args.base_artifact, args.base_node, str(base)],
                env={**os.environ, "GH_TOKEN": token},
            )
            shutil.copy(wasm_only(cargo), wasm_out)
            if fetch.wait() == 0 and base_node_runs(
                base / "node-subtensor", wasm_out / RUNTIME_WASM_NAME, args.feature_call
            ):
                append(
                    "GITHUB_STEP_SUMMARY",
                    "### Node binary\n- The base commit's node, verified with this wasm\n",
                )
                return
        notice(
            "warning",
            "the base node cannot stand in for this revision; building the node",
        )
    elif separate_node:
        shutil.copy(wasm_only(cargo), wasm_out)
        return

    full_build(node_cargo)
    shutil.copy(output / "node-subtensor", args.bundle)
    if not separate_node:
        shutil.copy(output / WASM_DIRECTORY / RUNTIME_WASM_NAME, wasm_out)


def main() -> int:
    parser = argparse.ArgumentParser(
        usage=__doc__[__doc__.index("usage: ") + 7 : __doc__.index("With --wasm-only")]
    )
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--wasm-only", action="store_true")
    target.add_argument("--bundle", type=Path, metavar="DIR")
    parser.add_argument("--wasm-out", type=Path, metavar="PATH")
    parser.add_argument("--base-artifact", metavar="NAME")
    parser.add_argument("--base-node", metavar="ARTIFACT", help="may be empty")
    parser.add_argument("--node-features", metavar="FEATURES")
    parser.add_argument("--feature-call", metavar="NAME")
    parser.add_argument("cargo", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    cargo = args.cargo[1:] if args.cargo[:1] == ["--"] else args.cargo
    if not cargo or cargo[0] != "cargo":
        parser.error("expected `-- cargo ...`")
    if args.wasm_only and (args.base_node or args.node_features is not None):
        parser.error("--base-node and --node-features need --bundle")
    if args.bundle and args.wasm_out:
        parser.error("--wasm-out needs --wasm-only")
    if args.base_node and not args.base_artifact:
        parser.error("--base-node needs --base-artifact")
    # Only the download needs it, not the code that cargo compiles and runs.
    token = os.environ.pop("GH_TOKEN", "")
    restore_runtime_variant(cargo)

    if args.bundle:
        bundle(args, cargo, token)
        return 0
    wasm = wasm_only(cargo)
    if args.wasm_out is not None:
        args.wasm_out.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(wasm, args.wasm_out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
