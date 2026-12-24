#!/usr/bin/env python3
"""Check whether the complete, attested stable Python release exists on PyPI."""

from __future__ import annotations

import argparse
import base64
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import time
from collections.abc import Callable
from functools import lru_cache
from pathlib import Path
from typing import Any
from urllib.parse import quote, urlsplit

from release_archive import (
    MAX_ENTRIES,
    MAX_FILENAME_BYTES,
    MAX_RESPONSE_SIZE,
    SHA256_RE,
    STABLE_VERSION_RE as VERSION_RE,
    ApiError,
    ArchiveEntryLimitError,
    ArchiveSizeLimitError,
    _OPENER,
    _iter_validated_tar,
    classify_python_core_wheels,
    fetch_bytes as _shared_fetch_bytes,
    fetch_json as _shared_fetch_json,
    load_toml_text,
    normalize_stable_sdk_version,
    python_expected_exact_files,
    read_bounded as _read_bounded,
)
# Stable publishes are attested by one of these workflow files, always on the
# mainnet environment. release-train.yml publishes a runtime's stable packages
# once mainnet runs that runtime, under the approval that proposed it; its rc
# uploads use the testnet environment and never count here. The watcher keeps
# its publisher for manual retries. publish-python-stable.yml is the extra path
# for a release with no runtime upgrade. TestPyPI workflows are absent on
# purpose.
PUBLISHER_WORKFLOWS = (
    "release-train.yml",
    "watch-mainnet-release.yml",
    "publish-python-stable.yml",
)
# The bittensor-core 0.1.22 archive is ~30 MiB. Keep JSON and member limits separate.
MAX_SDIST_SIZE = 64 * 1024 * 1024
PUBLISH_PREDICATE = "https://docs.pypi.org/attestations/publish/v1"
STATEMENT_TYPE = "https://in-toto.io/Statement/v1"


class IncompleteRelease(RuntimeError):
    """One or more required, correctly attested files are not yet on PyPI."""


def fetch_bytes(
    url: str,
    *,
    max_bytes: int = MAX_RESPONSE_SIZE,
    accept: str = "application/octet-stream",
    timeout: float = 30.0,
    user_agent: str = "subtensor-release-watcher/1",
    deadline: float | None = None,
) -> bytes | None:
    return _shared_fetch_bytes(
        url,
        max_bytes=max_bytes,
        accept=accept,
        timeout=timeout,
        user_agent=user_agent,
        opener=_OPENER,
        deadline=deadline,
    )


def fetch_json(
    url: str,
    *,
    timeout: float = 30.0,
    accept: str = "application/json",
    user_agent: str = "subtensor-release-watcher/1",
    deadline: float | None = None,
) -> dict[str, Any] | None:
    return _shared_fetch_json(
        url,
        timeout=timeout,
        accept=accept,
        user_agent=user_agent,
        opener=_OPENER,
        deadline=deadline,
    )


_DEFAULT_FETCH_JSON = fetch_json


def _call_get_json(
    get_json: Callable[..., dict[str, Any] | None],
    url: str,
    *,
    deadline: float | None = None,
) -> dict[str, Any] | None:
    if deadline is not None and time.time() >= deadline:
        raise ApiError("job deadline reached")
    if get_json is _DEFAULT_FETCH_JSON:
        return get_json(url, deadline=deadline)
    return get_json(url)


def _valid_file(entry: object, *, package_type: str) -> bool:
    if not isinstance(entry, dict):
        return False
    digest = entry.get("digests")
    return (
        entry.get("packagetype") == package_type
        and entry.get("yanked") is False
        and isinstance(entry.get("filename"), str)
        and isinstance(digest, dict)
        and isinstance(digest.get("sha256"), str)
        and SHA256_RE.fullmatch(digest["sha256"]) is not None
    )


def _release_files(
    metadata: dict[str, Any], *, package: str
) -> dict[str, dict[str, Any]]:
    entries = metadata.get("urls")
    if not isinstance(entries, list):
        raise ApiError(f"PyPI metadata for {package} has no file list")

    files: dict[str, dict[str, Any]] = {}
    for entry in entries:
        if not isinstance(entry, dict):
            raise ApiError(f"PyPI metadata for {package} has an invalid file entry")
        if entry.get("yanked") is not False:
            filename = entry.get("filename", "<unknown>")
            raise IncompleteRelease(f"{package} has yanked distribution {filename}")
        package_type = entry.get("packagetype")
        if package_type not in {"bdist_wheel", "sdist"} or not _valid_file(
            entry, package_type=package_type
        ):
            filename = entry.get("filename", "<unknown>")
            raise IncompleteRelease(
                f"{package} has invalid non-yanked distribution metadata for {filename}"
            )
        filename = entry["filename"]
        if filename in files:
            raise IncompleteRelease(
                f"{package} has duplicate non-yanked distribution {filename}"
            )
        files[filename] = entry
    return files


