#!/usr/bin/env python3
"""Hydrate Cargo target/ and unpacked registry from a read-only local seed.

Optional acceleration hook: silently exits 0 if the runner does not expose a
prewarmed local seed (CI_PREWARMED_TARGET_SEED / CI_PREWARMED_TARGET_WORK) or
if the seed's toolchain digest does not match rust-toolchain.toml.

Correctness invariant:
- Copies target/ and unpacked cargo-home/ using CoW reflinks (--reflink=always)
  so each job owns an isolated writable copy with zero cross-job state sharing.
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

    seed = Path(seed_env)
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
    work_cargo = work / "cargo-home"
    if work_target.exists() or work_cargo.exists():
        shutil.rmtree(work_target, ignore_errors=True)
        shutil.rmtree(work_cargo, ignore_errors=True)

    t0 = time.monotonic()
    try:
        for src_dir, dst_dir in (
            (seed_target, work_target),
            (seed_cargo, work_cargo),
        ):
            subprocess.run(
                ["cp", "-a", "--reflink=always", str(src_dir), str(dst_dir)],
                check=True,
            )
    except subprocess.CalledProcessError as exc:
        print(f"Local build cache skipped: CoW copy failed ({exc.returncode}).")
        shutil.rmtree(work_target, ignore_errors=True)
        shutil.rmtree(work_cargo, ignore_errors=True)
        return 0
    t_copy = time.monotonic() - t0

    default_cargo_home = str(Path.home() / ".cargo")
    cargo_home = Path(os.environ.get("CARGO_HOME", default_cargo_home))
    cargo_home.mkdir(parents=True, exist_ok=True)
    for sub in ("registry", "git"):
        src = work_cargo / sub
        dst = cargo_home / sub
        if not src.is_dir():
            continue
        if dst.is_symlink():
            dst.unlink()
        elif dst.exists():
            shutil.rmtree(dst)
        dst.symlink_to(src)

    ws_target.symlink_to(work_target)
    synced, skipped = sync_mtimes(workspace, manifest_file)
    total = time.monotonic() - t0
    rev = rev_file.read_text(encoding="utf-8").strip()[:12]
    print(
        f"Hydrated local build cache from {rev} in {total:.2f}s "
        f"(reflink={t_copy:.2f}s, synced={synced}, skipped={skipped})."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
