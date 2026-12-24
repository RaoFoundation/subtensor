#!/usr/bin/env python3
"""Verify that a release-train artifact is the runtime finalized on chain."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import zipfile
from pathlib import Path
from typing import Any

from release_archive import (
    SHA_RE,
    open_bounded_zip as _open_bounded_zip,
    read_bounded as _read_bounded,
    validate_flat_zip as _validate_flat_zip,
)


HASH_RE = re.compile(r"^(?:0x)?([0-9a-f]{64})$")
HEX_BLOB_RE = re.compile(r"^(?:0x)?([0-9a-fA-F]{2})+$")
MAX_ARCHIVE_SIZE = 100 * 1024 * 1024
MAX_JSON_SIZE = 2 * 1024 * 1024
MAX_WASM_SIZE = 50 * 1024 * 1024
MAX_CALL_DATA_SIZE = 20 * 1024 * 1024
ASSET_SIZE_LIMITS: dict[str, int] = {
    "subtensor.wasm": MAX_WASM_SIZE,
    "subtensor-digest.json": MAX_JSON_SIZE,
    "proxy_proxy_blob.hex": MAX_CALL_DATA_SIZE,
    "pending-release.json": MAX_JSON_SIZE,
    "deployment.json": MAX_JSON_SIZE,
    "upgrade-manifest.json": MAX_JSON_SIZE,
}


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
    if type(actual) is not type(expected) or actual != expected:
        raise ValidationError(f"{name} is {actual!r}, expected {expected!r}")


def _call_blob_hash(call_data: bytes) -> str:
    """M1: validate proxy_proxy_blob.hex as strict hex and return its lowercase Blake2-256 digest."""
    try:
        text = call_data.decode("ascii").strip()
    except UnicodeDecodeError as err:
        raise ValidationError("proxy_proxy_blob.hex must be valid ASCII hex") from err
    if HEX_BLOB_RE.fullmatch(text) is None:
        raise ValidationError("proxy_proxy_blob.hex must contain non-empty even-length hex")
    raw = bytes.fromhex(text.removeprefix("0x"))
    return hashlib.blake2b(raw, digest_size=32).hexdigest()


def _verify_identity(
    *,
    wasm: bytes,
    call_data: bytes | None,
    pending: dict[str, Any] | None,
    deployment: dict[str, Any] | None,
    digest: dict[str, Any],
    manifest: dict[str, Any] | None,
    expected_spec: int,
    expected_commit: str,
    code_hash: str,
    require_call_hash: bool = False,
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

    # M1: verify proxy_proxy_blob.hex is strict hex and matches pending-release.json & upgrade-manifest.json callHash.
    pending_prop = pending.get("proposal") if isinstance(pending, dict) else None
    pending_call_hash = (
        _hash(str(pending_prop.get("callHash", "")), "pending release callHash")
        if isinstance(pending_prop, dict) and "callHash" in pending_prop
        else None
    )
    manifest_call_hash = (
        _hash(str(manifest.get("call_hash", "")), "manifest call_hash")
        if isinstance(manifest, dict) and "call_hash" in manifest
        else None
    )
    manifest_prop = manifest.get("proposal") if isinstance(manifest, dict) else None
    manifest_prop_hash = (
        _hash(str(manifest_prop.get("callHash", "")), "manifest proposal callHash")
        if isinstance(manifest_prop, dict) and "callHash" in manifest_prop
        else None
    )
    if pending_call_hash is not None and manifest_call_hash is not None:
        _require_equal(manifest_call_hash, pending_call_hash, "manifest call_hash")
    if manifest_call_hash is not None and manifest_prop_hash is not None:
        _require_equal(manifest_prop_hash, manifest_call_hash, "manifest proposal callHash")
    if call_data is not None:
        blob_call_hash = _call_blob_hash(call_data)
        if require_call_hash and pending_call_hash is None:
            raise ValidationError("pending-release.json missing proposal.callHash")
        if require_call_hash and manifest_call_hash is None:
            raise ValidationError("upgrade-manifest.json missing call_hash")
        if pending_call_hash is not None:
            _require_equal(blob_call_hash, pending_call_hash, "proxy_proxy_blob.hex call hash vs pending-release.json")
        if manifest_call_hash is not None:
            _require_equal(blob_call_hash, manifest_call_hash, "proxy_proxy_blob.hex call hash vs upgrade-manifest.json")
    elif require_call_hash:
        raise ValidationError("missing proxy_proxy_blob.hex")

    return {
        "spec_version": expected_spec,
        "commit": expected_commit,
        "code_hash": f"0x{wasm_code_hash}",
        "wasm_sha256": wasm_sha256,
    }


def _validate_expected_args(expected_spec: int, expected_commit: str, expected_code_hash: str) -> str:
    if expected_spec < 0:
        raise ValidationError("expected spec_version must be non-negative")
    if SHA_RE.fullmatch(expected_commit) is None:
        raise ValidationError("expected commit must be a lowercase 40-character hex Git SHA")
    return _hash(expected_code_hash, "expected code hash")


def validate_release_assets_metadata(release_json: dict[str, Any]) -> dict[str, dict[str, Any]]:
    """L16: pre-validate advertised GitHub release asset sizes before downloading."""
    assets = release_json.get("assets")
    if not isinstance(assets, list):
        raise ValidationError("GitHub release metadata missing assets list")
    found: dict[str, dict[str, Any]] = {}
    for asset in assets:
        if not isinstance(asset, dict):
            continue
        name = asset.get("name")
        if not isinstance(name, str) or name not in ASSET_SIZE_LIMITS:
            continue
        if name in found:
            raise ValidationError(f"GitHub release has duplicate asset {name}")
        size = asset.get("size")
        limit = ASSET_SIZE_LIMITS[name]
        if type(size) is not int or not 0 < size <= limit:
            raise ValidationError(f"GitHub release asset {name} has invalid advertised size {size!r} (limit {limit})")
        asset_id = asset.get("id")
        if type(asset_id) is not int or asset_id <= 0:
            raise ValidationError(f"GitHub release asset {name} missing positive integer id")
        found[name] = {"id": asset_id, "size": size, "limit": limit}
    for required in ("subtensor.wasm", "subtensor-digest.json"):
        if required not in found:
            raise ValidationError(f"GitHub release missing required asset {required}")
    if "pending-release.json" not in found and "deployment.json" not in found:
        raise ValidationError("GitHub release missing pending-release.json and deployment.json")
    if "pending-release.json" in found:
        for req in ("proxy_proxy_blob.hex", "upgrade-manifest.json"):
            if req not in found:
                raise ValidationError(f"GitHub release with pending-release.json missing required asset {req}")
    return found


def verify_release_dir(
    release_dir: Path,
    *,
    expected_spec: int,
    expected_commit: str,
    expected_code_hash: str,
) -> dict[str, object]:
    """Validate downloaded finalized GitHub release assets against the finalized on-chain runtime."""
    code_hash = _validate_expected_args(expected_spec, expected_commit, expected_code_hash)

    def read_file(name: str, limit: int, *, required: bool = True) -> bytes | None:
        path = release_dir / name
        if path.is_symlink() or not path.is_file():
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
    has_pending = pending is not None
    # M2: require call blob, manifest, and full call-hash verification whenever pending-release.json
    # exists, preserving deployment.json-only legacy releases when pending-release.json is absent.
    call_data = read_file("proxy_proxy_blob.hex", MAX_CALL_DATA_SIZE, required=has_pending)
    deployment_raw = read_file("deployment.json", MAX_JSON_SIZE, required=False)
    deployment = _object(deployment_raw, "deployment.json") if deployment_raw is not None else None
    manifest_raw = read_file("upgrade-manifest.json", MAX_JSON_SIZE, required=has_pending)
    manifest = _object(manifest_raw, "upgrade-manifest.json") if manifest_raw is not None else None
    return _verify_identity(
        wasm=wasm,
        call_data=call_data,
        pending=pending,
        deployment=deployment,
        digest=digest,
        manifest=manifest,
        expected_spec=expected_spec,
        expected_commit=expected_commit,
        code_hash=code_hash,
        require_call_hash=has_pending,
    )


def verify_archive(
    archive: Path,
    *,
    expected_spec: int,
    expected_commit: str,
    expected_code_hash: str,
) -> dict[str, object]:
    """Validate an Actions artifact zip and return its verified identity."""
    code_hash = _validate_expected_args(expected_spec, expected_commit, expected_code_hash)

    try:
        artifact = _open_bounded_zip(archive, max_archive_bytes=MAX_ARCHIVE_SIZE)
    except (OSError, ValueError, zipfile.BadZipFile) as error:
        raise ValidationError(f"artifact is not a valid bounded zip file: {error}") from error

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
        call_data = read_member(call_data_info, MAX_CALL_DATA_SIZE)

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
        call_data=call_data,
        pending=pending,
        deployment=None,
        digest=digest,
        manifest=manifest,
        expected_spec=expected_spec,
        expected_commit=expected_commit,
        code_hash=code_hash,
        require_call_hash=True,
    )


def main() -> int:
    if len(sys.argv) == 2 and sys.argv[1] == "--check-release-assets":
        try:
            release_obj = _object(sys.stdin.buffer.read(MAX_JSON_SIZE + 1), "release metadata")
            validated = validate_release_assets_metadata(release_obj)
        except ValidationError as error:
            print(f"invalid release assets metadata: {error}", file=sys.stderr)
            return 1
        print(json.dumps(validated, sort_keys=True))
        return 0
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
