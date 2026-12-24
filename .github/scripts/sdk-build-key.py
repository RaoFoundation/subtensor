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
from collections import defaultdict
from collections.abc import Iterable
from pathlib import Path, PurePosixPath
from typing import NamedTuple

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from release_archive import load_toml_text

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


def lock_closure(lock: dict, roots: Iterable[str]) -> list[dict]:
    by_name: dict[str, list[dict]] = defaultdict(list)
    for package in lock["package"]:
        by_name[package["name"]].append(package)

    def lookup(spec: str) -> dict:
        # Cargo writes "name", "name version", or "name version (source)";
        # it omits the source when unambiguous and always for path packages.
        name, _, rest = spec.partition(" ")
        version, _, source = rest.partition(" ")
        candidates = by_name.get(name, [])
        if version:
            candidates = [p for p in candidates if p["version"] == version]
        if source:
            candidates = [p for p in candidates if p.get("source") == source.strip("()")]
        elif len(candidates) > 1:
            candidates = [p for p in candidates if "source" not in p]
        if len(candidates) != 1:
            sys.exit(f"Cargo.lock: cannot resolve dependency {spec!r} uniquely")
        return candidates[0]

    seen: dict[tuple, dict] = {}
    stack = [lookup(root) for root in roots]
    while stack:
        package = stack.pop()
        ident = (package["name"], package["version"], package.get("source"))
        if ident in seen:
            continue
        seen[ident] = package
        stack.extend(lookup(dep) for dep in package.get("dependencies", ()))
    return list(seen.values())


def tracked_manifests() -> dict[str, dict]:
    manifests = {}
    for path in git("ls-files", "-z", "--", "Cargo.toml", "*/Cargo.toml").split("\0"):
        if path:
            manifests[path] = load_toml_text(Path(path).read_text(encoding="utf-8"))
    return manifests


def package_manifest(name: str, version: str, manifests: dict[str, dict]) -> str:
    candidates = [
        path
        for path, manifest in manifests.items()
        if manifest.get("package", {}).get("name") == name
    ]
    if len(candidates) > 1:
        candidates = [
            path
            for path in candidates
            if manifests[path]["package"].get("version", "0.0.0") == version
        ]
    if len(candidates) != 1:
        sys.exit(
            f"path package {name} {version}: expected one tracked manifest, found {candidates}"
        )
    return candidates[0]


def inside(path: str, directory: str) -> bool:
    return directory == "" or path == directory or path.startswith(directory + "/")


def manifest_inputs(path: str, manifests: dict[str, dict]) -> set[str]:
    directory = os.path.dirname(path)
    inputs = {directory or "."}
    # Workspace inheritance (`x.workspace = true`) reads an ancestor manifest.
    parent = PurePosixPath(directory)
    while parent != PurePosixPath("."):
        parent = parent.parent
        candidate = str(parent / "Cargo.toml") if parent != PurePosixPath(".") else "Cargo.toml"
        if "workspace" in manifests.get(candidate, {}):
            inputs.add(candidate)
    manifest = manifests[path]
    package = manifest.get("package", {})
    explicit = [package.get("workspace")]
    explicit.append(package.get("build") if isinstance(package.get("build"), str) else None)
    explicit.append(manifest.get("lib", {}).get("path"))
    for relative in filter(None, explicit):
        target = os.path.normpath(os.path.join(directory, relative))
        if not inside(target, directory):
            inputs.add(target)
    return inputs


def main() -> None:
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("build", choices=BUILDS)
    parser.add_argument("--list", action="store_true", help="describe the inputs on stderr")
    args = parser.parse_args()
    build = BUILDS[args.build]

    os.chdir(git("rev-parse", "--show-toplevel").strip())
    closure = lock_closure(load_toml_text(Path("Cargo.lock").read_text(encoding="utf-8")), build.packages)
    manifests = tracked_manifests()

    required = {*COMMON_INPUTS, *build.inputs}
    inputs = set(required)
    excluded: set[str] = set()
    path_packages = [p for p in closure if "source" not in p]
    for package in path_packages:
        manifest = package_manifest(package["name"], package["version"], manifests)
        inputs |= manifest_inputs(manifest, manifests)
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
    missing = sorted(p for p in required if not any(inside(path, p) for path in tracked))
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