def _required_files(
    sdk_metadata: dict[str, Any], core_metadata: dict[str, Any], sdk: str, core: str
) -> dict[str, dict[str, Any]]:
    required: dict[str, dict[str, Any]] = {}
    exact_inventory = python_expected_exact_files(sdk, core)
    expected_sdk = {k: v for k, v in exact_inventory.items() if k.startswith("bittensor-")}
    sdk_files = _release_files(sdk_metadata, package="bittensor")
    if set(sdk_files) != set(expected_sdk):
        missing = sorted(set(expected_sdk) - set(sdk_files))
        unexpected = sorted(set(sdk_files) - set(expected_sdk))
        details = []
        if missing:
            details.append(f"missing {', '.join(missing)}")
        if unexpected:
            details.append(f"unexpected {', '.join(unexpected)}")
        raise IncompleteRelease(
            f"bittensor {sdk} distribution set is incomplete or unsafe: "
            + "; ".join(details)
        )
    for filename, package_type in expected_sdk.items():
        entry = sdk_files[filename]
        if entry["packagetype"] != package_type:
            raise IncompleteRelease(
                f"{filename} has package type {entry['packagetype']}, expected {package_type}"
            )
        required[f"sdk:{filename}"] = entry

    core_sdist = next(k for k in exact_inventory if k.startswith("bittensor_core-"))
    core_files = _release_files(core_metadata, package="bittensor-core")
    core_sdist_entry = core_files.pop(core_sdist, None)
    if core_sdist_entry is None:
        raise IncompleteRelease(f"missing non-yanked {core_sdist}")
    if core_sdist_entry["packagetype"] != "sdist":
        raise IncompleteRelease(
            f"{core_sdist} has package type {core_sdist_entry['packagetype']}, expected sdist"
        )
    required[f"core:{core_sdist}"] = core_sdist_entry

    wheel_names = [fn for fn, entry in sorted(core_files.items()) if entry["packagetype"] == "bdist_wheel"]
    non_wheel_unexpected = [fn for fn, entry in sorted(core_files.items()) if entry["packagetype"] != "bdist_wheel"]
    platform_names, duplicates, unexpected_wheels, missing_platforms = classify_python_core_wheels(wheel_names, core)
    if duplicates:
        raise IncompleteRelease(
            f"multiple non-yanked bittensor-core cp310-abi3 wheels ({'; '.join(duplicates)})"
        )
    unexpected_core = sorted([*non_wheel_unexpected, *unexpected_wheels])
    if unexpected_core:
        raise IncompleteRelease(
            "bittensor-core has unexpected non-yanked distributions: "
            + ", ".join(unexpected_core)
        )
    if missing_platforms:
        raise IncompleteRelease(
            "missing non-yanked bittensor-core cp310-abi3 wheels for "
            + ", ".join(missing_platforms)
        )
    for platform, filename in sorted(platform_names.items()):
        required[f"core:{platform}"] = core_files[filename]
    return required


def _matching_publish_attestation(
    provenance: dict[str, Any],
    *,
    filename: str,
    sha256: str,
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
) -> bool:
    if provenance.get("version") != 1:
        return False
    bundles = provenance.get("attestation_bundles")
    if not isinstance(bundles, list):
        return False
    for bundle in bundles:
        if not isinstance(bundle, dict):
            continue
        publisher = bundle.get("publisher")
        if not isinstance(publisher, dict) or any(
            (
                publisher.get("kind") != "GitHub",
                publisher.get("repository") != repository,
                publisher.get("workflow") not in workflows,
                publisher.get("environment") != environment,
            )
        ):
            continue
        attestations = bundle.get("attestations")
        if not isinstance(attestations, list):
            continue
        for attestation in attestations:
            try:
                encoded = attestation["envelope"]["statement"]
                statement = json.loads(base64.b64decode(encoded, validate=True))
            except (
                KeyError,
                TypeError,
                ValueError,
                UnicodeDecodeError,
                json.JSONDecodeError,
            ):
                continue
            if not isinstance(statement, dict):
                continue
            if (
                statement.get("_type") != STATEMENT_TYPE
                or statement.get("predicateType") != PUBLISH_PREDICATE
            ):
                continue
            subjects = statement.get("subject")
            if not isinstance(subjects, list):
                continue
            for subject in subjects:
                if (
                    isinstance(subject, dict)
                    and subject.get("name") == filename
                    and isinstance(subject.get("digest"), dict)
                    and subject["digest"].get("sha256") == sha256
                ):
                    return True
    return False


