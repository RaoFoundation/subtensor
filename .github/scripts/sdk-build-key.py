#!/usr/bin/env python3
"""Print the cache key of an SDK build that several jobs or runs reuse.

    sdk-build-key.py wheel|ts-package|ts-wasm [--list]

* ``wheel``: the bittensor-core wheel built from sdk/bittensor-core-py;
* ``ts-package``: the bittensor-ts package (native addon, JavaScript and wasm);
* ``ts-wasm``: the optimized wasm bundle inside that package.

The key hashes the git blob ids (``git ls-files -s``) of every tracked input
that can change the build or the checks that are part of it, plus the resolved
Cargo.lock entries of the build's non-dev dependency closure:

* each path package in the non-dev dependency closure of the build's Rust
  packages (cargo records path packages without a ``source``),
* every ancestor Cargo.toml declaring a ``[workspace]`` those packages can
  inherit from, and any lib/build target path outside a package directory,
* the resolved Cargo.lock metadata (name, version, source, checksum and
  included dependency edges) of every package in that closure,
* Cargo.toml, rust-toolchain.toml, .cargo/config*, the files listed for the
  build in ``BUILDS`` (its workflow among them), and this script.

Each path package's ``tests/``, ``benches/`` and ``examples/`` directories are
excluded: Cargo compiles them only as separate test, bench and example
targets, never into the libraries these builds link. For the same reason,
dependencies declared only in ``[dev-dependencies]`` (or
``[target.*.dev-dependencies]``) of path packages are excluded from the
closure, and unrelated ``Cargo.lock`` entries outside the closure are ignored.

The closure comes from the lockfile and tracked manifests rather than
``cargo metadata``: a full metadata resolve downloads every registry crate
(~1.8 GB, ~1 min on a cold runner), which would be paid even on a cache hit.
Features are still ignored (every optional normal/build dependency is kept),
so the closure is a superset of any feature set's build closure and can only
over-invalidate. Any path package that cannot be mapped to a single tracked
manifest, or any Cargo.lock dependency of a path package that is not accounted
for by its manifest, is an error — never a silent omission.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tomllib
from collections import defaultdict
from collections.abc import Iterable
from pathlib import PurePosixPath
from typing import NamedTuple

SCHEMA = "sdk-build-key/2"
NON_LIBRARY_DIRS = ("tests", "benches", "examples")
COMMON_INPUTS = (
    "Cargo.toml",
    "rust-toolchain.toml",
    ".github/scripts/sdk-build-key.py",
)
NON_DEV_DEP_SECTIONS = ("dependencies", "build-dependencies", "build_dependencies")
DEV_DEP_SECTIONS = ("dev-dependencies", "dev_dependencies")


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
            ".github/scripts/install-tool.sh",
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
            ".github/scripts/install-tool.sh",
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
            ".github/scripts/install-tool.sh",
            ".github/actions/rust-setup",
            ".github/actions/sccache-setup",
            ".github/workflows/bittensor-ts-e2e.yml",
        ),
    ),
}

PackageIdent = tuple[str, str, str | None]


def git(*args: str) -> str:
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def read_tracked_blobs(*patterns: str) -> dict[str, bytes]:
    """Read tracked files directly from the git index via ``git cat-file``.

    Reading from the index keeps manifest parsing aligned with ``git ls-files -s``
    and works even in sparse checkouts where not every ``Cargo.toml`` is on disk.
    """
    listing = git("ls-files", "-s", "-z", "--", *patterns)
    entries: list[tuple[str, str]] = []
    for record in listing.split("\0"):
        if not record:
            continue
        meta, path = record.split("\t", 1)
        _mode, sha, stage = meta.split(" ")
        if stage != "0":
            sys.exit(f"git index has unmerged entry for {path!r} (stage {stage})")
        entries.append((sha, path))
    if not entries:
        return {}

    batch = subprocess.run(
        ["git", "cat-file", "--batch"],
        input="".join(f"{sha}\n" for sha, _ in entries).encode(),
        check=True,
        capture_output=True,
    ).stdout
    blobs: dict[str, bytes] = {}
    pos = 0
    for sha, path in entries:
        nl = batch.index(b"\n", pos)
        header = batch[pos:nl].decode()
        parts = header.split(" ")
        if len(parts) != 3 or parts[1] != "blob":
            sys.exit(f"git cat-file failed for {path!r} ({sha}): {header!r}")
        size = int(parts[2])
        blobs[path] = batch[nl + 1 : nl + 1 + size]
        pos = nl + 1 + size + 1
    return blobs


def tracked_manifests() -> dict[str, dict]:
    blobs = read_tracked_blobs("Cargo.toml", "*/Cargo.toml")
    return {path: tomllib.loads(content.decode("utf-8")) for path, content in blobs.items()}


def tracked_lockfile() -> dict:
    blobs = read_tracked_blobs("Cargo.lock")
    if "Cargo.lock" not in blobs:
        sys.exit("Cargo.lock is not tracked")
    return tomllib.loads(blobs["Cargo.lock"].decode("utf-8"))


def find_workspace_manifest(path: str, manifests: dict[str, dict]) -> str | None:
    manifest = manifests[path]
    directory = os.path.dirname(path)
    explicit = manifest.get("package", {}).get("workspace")
    if isinstance(explicit, str):
        candidate = os.path.normpath(os.path.join(directory, explicit, "Cargo.toml"))
        if candidate not in manifests or "workspace" not in manifests[candidate]:
            sys.exit(f"{path}: explicit workspace {explicit!r} has no [workspace] manifest")
        return candidate
    parent = PurePosixPath(directory)
    while True:
        candidate = str(parent / "Cargo.toml") if parent != PurePosixPath(".") else "Cargo.toml"
        if "workspace" in manifests.get(candidate, {}):
            return candidate
        if parent == PurePosixPath("."):
            return None
        parent = parent.parent


def package_version(path: str, manifests: dict[str, dict]) -> str:
    version = manifests[path].get("package", {}).get("version")
    if isinstance(version, str):
        return version
    if isinstance(version, dict) and version.get("workspace") is True:
        ws_path = find_workspace_manifest(path, manifests)
        ws_version = (
            manifests[ws_path].get("workspace", {}).get("package", {}).get("version")
            if ws_path
            else None
        )
        if isinstance(ws_version, str):
            return ws_version
    return "0.0.0"


def package_manifest(name: str, version: str, manifests: dict[str, dict]) -> str:
    candidates = [
        path
        for path, manifest in manifests.items()
        if manifest.get("package", {}).get("name") == name
    ]
    if len(candidates) > 1:
        candidates = [
            path for path in candidates if package_version(path, manifests) == version
        ]
    if len(candidates) != 1:
        sys.exit(
            f"path package {name} {version}: expected one tracked manifest, found {candidates}"
        )
    return candidates[0]


def manifest_dep_names(path: str, manifests: dict[str, dict]) -> tuple[set[str], set[str]]:
    """Return ``(non_dev_names, dev_names)`` Cargo package names declared by ``path``."""
    manifest = manifests[path]
    ws_path = find_workspace_manifest(path, manifests)
    ws_deps = (
        manifests[ws_path].get("workspace", {}).get("dependencies", {}) if ws_path else {}
    )

    def collect(section: object, out: set[str]) -> None:
        if not isinstance(section, dict):
            return
        for key, spec in section.items():
            if isinstance(spec, dict) and isinstance(spec.get("package"), str):
                out.add(spec["package"])
            elif isinstance(spec, dict) and spec.get("workspace") is True:
                ws_spec = ws_deps.get(key)
                if ws_spec is None:
                    sys.exit(
                        f"{path}: workspace dependency {key!r} not found in {ws_path or 'any workspace'}"
                    )
                if isinstance(ws_spec, dict) and isinstance(ws_spec.get("package"), str):
                    out.add(ws_spec["package"])
                else:
                    out.add(key)
            else:
                out.add(key)

    non_dev: set[str] = set()
    dev: set[str] = set()
    for key in NON_DEV_DEP_SECTIONS:
        collect(manifest.get(key), non_dev)
    for key in DEV_DEP_SECTIONS:
        collect(manifest.get(key), dev)
    target_table = manifest.get("target")
    if isinstance(target_table, dict):
        for cfg_table in target_table.values():
            if not isinstance(cfg_table, dict):
                continue
            for key in NON_DEV_DEP_SECTIONS:
                collect(cfg_table.get(key), non_dev)
            for key in DEV_DEP_SECTIONS:
                collect(cfg_table.get(key), dev)
    return non_dev, dev


def package_ident(package: dict) -> PackageIdent:
    return (package["name"], package["version"], package.get("source"))


def lock_closure(
    lock: dict, roots: Iterable[str], manifests: dict[str, dict]
) -> list[tuple[dict, list[PackageIdent]]]:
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

    seen: dict[PackageIdent, tuple[dict, list[PackageIdent]]] = {}
    stack = [lookup(root) for root in roots]
    while stack:
        package = stack.pop()
        ident = package_ident(package)
        if ident in seen:
            continue

        non_dev: set[str] | None = None
        dev: set[str] | None = None
        manifest_path = ""
        if "source" not in package:
            manifest_path = package_manifest(package["name"], package["version"], manifests)
            non_dev, dev = manifest_dep_names(manifest_path, manifests)

        children: list[PackageIdent] = []
        for dep in package.get("dependencies", ()):
            dep_name = dep.partition(" ")[0]
            if non_dev is not None and dep_name not in non_dev:
                if dev is not None and dep_name in dev:
                    continue
                sys.exit(
                    f"Cargo.lock: dependency {dep!r} of path package "
                    f"{package['name']} {package['version']} is not declared in {manifest_path}"
                )
            child = lookup(dep)
            children.append(package_ident(child))
            stack.append(child)

        children.sort(key=lambda item: (item[0], item[1], item[2] or ""))
        seen[ident] = (package, children)

    return [
        seen[ident]
        for ident in sorted(seen, key=lambda item: (item[0], item[1], item[2] or ""))
    ]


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
    explicit_ws = package.get("workspace")
    explicit = [
        os.path.join(explicit_ws, "Cargo.toml") if isinstance(explicit_ws, str) else None,
        package.get("build") if isinstance(package.get("build"), str) else None,
        manifest.get("lib", {}).get("path"),
    ]
    for relative in filter(None, explicit):
        target = os.path.normpath(os.path.join(directory, relative))
        if not inside(target, directory):
            inputs.add(target)
    return inputs


def canonical_lock_closure(
    lock: dict, closure: list[tuple[dict, list[PackageIdent]]]
) -> bytes:
    payload = {
        key: value for key, value in lock.items() if key != "package"
    }
    payload["packages"] = [
        {
            **{k: v for k, v in package.items() if k != "dependencies"},
            "dependencies": [[name, version, source] for name, version, source in children],
        }
        for package, children in closure
    ]
    return json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("build", choices=BUILDS)
    parser.add_argument("--list", action="store_true", help="describe the inputs on stderr")
    args = parser.parse_args()
    build = BUILDS[args.build]

    os.chdir(git("rev-parse", "--show-toplevel").strip())
    manifests = tracked_manifests()
    lock = tracked_lockfile()
    closure = lock_closure(lock, build.packages, manifests)

    required = {*COMMON_INPUTS, *build.inputs}
    inputs = set(required)
    excluded: set[str] = set()
    path_packages = [pkg for pkg, _ in closure if "source" not in pkg]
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
    digest.update(b"\0\0")
    digest.update(canonical_lock_closure(lock, closure))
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
