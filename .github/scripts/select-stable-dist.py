#!/usr/bin/env python3
"""Pin, verify, and select bittensor Python distribution files.

Modes:
  select-stable-dist.py --pin DIST
    Remove uv's `dist/.gitignore` (which `actions/upload-artifact` v4 omits by
    default), validate that DIST contains only flat `*.whl` / `*.tar.gz` files,
    write `DIST/SHA256SUMS`, and print the SHA-256 hex digest of `SHA256SUMS`.
  select-stable-dist.py --verify DIST EXPECTED_SUMS_SHA256
    Verify `DIST/SHA256SUMS` matches EXPECTED_SUMS_SHA256, verify the flat
    package file set and every SHA-256 digest match exactly, then unlink
    `DIST/SHA256SUMS` so `attest-action` and `uv publish` see only dist files.
  select-stable-dist.py SDK_VERSION CORE_VERSION DIST
    Keep only the expected stable bittensor wheel/sdist and bittensor-core files.
"""

from __future__ import annotations

import hashlib
import re
import sys
from pathlib import Path

SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
SUM_LINE_RE = re.compile(r"^([0-9a-f]{64})  ([^\x00/\\]+)$")


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(65536):
            h.update(chunk)
    return h.hexdigest()


def _is_dist_package(name: str) -> bool:
    return not name.startswith(".") and (name.endswith(".whl") or name.endswith(".tar.gz"))


def pin_dist(dist: Path) -> str:
    # H1: `uv build --out-dir ../../dist` creates `dist/.gitignore` when `dist/`
    # already exists, and `actions/upload-artifact` v4 skips hidden files by default.
    for transient in (".gitignore", "SHA256SUMS"):
        p = dist / transient
        if p.is_symlink() or p.is_file():
            p.unlink()

    files: list[Path] = []
    for entry in sorted(dist.iterdir(), key=lambda p: p.name):
        if entry.is_symlink() or not entry.is_file():
            raise SystemExit(f"refusing non-regular entry in {dist}: {entry.name}")
        if not _is_dist_package(entry.name):
            raise SystemExit(f"unexpected file in Python distribution {dist}: {entry.name}")
        files.append(entry)

    if not any(f.name.endswith(".whl") for f in files) or not any(f.name.endswith(".tar.gz") for f in files):
        raise SystemExit(f"distribution in {dist} must contain at least one .whl and one .tar.gz")

    sums_path = dist / "SHA256SUMS"
    lines = [f"{_sha256_file(f)}  {f.name}\n" for f in files]
    sums_path.write_text("".join(lines), encoding="utf-8")
    return _sha256_file(sums_path)


def verify_dist(dist: Path, expected_sums_sha256: str) -> list[str]:
    if not SHA256_RE.fullmatch(expected_sums_sha256):
        raise SystemExit(f"invalid expected SHA256SUMS digest: {expected_sums_sha256!r}")
    sums_path = dist / "SHA256SUMS"
    if sums_path.is_symlink() or not sums_path.is_file():
        raise SystemExit(f"missing {sums_path}")
    actual_sums = _sha256_file(sums_path)
    if actual_sums != expected_sums_sha256:
        raise SystemExit(f"dist/SHA256SUMS digest mismatch: expected {expected_sums_sha256}, got {actual_sums}")

    expected: dict[str, str] = {}
    for raw_line in sums_path.read_text(encoding="utf-8").splitlines():
        m = SUM_LINE_RE.fullmatch(raw_line)
        if m is None:
            raise SystemExit(f"malformed SHA256SUMS line: {raw_line!r}")
        digest, name = m.group(1), m.group(2)
        if not _is_dist_package(name) or name in expected:
            raise SystemExit(f"invalid or duplicate SHA256SUMS entry: {name!r}")
        expected[name] = digest
    if not expected:
        raise SystemExit("dist/SHA256SUMS is empty")

    actual_names: set[str] = set()
    for entry in sorted(dist.iterdir(), key=lambda p: p.name):
        if entry.name == "SHA256SUMS":
            continue
        if entry.is_symlink() or not entry.is_file():
            raise SystemExit(f"refusing non-regular entry in {dist}: {entry.name}")
        if not _is_dist_package(entry.name):
            raise SystemExit(f"unexpected file in Python distribution {dist}: {entry.name}")
        actual_names.add(entry.name)

    if actual_names != set(expected):
        missing = sorted(set(expected) - actual_names)
        extra = sorted(actual_names - set(expected))
        raise SystemExit(f"dist/ file set does not match SHA256SUMS (missing={missing}, extra={extra})")

    for name, expected_digest in sorted(expected.items()):
        actual_digest = _sha256_file(dist / name)
        if actual_digest != expected_digest:
            raise SystemExit(f"checksum mismatch for {name}: expected {expected_digest}, got {actual_digest}")

    sums_path.unlink()
    return sorted(expected)


def select_stable(sdk: str, core: str, dist: Path) -> None:
    allowed = {
        f"bittensor-{sdk}-py3-none-any.whl",
        f"bittensor-{sdk}.tar.gz",
        f"bittensor_core-{core}.tar.gz",
    }
    kept: list[str] = []
    for path in sorted(dist.iterdir()):
        name = path.name
        core_wheel = name.startswith(f"bittensor_core-{core}-") and name.endswith(".whl")
        if path.is_file() and (name in allowed or core_wheel):
            kept.append(name)
            continue
        path.unlink()
        print(f"removed unexpected file {name}")
    missing = sorted(allowed - set(kept))
    core_wheels = [
        name for name in kept if name.startswith(f"bittensor_core-{core}-") and name.endswith(".whl")
    ]
    if missing or not core_wheels:
        detail = ", ".join(missing) if missing else "no core wheel"
        raise SystemExit(f"distribution is incomplete: {detail}")
    print("publishing", *kept)


def main() -> None:
    argv = sys.argv[1:]
    if len(argv) == 2 and argv[0] == "--pin":
        print(pin_dist(Path(argv[1])))
        return
    if len(argv) == 3 and argv[0] == "--verify":
        verified = verify_dist(Path(argv[1]), argv[2])
        print("verified", *verified)
        return
    if len(argv) == 3 and not argv[0].startswith("--"):
        select_stable(argv[0], argv[1], Path(argv[2]))
        return
    raise SystemExit(
        "usage: select-stable-dist.py (--pin DIST | --verify DIST EXPECTED_SHA256 | SDK_VERSION CORE_VERSION DIST)"
    )


if __name__ == "__main__":
    main()