def check_release(
    *,
    sdk_version: str,
    core_version: str,
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
    base_url: str = "https://pypi.org",
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    deadline: float | None = None,
) -> list[str]:
    for version in (sdk_version, core_version):
        if VERSION_RE.fullmatch(version) is None:
            raise ValueError(f"{version!r} is not a stable X.Y.Z version")

    sdk_url = f"{base_url}/pypi/bittensor/{quote(sdk_version, safe='')}/json"
    core_url = f"{base_url}/pypi/bittensor-core/{quote(core_version, safe='')}/json"
    sdk_metadata = _call_get_json(get_json, sdk_url, deadline=deadline)
    core_metadata = _call_get_json(get_json, core_url, deadline=deadline)
    if sdk_metadata is None:
        raise IncompleteRelease(f"bittensor {sdk_version} is not published")
    if core_metadata is None:
        raise IncompleteRelease(f"bittensor-core {core_version} is not published")

    required = _required_files(sdk_metadata, core_metadata, sdk_version, core_version)
    verified: list[str] = []
    for key, entry in sorted(required.items()):
        package = "bittensor" if key.startswith("sdk:") else "bittensor-core"
        filename = entry["filename"]
        provenance_url = (
            f"{base_url}/integrity/{package}/"
            f"{quote(sdk_version if package == 'bittensor' else core_version, safe='')}/"
            f"{quote(filename, safe='')}/provenance"
        )
        provenance = _call_get_json(get_json, provenance_url, deadline=deadline)
        if provenance is None or not _matching_publish_attestation(
            provenance,
            filename=filename,
            sha256=entry["digests"]["sha256"],
            repository=repository,
            workflows=workflows,
            environment=environment,
        ):
            raise IncompleteRelease(
                f"{filename} has no matching trusted-publisher attestation"
            )
        verified.append(filename)
    return verified


# Compare shipped inputs to the actual stable sources, not the PR parent or
# the uploader's workflow commit (manual publication can build another ref).
# H3: include installed shell completions (sdk/python/pyproject.toml shared-data).
SDK_SOURCES = ("bittensor/", "completions/")
# H1: include bittensor-core's local path dependencies (including seed-statement and fips205)
# and augment dynamically from the packaged Cargo manifests below.
CORE_SOURCES = (
    "sdk/bittensor-core/src/",
    "sdk/bittensor-core-py/src/",
    "primitives/hashed/src/",
    "support/macros/src/",
    "tools/pq-migration-prover/seed-statement/src/",
    "vendor/fips204/src/",
    "vendor/fips205/src/",
    "vendor/w3f-bls/src/",
)
CORE_MANIFESTS = ("sdk/bittensor-core/Cargo.toml", "sdk/bittensor-core-py/Cargo.toml")
# M8: explicit sdist member allowlists so arbitrary unexamined files in published PyPI sdists fail cleanly.
SDK_SDIST_ALLOWED_EXACT = frozenset({"PKG-INFO", "pyproject.toml", "README.md", "README.rst", "LICENSE", "justfile", ".gitignore"})
SDK_SDIST_ALLOWED_PREFIXES = ("bittensor/", "completions/", "tests/", "scripts/", "codegen/")
CORE_SDIST_ALLOWED_EXACT = frozenset({"PKG-INFO", "pyproject.toml", "Cargo.toml", "Cargo.lock", "README.md", "README.rst", "LICENSE"})
CORE_SDIST_ALLOWED_PREFIXES = (
    "sdk/bittensor-core/",
    "sdk/bittensor-core-py/",
    "primitives/",
    "support/",
    "tools/pq-migration-prover/seed-statement/",
    "vendor/",
    "pallets/",
    "common/",
)
_EXTERNAL_VENDOR_PREFIXES = ("vendor/polkadot-sdk/", "vendor/frontier/")


