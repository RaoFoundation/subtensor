#!/usr/bin/python3 -SE
"""RUSTC_WRAPPER for jobs that start from a hydrated target/ and only read the
shared compiler cache, and for the seed builds that fill that target/.

rust-setup enables it for pull requests only. Never use it for anything published:
it changes how the workspace crates are optimized.

The workspace crates such a job compiles are the ones its revision changed, and
their dependents. No other run has cached those, and sending them through sccache
costs time twice:
  - to list a crate's inputs, sccache first runs rustc an extra time, which
    repeats macro expansion (about 3 s for pallet-subtensor);
  - sccache returns rustc's output only once it has finished, so Cargo misses the
    early metadata notice and starts dependents only after code generation.
So they run rustc directly. Everything else keeps the cache: registry and vendored
crates, and builds outside target/ (which are not hydrated).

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
    changed = (
        package.startswith(f"{workspace}/")
        and not package.startswith(f"{workspace}/vendor/")
        and out_dir.startswith(f"{workspace}/target/")
    )
    if not changed:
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
