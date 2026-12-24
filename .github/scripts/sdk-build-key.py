#!/usr/bin/env python3
"""Print the cache key of an SDK build that several jobs or runs reuse.

    sdk-build-key.py wheel|ts-package|ts-wasm [--list]

* ``wheel``: the bittensor-core wheel built from sdk/bittensor-core-py;
* ``ts-package``: the bittensor-ts package (native addon, JavaScript and wasm);
* ``ts-wasm``: the optimized wasm bundle inside that package.

The key hashes the git blob ids (``git ls-files -s``) of every tracked input
that can change the build or the checks that are part of it:

* each path package in the Cargo.lock dependency closure of the build's Rust
  packages (cargo records path packages without a ``source``),
* every ancestor Cargo.toml declaring a ``[workspace]`` those packages can
  inherit from, and any lib/build target path outside a package directory,
* Cargo.toml, Cargo.lock, rust-toolchain.toml, .cargo/config*, the files listed
  for the build in ``BUILDS`` (its workflow among them), and this script.

Each path package's ``tests/``, ``benches/`` and ``examples/`` directories are
excluded: Cargo compiles them only as separate test, bench and example
targets, never into the libraries these builds link.

Registry and git dependencies are pinned by Cargo.lock. The closure comes from
the lockfile rather than ``cargo metadata``: a full metadata resolve downloads
every registry crate (~1.8 GB, ~1 min on a cold runner), which would be paid
even on a cache hit. The lock graph ignores features and includes
dev-dependencies, so it is a superset of any feature set's build closure and
can only over-invalidate. A path package that cannot be mapped to exactly one
tracked manifest is an error, never a silent omission.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import subprocess
import sys
from pathlib import Path, PurePosixPath
from typing import NamedTuple

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from release_archive import (
    cargo_lock_closure,
    cargo_manifest_inputs,
    cargo_package_manifest,
    cargo_path_inside,
    load_toml_text,
)

SCHEMA = "sdk-build-key/1"
NON_LIBRARY_DIRS = ("tests", "benches", "examples")
COMMON_INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".github/scripts/sdk-build-key.py",
)


class Build(NamedTuple):
    key_prefix: str
    # Directories of the Rust packages it compiles, by package name.
    packages: dict[str, str]
    # Tracked files and directories it reads besides the Rust closure.
    inputs: tuple[str, ...]


BUILDS = {
    "wheel": Build(
        "bittensor-core-wheel-v1",
        {"bittensor-core-py": "sdk/bittensor-core-py"},
        (
            "sdk/bittensor-core-py/pyproject.toml",
            ".github/workflows/bittensor-core-wheel.yml",
            ".github/scripts/install-rust-toolchain.sh",
            ".github/scripts/install-tool.sh",
            ".github/scripts/release_archive.py",
            ".github/actions/rust-setup",
            ".github/scripts/deploy/sdk-build-requirements.txt",
        ),
    ),
    "ts-package": Build(
        "bittensor-ts-package-v1",
        {
            "bittensor-ts-native": "sdk/bittensor-ts/native",
            "bittensor-core-wasm": "sdk/bittensor-core-wasm",
        },
        (
            "sdk/bittensor-ts",
            "ts-tests/.nvmrc",
            # The policy catalog and binding parity checks compare with these.
            "sdk/python/bittensor/_policy_catalog.py",
            "sdk/python/tests/fixtures/golden.json",
            ".github/scripts/install-rust-toolchain.sh",
            ".github/scripts/install-tool.sh",
            ".github/scripts/release_archive.py",
            ".github/actions/rust-setup",
            ".github/actions/sccache-setup",
            ".github/workflows/bittensor-ts-e2e.yml",
        ),
    ),
    "ts-wasm": Build(
        "bittensor-ts-wasm-v2",
        {"bittensor-core-wasm": "sdk/bittensor-core-wasm"},
        (
            # Holds the wasm-pack command.
            "sdk/bittensor-ts/package.json",
            ".github/scripts/install-rust-toolchain.sh",
            ".github/scripts/install-tool.sh",
            ".github/scripts/release_archive.py",
            ".github/actions/rust-setup",
            ".github/actions/sccache-setup",
            ".github/workflows/bittensor-ts-e2e.yml",
        ),
    ),
}


def git(*args: str) -> str:
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def tracked_manifests() -> dict[str, dict]:
    manifests = {}
    for path in git("ls-files", "-z", "--", "Cargo.toml", "*/Cargo.toml").split("\0"):
        if path:
            manifests[path] = load_toml_text(Path(path).read_text(encoding="utf-8"))
    return manifests


def main() -> None:
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("build", choices=BUILDS)
    parser.add_argument("--list", action="store_true", help="describe the inputs on stderr")
    args = parser.parse_args()
    build = BUILDS[args.build]

    os.chdir(git("rev-parse", "--show-toplevel").strip())
    try:
        closure = cargo_lock_closure(load_toml_text(Path("Cargo.lock").read_text(encoding="utf-8")), build.packages)
        manifests = tracked_manifests()
    except ValueError as err:
        sys.exit(str(err))

    required = {*COMMON_INPUTS, *build.inputs}
    inputs = set(required)
    excluded: set[str] = set()
    path_packages = [p for p in closure if "source" not in p]
    for package in path_packages:
        try:
            manifest = cargo_package_manifest(package["name"], package["version"], manifests)
        except ValueError as err:
            sys.exit(str(err))
        inputs |= cargo_manifest_inputs(manifest, manifests)
        directory = os.path.dirname(manifest)
        if directory:
            excluded |= {f":(exclude){directory}/{name}" for name in NON_LIBRARY_DIRS}
    # Cargo reads config from the build directory's ancestors.
    for package_dir in map(PurePosixPath, build.packages.values()):
        for directory in (package_dir, *package_dir.parents):
            inputs.add(str(directory / ".cargo" / "config"))
            inputs.add(str(directory / ".cargo" / "config.toml"))

    listing = git("ls-files", "-s", "-z", "--", *sorted(inputs), *sorted(excluded))
    tracked = {entry.split("\t", 1)[1] for entry in listing.split("\0") if entry}
    missing = sorted(p for p in required if not any(cargo_path_inside(path, p) for path in tracked))
    if missing:
        sys.exit(f"required key inputs are not tracked: {missing}")

    digest = hashlib.sha256(f"{SCHEMA}\n".encode())
    digest.update(listing.encode())
    if args.list:
        print(
            f"{len(closure)} locked packages, {len(path_packages)} path packages, "
            f"{len(tracked)} tracked files; inputs:",
            file=sys.stderr,
        )
        for path in sorted(inputs):
            print(f"  {path}", file=sys.stderr)
    print(f"{build.key_prefix}-{digest.hexdigest()}")


if __name__ == "__main__":
    main()