def _discover_core_path_deps() -> tuple[tuple[str, ...], tuple[str, ...]]:
    """H1: derive packaged local path dependency prefixes & src/ roots from Cargo manifests."""
    workspace_deps: dict[str, str] = {}
    root_cargo = Path("Cargo.toml")
    if root_cargo.is_file():
        try:
            root_data = load_toml_text(root_cargo.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            root_data = {}
        ws_deps = (root_data.get("workspace") or {}).get("dependencies")
        if isinstance(ws_deps, dict):
            for name, spec in ws_deps.items():
                if isinstance(spec, dict) and isinstance(spec.get("path"), str):
                    norm = os.path.normpath(spec["path"]).replace("\\", "/")
                    if norm and not norm.startswith("..") and not norm.startswith("/"):
                        workspace_deps[name] = norm

    discovered_dirs: set[str] = set()
    queue = [Path(m) for m in CORE_MANIFESTS if Path(m).is_file()]
    visited: set[Path] = set()
    while queue:
        manifest_path = queue.pop()
        if manifest_path in visited or not manifest_path.is_file():
            continue
        visited.add(manifest_path)
        try:
            data = load_toml_text(manifest_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        dep_tables: list[dict[str, Any]] = []
        if isinstance(data.get("dependencies"), dict):
            dep_tables.append(data["dependencies"])
        target_tbl = data.get("target")
        if isinstance(target_tbl, dict):
            for cfg_tbl in target_tbl.values():
                if isinstance(cfg_tbl, dict) and isinstance(cfg_tbl.get("dependencies"), dict):
                    dep_tables.append(cfg_tbl["dependencies"])
        crate_dir = manifest_path.parent
        for tbl in dep_tables:
            for dep_name, spec in tbl.items():
                if not isinstance(spec, dict):
                    continue
                target_rel: str | None = None
                if isinstance(spec.get("path"), str):
                    norm = os.path.normpath((crate_dir / spec["path"]).as_posix()).replace("\\", "/")
                    if norm and not norm.startswith("..") and not norm.startswith("/"):
                        target_rel = norm
                elif spec.get("workspace") is True:
                    ws_key = spec.get("package") if isinstance(spec.get("package"), str) else dep_name
                    target_rel = workspace_deps.get(ws_key)
                if target_rel is None or target_rel in discovered_dirs:
                    continue
                discovered_dirs.add(target_rel)
                child_manifest = Path(target_rel) / "Cargo.toml"
                if child_manifest.is_file():
                    queue.append(child_manifest)

    allowed_prefixes = list(CORE_SDIST_ALLOWED_PREFIXES)
    source_roots = list(CORE_SOURCES)
    for rel_dir in sorted(discovered_dirs):
        prefix = f"{rel_dir}/"
        if not any(prefix.startswith(existing) for existing in allowed_prefixes):
            allowed_prefixes.append(prefix)
        if not prefix.startswith(_EXTERNAL_VENDOR_PREFIXES):
            src_prefix = f"{rel_dir}/src/"
            if src_prefix not in source_roots and (Path(rel_dir) / "src").is_dir():
                source_roots.append(src_prefix)
    return tuple(source_roots), tuple(allowed_prefixes)


def _sdist_member_allowed(
    path: str, *, sdk: bool, allowed_prefixes: tuple[str, ...] | None = None
) -> bool:
    if not path or path.startswith("/") or "\\" in path or "\x00" in path or ".." in path.split("/"):
        return False
    if "/" not in path and path.startswith("LICENSE"):
        return True
    exact = SDK_SDIST_ALLOWED_EXACT if sdk else CORE_SDIST_ALLOWED_EXACT
    prefixes = (SDK_SDIST_ALLOWED_PREFIXES if sdk else CORE_SDIST_ALLOWED_PREFIXES) if allowed_prefixes is None else allowed_prefixes
    return path in exact or path.startswith(prefixes)


def _sdist_dir_allowed(
    rel_dir: str, *, sdk: bool, allowed_prefixes: tuple[str, ...] | None = None
) -> bool:
    """H3: allow directory entries only within or along an ancestor of an allowed sdist prefix."""
    if not rel_dir or rel_dir.startswith("/") or "\\" in rel_dir or "\x00" in rel_dir or ".." in rel_dir.split("/"):
        return False
    prefixes = (SDK_SDIST_ALLOWED_PREFIXES if sdk else CORE_SDIST_ALLOWED_PREFIXES) if allowed_prefixes is None else allowed_prefixes
    dir_prefix = f"{rel_dir}/"
    return any(dir_prefix.startswith(p) or p.startswith(dir_prefix) for p in prefixes)


def download_sdist(entry: dict[str, Any], *, deadline: float | None = None) -> bytes:
    url = entry.get("url")
    if (
        not isinstance(url, str)
        or urlsplit(url).netloc != "files.pythonhosted.org"
        or urlsplit(url).scheme != "https"
    ):
        raise ApiError("invalid PyPI source distribution URL")
    data = fetch_bytes(url, max_bytes=MAX_SDIST_SIZE, deadline=deadline)
    if (
        data is None
        or hashlib.sha256(data).hexdigest() != entry["digests"]["sha256"]
    ):
        raise ApiError("PyPI source distribution size or digest mismatch")
    return data


def source_matches(data: bytes, filename: str, *, sdk: bool) -> bool:
    prefix = "sdk/python/" if sdk else ""
    if sdk:
        roots = SDK_SOURCES
        allowed_prefixes = SDK_SDIST_ALLOWED_PREFIXES
    else:
        roots, allowed_prefixes = _discover_core_path_deps()
    sources = (
        subprocess.check_output(
            ["git", "ls-files", "-z", "--", *(prefix + path for path in roots)]
        )
        .decode()
        .split("\0")
    )
    local = {
        path.removeprefix(prefix): Path(path).read_bytes() for path in sources if path
    }

    def manifest(data: bytes, path: str) -> dict[str, Any]:
        value = load_toml_text(data.decode())
        if path.endswith("Cargo.toml"):
            # Maturin can add this metadata to the bindings manifest.
            value["package"].pop("readme", None)
        elif sdk:
            # L15: reuse shared stable SDK version normalization when inspecting local `.dev0` manifest.
            raw_ver = value["project"]["version"]
            value["project"]["version"] = (
                normalize_stable_sdk_version(raw_ver) if raw_ver.endswith(".dev0") else raw_ver
            )
            # The stable SDK build strips only the monorepo source override.
            value["tool"].get("uv", {}).pop("sources", None)
            if not value["tool"].get("uv"):
                value["tool"].pop("uv", None)
        else:
            # Maturin relocates the Python manifest to the sdist root.
            value["tool"]["maturin"].pop("manifest-path", None)
        return value

    manifests = ("pyproject.toml",) if sdk else ("pyproject.toml", *CORE_MANIFESTS)
    root_name = filename.removesuffix(".tar.gz")
    root = f"{root_name}/"
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        published = {}
        published_files = set()
        total_extracted = 0
        # H3: reuse shared release_archive._iter_validated_tar so entry-count, filename-byte,
        # member/aggregate size caps, non-zero-size directory checks, symlink/traversal rejection,
        # and root prefix enforcement apply to EVERY member before filtering.
        try:
            for member, norm in _iter_validated_tar(
                archive,
                filename,
                expected_root=root_name,
                max_member=MAX_RESPONSE_SIZE,
                max_total=MAX_SDIST_SIZE,
                max_entries=MAX_ENTRIES,
                max_filename_bytes=MAX_FILENAME_BYTES,
                reject_basenames=(),
            ):
                if member.isdir():
                    if norm != root_name and not _sdist_dir_allowed(
                        norm.removeprefix(root), sdk=sdk, allowed_prefixes=allowed_prefixes
                    ):
                        return False
                    continue
                if not norm.startswith(root):
                    return False
                path = norm.removeprefix(root)
                if not _sdist_member_allowed(path, sdk=sdk, allowed_prefixes=allowed_prefixes):
                    return False
                published_files.add(path)
                if not (path.startswith(roots) or path in manifests):
                    continue
                if path in published:
                    raise ApiError("invalid member in PyPI source distribution")
                stream = archive.extractfile(member)
                if stream is None:
                    raise ApiError("invalid member in PyPI source distribution")
                with stream:
                    content = _read_bounded(
                        stream, min(MAX_RESPONSE_SIZE, MAX_SDIST_SIZE - total_extracted), label=path
                    )
                total_extracted += len(content)
                published[path] = content
        except ArchiveEntryLimitError as err:
            raise ApiError("PyPI source distribution exceeds tar entry/filename limits") from err
        except ArchiveSizeLimitError as err:
            raise ApiError("invalid member in PyPI source distribution") from err
        except ValueError:
            return False
    for path in manifests:
        current = (
            "sdk/bittensor-core-py/pyproject.toml"
            if not sdk and path == "pyproject.toml"
            else prefix + path
        )
        if path not in published:
            return False
        shipped = manifest(published.pop(path), path)
        expected = manifest(Path(current).read_bytes(), path)
        if path == "sdk/bittensor-core/Cargo.toml":
            # Cargo omits explicit targets excluded by the crate's package
            # include list. Target paths are relative to this Cargo.toml.
            crate_dir = Path(path).parent
            for key in ("test", "bench", "example"):
                if key not in expected:
                    continue
                kept = [
                    target
                    for target in expected[key]
                    if "path" not in target
                    or (crate_dir / target["path"]).as_posix() in published_files
                ]
                if kept:
                    expected[key] = kept
                else:
                    del expected[key]
        if shipped != expected:
            return False
    return local == published


def check_source(
    *,
    sdk_version: str,
    core_version: str,
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
    base_url: str,
    deadline: float | None = None,
) -> str:
    if not all(VERSION_RE.fullmatch(v) for v in (sdk_version, core_version)):
        raise ValueError("Python versions must be stable X.Y.Z versions")
    raw_get_json = fetch_json
    get_json = lru_cache(maxsize=None)(lambda url: _call_get_json(raw_get_json, url, deadline=deadline))
    sdk = get_json(f"{base_url}/pypi/bittensor/{sdk_version}/json")
    core = get_json(f"{base_url}/pypi/bittensor-core/{core_version}/json")
    if sdk is None and core is None:
        return "Both Python versions are available for a new release."
    if sdk is None or core is None:
        raise IncompleteRelease(
            "the paired release needs two unused versions; one is already on PyPI"
        )

    check_release(
        sdk_version=sdk_version,
        core_version=core_version,
        repository=repository,
        workflows=workflows,
        environment=environment,
        base_url=base_url,
        get_json=get_json,
        deadline=deadline,
    )
    for metadata, package, filename, is_sdk in (
        (sdk, "bittensor", f"bittensor-{sdk_version}.tar.gz", True),
        (core, "bittensor-core", f"bittensor_core-{core_version}.tar.gz", False),
    ):
        entry = _release_files(metadata, package=package)[filename]
        if not source_matches(download_sdist(entry, deadline=deadline), filename, sdk=is_sdk):
            raise IncompleteRelease(
                f"shipped {package} sources differ from PyPI; bump both Python package versions and add release notes"
            )
    return (
        "Shipped Python sources match the published pair; no new Python release needed."
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--sdk-version", required=True)
    parser.add_argument("--core-version", required=True)
    parser.add_argument("--repository", required=True)
    parser.add_argument(
        "--workflow",
        action="append",
        default=None,
        help="Trusted publisher workflow filename. Repeat to allow more than one.",
    )
    parser.add_argument("--environment", default="mainnet")
    parser.add_argument("--base-url", default="https://pypi.org")
    parser.add_argument(
        "--deadline",
        type=float,
        default=None,
        help="Unix epoch deadline after which HTTP fetches abort cleanly (exit 2).",
    )
    parser.add_argument(
        "--check-source",
        action="store_true",
        help="Require a fresh pair or verify the published pair matches this checkout.",
    )
    arguments = parser.parse_args()
    try:
        check = check_source if arguments.check_source else check_release
        verified = check(
            sdk_version=arguments.sdk_version,
            core_version=arguments.core_version,
            repository=arguments.repository,
            workflows=tuple(arguments.workflow or PUBLISHER_WORKFLOWS),
            environment=arguments.environment,
            base_url=arguments.base_url.rstrip("/"),
            deadline=arguments.deadline,
        )
    except IncompleteRelease as error:
        print(f"Python release incomplete: {error}", file=sys.stderr)
        return 1
    except (
        ApiError,
        ValueError,
        OSError,
        tarfile.TarError,
        subprocess.CalledProcessError,
    ) as error:
        print(f"could not verify Python release: {error}", file=sys.stderr)
        return 2
    print(
        verified
        if arguments.check_source
        else f"verified {len(verified)} attested Python release files"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
