#!/usr/bin/python3 -SE
"""RUSTC_WRAPPER for jobs that start from a hydrated target/ and only read the
shared compiler cache.

The workspace crates such a job compiles are the ones its revision changed, and
their dependents. No other run has cached those, and sending them through sccache
costs time twice:
  - to list a crate's inputs, sccache first runs rustc an extra time, which
    repeats macro expansion (about 3 s for pallet-subtensor);
  - sccache returns rustc's output only once it has finished, so Cargo misses the
    early metadata notice and starts dependents only after code generation.
So they run rustc directly, with the same command line. Everything else keeps the
cache: registry and vendored crates, and builds outside target/ (which are not
hydrated).

Not a shell script: sh drops environment variables whose name is not an
identifier, such as the CARGO_BIN_EXE_node-subtensor that tests read.
"""

import os
import sys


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
    if changed:
        # rustc allocates with jemalloc; huge pages make it 4-7 % faster.
        os.environ["MALLOC_CONF"] = "thp:always,metadata_thp:always"
    else:
        command.insert(0, "sccache")
    os.execvp(command[0], command)


main()
