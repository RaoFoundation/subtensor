#!/usr/bin/env python3
"""Verify that a release-train artifact is the runtime finalized on chain."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import re
import sys
import zipfile
from pathlib import Path
from typing import Any

_ARCHIVE_SPEC = importlib.util.spec_from_file_location("ts_archive", Path(__file__).with_name("ts-archive.py"))
assert _ARCHIVE_SPEC and _ARCHIVE_SPEC.loader
_ARCHIVE_MOD = importlib.util.module_from_spec(_ARCHIVE_SPEC)
_ARCHIVE_SPEC.loader.exec_module(_ARCHIVE_MOD)
_read_bounded = _ARCHIVE_MOD.read_bounded
_validate_flat_zip = _ARCHIVE_MOD.validate_flat_zip


SHA_RE = re.compile(r"^[0-9a-f]{40}$")
HASH_RE = re.compile(r"^(?:0x)?([0-9a-f]{64})$")
MAX_ARCHIVE_SIZE = 100 * 1024 * 1024
MAX_JSON_SIZE = 2 * 1024 * 1024
MAX_WASM_SIZE = 50 * 1024 * 1024
MAX_CALL_DATA_SIZE = 20 * 1024 * 1024


class ValidationError(ValueError):
    """The artifact does not match the expected immutable release identity."""


def _hash(value: str, name: str) -> str:
    match = HASH_RE.fullmatch(value)
    if match is None:
        raise ValidationError(f"{name} must be a lowercase 32-byte hex digest")
    return match.group(1)


def _object(data: bytes, name: str) -> dict[str, Any]:
    if len(data) > MAX_JSON_SIZE:
        raise ValidationError(f"{name} is unexpectedly large")
    try:
        value = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValidationError(f"{name} is not valid JSON") from error
    if not isinstance(value, dict):
        raise ValidationError(f"{name} must contain a JSON object")
    return value


def _require_equal(actual: object, expected: object, name: str) -> None:
    if actual != expected:
        raise ValidationError(f"{name} is {actual!r}, expected {expected!r}")


def _verify_identity(
    *,
    wasm: bytes,
    pending: dict[str, Any] | None,
    deployment: dict[str, Any] | None,
    digest: dict[str, Any],
    manifest: dict[str, Any] | None,
    expected_spec: int,
    expected_commit: str,
    code_hash: str,
) -> dict[str, object]:
    if pending is None and deployment is None:
        raise ValidationError("release assets missing pending-release.json and deployment.json")
    if pending is not None:
        _require_equal(
            pending.get("expected_spec_version"),
            expected_spec,
            "pending release spec_version",
        )
        _require_equal(pending.get("commit"), expected_commit, "pending release commit")
    if deployment is not None:
        _require_equal(deployment.get("spec_version"), expected_spec, "deployment spec_version")
        _require_equal(deployment.get("commit"), expected_commit, "deployment commit")
        _require_equal(
            _hash(str(deployment.get("code_hash", "")), "deployment code hash"),
            code_hash,
            "deployment code hash",
        )

    wasm_sha256 = hashlib.sha256(wasm).hexdigest()
    wasm_code_hash = hashlib.blake2b(wasm, digest_size=32).hexdigest()
    _require_equal(wasm_code_hash, code_hash, "runtime code hash")
    _require_equal(
        _hash(str(digest.get("sha256", "")), "srtool sha256"),
        wasm_sha256,
        "srtool sha256",
    )

    if manifest is not None:
        _require_equal(manifest.get("spec_version"), expected_spec, "manifest spec_version")
        _require_equal(manifest.get("commit"), expected_commit, "manifest commit")
        _require_equal(
            _hash(str(manifest.get("wasm_sha256", "")), "manifest wasm_sha256"),
            wasm_sha256,
            "manifest wasm_sha256",
        )

    return {
        "spec_version": expected_spec,
        "commit": expected_commit,
        "code_hash": f"0x{wasm_code_hash}",
        "wasm_sha256": wasm_sha256,
    }


def verify_release_dir(
    release_dir: Path,
    *,
    expected_spec: int,
    expected_commit: str,
    expected_code_hash: str,
) -> dict[str, object]:
    """Validate downloaded finalized GitHub release assets against the finalized on-chain runtime."""
    if expected_spec < 0:
        raise ValidationError("expected spec_version must be non-negative")
    if SHA_RE.fullmatch(expected_commit) is None:
        raise ValidationError("expected commit must be a lowercase 40-byte Git SHA")
    code_hash = _hash(expected_code_hash, "expected code hash")

    def read_file(name: str, limit: int, *, required: bool = True) -> bytes | None:
        path = release_dir / name
        if not path.is_file():
            if required:
                raise ValidationError(f"release assets missing {name}")
            return None
        size = path.stat().st_size
        if not 0 < size <= limit:
            raise ValidationError(f"{name} has an invalid size")
        try:
            with path.open("rb") as fh:
                return _read_bounded(fh, limit, label=name)
        except (OSError, ValueError) as error:
            raise ValidationError(str(error)) from error

    wasm = read_file("subtensor.wasm", MAX_WASM_SIZE)
    assert wasm is not None
    digest = _object(read_file("subtensor-digest.json", MAX_JSON_SIZE) or b"", "subtensor-digest.json")
    pending_raw = read_file("pending-release.json", MAX_JSON_SIZE, required=False)
    pending = _object(pending_raw, "pending-release.json") if pending_raw is not None else None
    deployment_raw = read_file("deployment.json", MAX_JSON_SIZE, required=False)
    deployment = _object(deployment_raw, "deployment.json") if deployment_raw is not None else None
    manifest_raw = read_file("upgrade-manifest.json", MAX_JSON_SIZE, required=False)
    manifest = _object(manifest_raw, "upgrade-manifest.json") if manifest_raw is not None else None
    return _verify_identity(
        wasm=wasm,
        pending=pending,
        deployment=deployment,
        digest=digest,
        manifest=manifest,
        expected_spec=expected_spec,
        expected_commit=expected_commit,
        code_hash=code_hash,
    )


def verify_archive(
    archive: Path,
    *,
    expected_spec: int,
    expected_commit: str,
    expected_code_hash: str,
) -> dict[str, object]:
    """Validate an Actions artifact zip and return its verified identity."""
    if expected_spec < 0:
        raise ValidationError("expected spec_version must be non-negative")
    if SHA_RE.fullmatch(expected_commit) is None:
        raise ValidationError("expected commit must be a lowercase 40-byte Git SHA")
    code_hash = _hash(expected_code_hash, "expected code hash")

    try:
        artifact = zipfile.ZipFile(archive)
    except (OSError, zipfile.BadZipFile) as error:
        raise ValidationError("artifact is not a readable zip file") from error

    with artifact:
        try:
            files = _validate_flat_zip(
                artifact,
                max_member=MAX_ARCHIVE_SIZE,
                max_total=MAX_ARCHIVE_SIZE,
                allow_dirs=True,
            )
        except ValueError as error:
            raise ValidationError(str(error)) from error

        required = {
            "subtensor.wasm",
            "subtensor-digest.json",
            "proxy_proxy_blob.hex",
            "pending-release.json",
            "upgrade-manifest.json",
        }
        missing = sorted(required - files.keys())
        if missing:
            raise ValidationError(f"artifact is missing: {', '.join(missing)}")

        def read_member(info: zipfile.ZipInfo, limit: int) -> bytes:
            try:
                with artifact.open(info, "r") as fh:
                    return _read_bounded(fh, limit, label=info.filename)
            except ValueError as error:
                raise ValidationError(str(error)) from error

        wasm_info = files["subtensor.wasm"]
        if not 0 < wasm_info.file_size <= MAX_WASM_SIZE:
            raise ValidationError("subtensor.wasm has an invalid size")
        wasm = read_member(wasm_info, MAX_WASM_SIZE)

        call_data_info = files["proxy_proxy_blob.hex"]
        if not 0 < call_data_info.file_size <= MAX_CALL_DATA_SIZE:
            raise ValidationError("proxy_proxy_blob.hex has an invalid size")
        _ = read_member(call_data_info, MAX_CALL_DATA_SIZE)

        pending = _object(
            read_member(files["pending-release.json"], MAX_JSON_SIZE), "pending-release.json"
        )
        digest = _object(
            read_member(files["subtensor-digest.json"], MAX_JSON_SIZE), "subtensor-digest.json"
        )
        manifest = _object(
            read_member(files["upgrade-manifest.json"], MAX_JSON_SIZE), "upgrade-manifest.json"
        )

    return _verify_identity(
        wasm=wasm,
        pending=pending,
        deployment=None,
        digest=digest,
        manifest=manifest,
        expected_spec=expected_spec,
        expected_commit=expected_commit,
        code_hash=code_hash,
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", nargs="?", type=Path)
    parser.add_argument("--release-dir", type=Path, default=None)
    parser.add_argument("--spec", type=int, required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--code-hash", required=True)
    arguments = parser.parse_args()
    if bool(arguments.archive) == bool(arguments.release_dir):
        print("specify exactly one of archive or --release-dir", file=sys.stderr)
        return 2
    try:
        if arguments.release_dir is not None:
            result = verify_release_dir(
                arguments.release_dir,
                expected_spec=arguments.spec,
                expected_commit=arguments.commit,
                expected_code_hash=arguments.code_hash,
            )
        else:
            result = verify_archive(
                arguments.archive,
                expected_spec=arguments.spec,
                expected_commit=arguments.commit,
                expected_code_hash=arguments.code_hash,
            )
    except ValidationError as error:
        print(f"invalid release artifact: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
