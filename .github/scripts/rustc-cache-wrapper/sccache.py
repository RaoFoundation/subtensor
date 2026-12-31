#!/usr/bin/python3 -SE
"""RUSTC_WRAPPER for jobs that start from a hydrated target/ and only read the
shared compiler cache, and for the seed builds that fill that target/.

rust-setup enables PR workspace optimizations (incremental compilation and
lto=off) for pull requests only — never for anything published, because those
flags change how workspace crates are optimized. Setting CI_SCCACHE_PR_WORKSPACE=0
disables all flag overrides and only skips sccache for path-mismatched crates.

The workspace crates a PR compiles are the ones its revision changed, and their
dependents. No other run has cached those, and sending them through sccache
costs time twice:
  - to list a crate's inputs, sccache first runs rustc an extra time, which
    repeats macro expansion (about 3 s for pallet-subtensor);
  - sccache returns rustc's output only once it has finished, so Cargo misses the
    early metadata notice and starts dependents only after code generation.
So they run rustc directly. Everything else keeps the cache: registry and vendored
crates, and builds outside target/ (which are not hydrated). When
CI_SCCACHE_SKIP_VENDOR=1 (checkout path differs from the seed's build root, so
crates inside the checkout have different Cargo metadata hashes and cannot hit
the shared cache), vendored Rust crates inside target/ — and workspace crates
when CI_SCCACHE_PR_WORKSPACE=0 — run rustc directly with Cargo's unmodified
flags while registry crates and C/C++ builds through the cc crate keep using
sccache.

Workspace crates also compile incrementally: the seed carries rustc's state of
main, so a job redoes only what its revision affects. The flags are added here
and not with CARGO_INCREMENTAL, because Cargo would apply that to vendored crates
too (sccache cannot cache those then, and their state is large) and record it in
its fingerprints. This way a seed without the state, or a job without this
wrapper, just compiles the changed crates from scratch.

ThinLTO between the code generation units of one native crate is off: it would
redo most of the units that incremental compilation just reused.

CI_INCREMENTAL=0 switches all of that off: changed crates then run rustc with
Cargo's own flags and ignore the seed's state. To switch it off for every job, set
the repository variable CI_INCREMENTAL to 0; workflows pass it on (composite
actions cannot read repository variables). It applies to runs started afterwards.

A build that wants only the runtime wasm (CI_WASM_ONLY, set by
build-node-reusing-base.py) stops cargo once it has it or cargo reports an error.
Native crates that cargo starts meanwhile would only take CPU time from it, so they
wait: nothing the wasm needs depends on them. Should that ever change, they compile
after WASM_ONLY_WAIT_SECONDS, and the build is slow but correct.

The file must be called sccache: the cc crate caches C and C++ through
RUSTC_WRAPPER only when it knows the program's name. Under another name every
rerun build script compiles its C++ from scratch, 15 minutes for risc0's.

Not a shell script: sh drops environment variables whose name is not an
identifier, such as the CARGO_BIN_EXE_node-subtensor that tests read.
"""

import os
import sys
import time

WASM_ONLY_WAIT_SECONDS = 300


def main() -> None:
    command = sys.argv[1:]
    workspace = os.environ["GITHUB_WORKSPACE"]
    package = os.environ.get("CARGO_MANIFEST_DIR", "")
    out_dir = ""
    if "--out-dir" in command:
        out_dir = command[command.index("--out-dir") + 1]
    in_workspace = (
        package == workspace or package.startswith(f"{workspace}/")
    ) and out_dir.startswith(f"{workspace}/target/")
    vendor = package.startswith(f"{workspace}/vendor/")
    pr_workspace = os.environ.get("CI_SCCACHE_PR_WORKSPACE") != "0"
    skip_vendor = os.environ.get("CI_SCCACHE_SKIP_VENDOR") == "1"
    changed = in_workspace and not vendor and pr_workspace
    if not changed:
        if not (in_workspace and skip_vendor):
            command.insert(0, "sccache")
    else:
        if (
            os.environ.get("CI_WASM_ONLY") == "1"
            and out_dir.endswith("/deps")
            and "/wbuild/" not in out_dir
            and "proc-macro" not in command
        ):
            time.sleep(WASM_ONLY_WAIT_SECONDS)
        # rustc allocates with jemalloc; huge pages make it 4-7 % faster.
        os.environ["MALLOC_CONF"] = "thp:always,metadata_thp:always"
        # Build scripts compile outside deps/.
        if os.environ.get("CI_INCREMENTAL") != "0" and out_dir.endswith("/deps"):
            if "wasm32" not in " ".join(command):
                command += ["-C", "lto=off"]
            state = f"{out_dir.removesuffix('/deps')}/incremental"
            command += ["-C", f"incremental={state}"]
    os.execvp(command[0], command)


main()
