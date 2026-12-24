#!/usr/bin/env python3
"""Pin, verify, and select bittensor Python distribution files.

Modes:
  select-stable-dist.py --verify-build SDK_VERSION CORE_VERSION DIST [--sdk-pyproject PATH] [--core-pyproject PATH] [--allow-prerelease]
    Validate pyproject.toml versions (when provided) and verify DIST contains the
    exact SDK wheel/sdist, core sdist, and all 4 cp310-abi3 platform core wheels.
  select-stable-dist.py --pin DIST [--sdk-version SDK --core-version CORE [--allow-prerelease]]
    Remove uv's `dist/.gitignore` (omitted by `actions/upload-artifact` v4),
    validate the distribution files (including all 4 core platform wheels when
    versions are given), write `DIST/SHA256SUMS`, and print its SHA-256 digest.
  select-stable-dist.py --verify DIST EXPECTED_SUMS_SHA256 [--select SDK_VERSION CORE_VERSION]
    Verify `DIST/SHA256SUMS` matches EXPECTED_SUMS_SHA256, verify the flat
    package file set and every SHA-256 digest match exactly, then unlink
    `DIST/SHA256SUMS` so `attest-action` and `uv publish` see only dist files.
    When `--select SDK_VERSION CORE_VERSION` is supplied, also run stable
    file selection/validation in the same step.
  select-stable-dist.py SDK_VERSION CORE_VERSION DIST
    Keep only the expected stable bittensor wheel/sdist and all 4 platform core wheels.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

from release_archive import (
    PRERELEASE_VERSION_RE,
    SHA256_RE,
    STABLE_VERSION_RE,
    classify_python_core_wheels,
    core_platform,
    python_expected_exact_files,
    read_pyproject_version,
    sha256_file,
)

SUM_LINE_RE = re.compile(r"^([0-9a-f]{64})  ([^\x00/\\]+)$")


def _is_dist_package(name: str) -> bool:
    return not name.startswith(".") and (name.endswith(".whl") or name.endswith(".tar.gz"))


def _read_pyproject_version(path: Path, label: str) -> str:
    try:
        return read_pyproject_version(path, label)
    except (OSError, ValueError) as err:
        raise SystemExit(str(err)) from err


def _validate_version(ver: str, label: str, *, allow_prerelease: bool) -> None:
    pattern = PRERELEASE_VERSION_RE if allow_prerelease else STABLE_VERSION_RE
    if not pattern.fullmatch(ver):
        kind = "PEP 440 release/prerelease" if allow_prerelease else "stable X.Y.Z"
        raise SystemExit(f"{label} version is not {kind}: {ver}")


def verify_build_dist(
    sdk: str,
    core: str,
    dist: Path,
    *,
    allow_prerelease: bool = False,
    sdk_pyproject: Path | None = None,
    core_pyproject: Path | None = None,
) -> list[str]:
    """L4: validate exact SDK wheel/sdist, core sdist, and all 4 cp310-abi3 platform wheels."""
    _validate_version(sdk, "SDK", allow_prerelease=allow_prerelease)
    _validate_version(core, "core", allow_prerelease=allow_prerelease)
    if sdk_pyproject is not None:
        actual_sdk = _read_pyproject_version(sdk_pyproject, "SDK")
        _validate_version(actual_sdk, "SDK", allow_prerelease=allow_prerelease)
        if actual_sdk != sdk:
            raise SystemExit(f"SDK version {actual_sdk} != expected {sdk}")
    if core_pyproject is not None:
        actual_core = _read_pyproject_version(core_pyproject, "core")
        _validate_version(actual_core, "core", allow_prerelease=allow_prerelease)
        if actual_core != core:
            raise SystemExit(f"core version {actual_core} != expected {core}")

    required_exact = set(python_expected_exact_files(sdk, core))
    found_exact: set[str] = set()
    remaining_names: list[str] = []
    for entry in sorted(dist.iterdir(), key=lambda p: p.name):
        if entry.name in (".gitignore", "SHA256SUMS"):
            continue
        if entry.is_symlink() or not entry.is_file():
            raise SystemExit(f"refusing non-regular entry in {dist}: {entry.name}")
        if entry.name in required_exact:
            found_exact.add(entry.name)
        else:
            remaining_names.append(entry.name)

    found_platforms, duplicates, unexpected, missing_plats = classify_python_core_wheels(remaining_names, core)
    if duplicates:
        raise SystemExit(f"duplicate bittensor-core wheel(s): {'; '.join(duplicates)}")

    missing_exact = sorted(required_exact - found_exact)
    problems: list[str] = []
    if missing_exact:
        problems.append(f"missing {', '.join(missing_exact)}")
    if missing_plats:
        problems.append(f"missing bittensor-core cp310-abi3 wheels for {', '.join(missing_plats)}")
    if unexpected:
        problems.append(f"unexpected files {', '.join(unexpected)}")
    if problems:
        raise SystemExit(f"Python distribution in {dist} is incomplete or unsafe: {'; '.join(problems)}")
    return sorted([*found_exact, *found_platforms.values()])


def pin_dist(
    dist: Path,
    *,
    sdk_version: str | None = None,
    core_version: str | None = None,
    allow_prerelease: bool = False,
) -> str:
    # H1: `uv build --out-dir ../../dist` creates `dist/.gitignore` when `dist/`
    # already exists, and `actions/upload-artifact` v4 skips hidden files by default.
    for transient in (".gitignore", "SHA256SUMS"):
        p = dist / transient
        if p.is_dir() and not p.is_symlink():
            raise SystemExit(f"refusing directory entry in {dist}: {transient}")
        if p.is_symlink() or p.is_file():
            p.unlink()

    if sdk_version is not None or core_version is not None:
        if not sdk_version or not core_version:
            raise SystemExit("--pin requires both --sdk-version and --core-version when either is set")
        names = verify_build_dist(sdk_version, core_version, dist, allow_prerelease=allow_prerelease)
        files = [dist / n for n in names]
    else:
        files = []
        for entry in sorted(dist.iterdir(), key=lambda p: p.name):
            if entry.is_symlink() or not entry.is_file():
                raise SystemExit(f"refusing non-regular entry in {dist}: {entry.name}")
            if not _is_dist_package(entry.name):
                raise SystemExit(f"unexpected file in Python distribution {dist}: {entry.name}")
            files.append(entry)
        if not any(f.name.endswith(".whl") for f in files) or not any(f.name.endswith(".tar.gz") for f in files):
            raise SystemExit(f"distribution in {dist} must contain at least one .whl and one .tar.gz")

    sums_path = dist / "SHA256SUMS"
    lines = [f"{sha256_file(f)}  {f.name}\n" for f in files]
    sums_path.write_text("".join(lines), encoding="utf-8")
    return sha256_file(sums_path)


def verify_dist(dist: Path, expected_sums_sha256: str) -> list[str]:
    if not SHA256_RE.fullmatch(expected_sums_sha256):
        raise SystemExit(f"invalid expected SHA256SUMS digest: {expected_sums_sha256!r}")
    sums_path = dist / "SHA256SUMS"
    if sums_path.is_symlink() or not sums_path.is_file():
        raise SystemExit(f"missing {sums_path}")
    actual_sums = sha256_file(sums_path)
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
        actual_digest = sha256_file(dist / name)
        if actual_digest != expected_digest:
            raise SystemExit(f"checksum mismatch for {name}: expected {expected_digest}, got {actual_digest}")

    sums_path.unlink()
    return sorted(expected)


def select_stable(sdk: str, core: str, dist: Path) -> None:
    allowed = set(python_expected_exact_files(sdk, core))
    for path in sorted(dist.iterdir()):
        name = path.name
        if path.is_file() and not path.is_symlink() and (name in allowed or core_platform(name, core) is not None):
            continue
        if path.is_dir() and not path.is_symlink():
            raise SystemExit(f"refusing directory entry in {dist}: {name}")
        path.unlink()
        print(f"removed unexpected file {name}")
    kept = verify_build_dist(sdk, core, dist, allow_prerelease=False)
    print("publishing", *kept)


def main() -> None:
    argv = sys.argv[1:]
    if argv and argv[0] == "--verify-build":
        p = argparse.ArgumentParser(prog="select-stable-dist.py --verify-build")
        p.add_argument("sdk_version")
        p.add_argument("core_version")
        p.add_argument("dist")
        p.add_argument("--sdk-pyproject", default=None)
        p.add_argument("--core-pyproject", default=None)
        p.add_argument("--allow-prerelease", action="store_true")
        ns = p.parse_args(argv[1:])
        files = verify_build_dist(
            ns.sdk_version,
            ns.core_version,
            Path(ns.dist),
            allow_prerelease=ns.allow_prerelease,
            sdk_pyproject=Path(ns.sdk_pyproject) if ns.sdk_pyproject else None,
            core_pyproject=Path(ns.core_pyproject) if ns.core_pyproject else None,
        )
        print("verified-build", *files)
        return
    if argv and argv[0] == "--pin":
        p = argparse.ArgumentParser(prog="select-stable-dist.py --pin")
        p.add_argument("dist")
        p.add_argument("--sdk-version", default=None)
        p.add_argument("--core-version", default=None)
        p.add_argument("--allow-prerelease", action="store_true")
        ns = p.parse_args(argv[1:])
        print(
            pin_dist(
                Path(ns.dist),
                sdk_version=ns.sdk_version,
                core_version=ns.core_version,
                allow_prerelease=ns.allow_prerelease,
            )
        )
        return
    if argv and argv[0] == "--verify":
        p = argparse.ArgumentParser(prog="select-stable-dist.py --verify")
        p.add_argument("dist")
        p.add_argument("expected_sums_sha256")
        p.add_argument("--select", nargs=2, metavar=("SDK_VERSION", "CORE_VERSION"), default=None)
        ns = p.parse_args(argv[1:])
        verified = verify_dist(Path(ns.dist), ns.expected_sums_sha256)
        print("verified", *verified)
        if ns.select is not None:
            select_stable(ns.select[0], ns.select[1], Path(ns.dist))
        return
    if len(argv) == 3 and not argv[0].startswith("--"):
        select_stable(argv[0], argv[1], Path(argv[2]))
        return
    raise SystemExit(
        "usage: select-stable-dist.py (--verify-build SDK CORE DIST [...] | --pin DIST [...] | --verify DIST EXPECTED_SHA256 | SDK_VERSION CORE_VERSION DIST)"
    )


if __name__ == "__main__":
    main()
