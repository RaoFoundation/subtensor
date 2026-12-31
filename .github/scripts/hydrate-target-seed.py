#!/usr/bin/env python3
"""Hydrate Cargo target/ and unpacked registry from a read-only local seed.

Optional acceleration hook: silently exits 0 if the runner does not expose a
prewarmed local seed (CI_PREWARMED_TARGET_SEED / CI_PREWARMED_TARGET_WORK) or
if the seed's toolchain digest does not match rust-toolchain.toml.

Correctness invariant:
- Copies target/ using CoW reflinks (--reflink=always) so each job owns an
  isolated writable copy with zero cross-job state sharing.
- Copies the unpacked registry and git checkouts into real directories under
  CARGO_HOME, never a symlink: Cargo runs rustc inside each registry crate's
  directory, and rustc (crate hash, debuginfo) and sccache (cache key) record
  the physical working directory. Behind a symlink every registry crate, and
  through their rlibs every crate built on them, misses the shared compiler
  cache written by other runners.
- Restores seed mtimes ONLY on clean tracked workspace files whose current git
  blob SHA matches the seed manifest. Any modified, newly added, or dirty file
  keeps its checkout timestamp so Cargo always recompiles changed crates and
  their dependents.
"""

from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import sys
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def wait_writable(path: Path, timeout: float = 3.0) -> bool:
    deadline = time.monotonic() + timeout
    while True:
        if path.is_dir() and os.access(path, os.W_OK | os.X_OK):
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.05)


def copy_tree(src: Path, dst: Path, *options: str) -> None:
    """Copy src to dst like `cp -a`, with concurrent `cp -a` batches.

    A directory with many entries (target/release/deps, registry/src/<index>,
    ...) is split into batches of entries. One with few is created, and its
    subdirectories are treated the same way, so that no batch holds most of the
    tree. Hard links between batches become separate copies.
    """
    batches: list[list[str]] = []
    created: list[tuple[Path, Path]] = []
    for dirpath, dirnames, filenames in os.walk(src):
        here = Path(dirpath)
        target = dst / here.relative_to(src)
        target.mkdir(parents=True, exist_ok=True)
        created.append((here, target))
        if len(dirnames) + len(filenames) >= 32:
            entries, dirnames[:] = dirnames + filenames, []
        else:
            links = [d for d in dirnames if (here / d).is_symlink()]
            dirnames[:] = [d for d in dirnames if d not in links]
            entries = filenames + links
        size = min(64, 1 + len(entries) // 32)
        for i in range(0, len(entries), size):
            batch = [str(here / e) for e in entries[i : i + size]]
            batches.append(["cp", "-a", *options, "-t", str(target), *batch])
    with ThreadPoolExecutor(max_workers=8) as pool:
        for proc in pool.map(lambda cmd: subprocess.run(cmd, check=False), batches):
            proc.check_returncode()
    for here, target in reversed(created):
        shutil.copystat(here, target)


def seed_workspace(seed: Path) -> Path | None:
    """Return the resolved workspace path the seed was built in, if recorded."""
    ws_file = seed / "WORKSPACE"
    try:
        if ws_file.is_file():
            raw = ws_file.read_text(encoding="utf-8").strip()
            if raw:
                return Path(raw).resolve()
        wbuild_toml = (
            seed / "target/release/wbuild/node-subtensor-runtime/Cargo.toml"
        )
        if wbuild_toml.is_file():
            with wbuild_toml.open("rb") as f:
                data = tomllib.load(f)
            runtime_path = data["dependencies"]["wasm-project"]["path"]
            if isinstance(runtime_path, str) and runtime_path:
                return Path(runtime_path).parent.resolve()
    except (OSError, KeyError, TypeError, ValueError, tomllib.TOMLDecodeError):
        return None
    return None


def sync_mtimes(workspace: Path, manifest_path: Path) -> tuple[int, int]:
    seed: dict[str, tuple[str, int]] = {}
    with manifest_path.open("r", encoding="utf-8") as f:
        for line in f:
            parts = line.rstrip("\n").split("\t", 2)
            if len(parts) != 3:
                continue
            blob, mtime_str, rel = parts
            seed[rel] = (blob, int(mtime_str))

    dirty: set[str] = set()
    st_out = subprocess.check_output(
        ["git", "status", "--porcelain", "-z"], cwd=workspace, text=True
    )
    entries = st_out.split("\0")
    i = 0
    while i < len(entries):
        rec = entries[i]
        i += 1
        if len(rec) < 4:
            continue
        code = rec[:2]
        dirty.add(rec[3:])
        if ("R" in code or "C" in code) and i < len(entries):
            dirty.add(entries[i])
            i += 1

    synced = 0
    skipped = 0
    tree_out = subprocess.check_output(
        ["git", "ls-tree", "-r", "HEAD"], cwd=workspace, text=True
    )
    for line in tree_out.splitlines():
        meta, rel = line.split("\t", 1)
        if rel in dirty:
            skipped += 1
            continue
        blob = meta.split()[2]
        entry = seed.get(rel)
        if entry is None or entry[0] != blob:
            skipped += 1
            continue
        p = workspace / rel
        if p.exists() and not p.is_symlink():
            os.utime(p, ns=(entry[1], entry[1]))
            synced += 1
        else:
            skipped += 1
    return synced, skipped


def main() -> int:
    seed_env = os.environ.get("CI_PREWARMED_TARGET_SEED", "").strip()
    work_env = os.environ.get("CI_PREWARMED_TARGET_WORK", "").strip()
    if not seed_env or not work_env:
        return 0

    # Resolve the seed symlink once so a concurrent generation flip cannot mix
    # metadata, target/ files, and manifest.tsv across generations.
    seed = Path(seed_env).resolve()
    work = Path(work_env)
    workspace = Path.cwd()

    rev_file = seed / "REVISION"
    tc_file = seed / "TOOLCHAIN"
    manifest_file = seed / "manifest.tsv"
    seed_target = seed / "target"
    seed_cargo = seed / "cargo-home"
    if not (
        rev_file.is_file()
        and tc_file.is_file()
        and manifest_file.is_file()
        and seed_target.is_dir()
        and seed_cargo.is_dir()
    ):
        return 0

    ws_target = workspace / "target"
    if ws_target.exists() or ws_target.is_symlink():
        return 0

    toolchain_toml = workspace / "rust-toolchain.toml"
    if not toolchain_toml.is_file():
        return 0
    seed_tc = tc_file.read_text(encoding="utf-8").strip()
    if sha256_file(toolchain_toml) != seed_tc:
        print("Local build cache skipped: rust-toolchain.toml differs from seed.")
        return 0

    if not wait_writable(work):
        print("Local build cache skipped: work directory is not writable.")
        return 0

    work_target = work / "target"
    if work_target.exists():
        shutil.rmtree(work_target, ignore_errors=True)

    cargo_home = Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")))
    cargo_home.mkdir(parents=True, exist_ok=True)
    stages = {
        sub: cargo_home / f".{sub}.hydrate"
        for sub in ("registry", "git")
        if (seed_cargo / sub).is_dir()
    }

    t0 = time.monotonic()
    try:
        copy_tree(seed_target, work_target, "--reflink=always")
        t_target = time.monotonic() - t0
        for sub, stage in stages.items():
            shutil.rmtree(stage, ignore_errors=True)
            copy_tree(seed_cargo / sub, stage)
    except subprocess.CalledProcessError as exc:
        print(f"Local build cache skipped: copy failed ({exc.returncode}).")
        shutil.rmtree(work_target, ignore_errors=True)
        for stage in stages.values():
            shutil.rmtree(stage, ignore_errors=True)
        return 0
    t_registry = time.monotonic() - t0 - t_target

    for sub, stage in stages.items():
        dst = cargo_home / sub
        if dst.is_symlink():
            dst.unlink()
        elif dst.exists():
            shutil.rmtree(dst)
        stage.rename(dst)

    ws_target.symlink_to(work_target)
    synced, skipped = sync_mtimes(workspace, manifest_file)
    seed_ws = seed_workspace(seed)
    vendor_mismatch = seed_ws is not None and seed_ws != workspace.resolve()
    if vendor_mismatch:
        gh_output = os.environ.get("GITHUB_OUTPUT")
        if gh_output:
            with open(gh_output, "a", encoding="utf-8") as f:
                f.write("vendor_path_mismatch=true\n")
    total = time.monotonic() - t0
    rev = rev_file.read_text(encoding="utf-8").strip()[:12]
    extra = ", vendor_path_mismatch=true" if vendor_mismatch else ""
    print(
        f"Hydrated local build cache from {rev} in {total:.2f}s "
        f"(reflink={t_target:.2f}s, registry={t_registry:.2f}s, "
        f"synced={synced}, skipped={skipped}{extra})."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
