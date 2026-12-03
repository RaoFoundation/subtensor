#!/usr/bin/env python3
"""Verify that a release-train artifact is the runtime finalized on chain."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import stat
import sys
import zipfile
from pathlib import Path
from typing import Any


SHA_RE = re.compile(r"^[0-9a-f]{40}$")
HASH_RE = re.compile(r"^(?:0x)?([0-9a-f]{64})$")
REPO_RE = re.compile(r"^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$")
MAX_ARCHIVE_SIZE = 100 * 1024 * 1024
MAX_JSON_SIZE = 2 * 1024 * 1024
MAX_WASM_SIZE = 50 * 1024 * 1024
MAX_CALL_DATA_SIZE = 20 * 1024 * 1024
MAX_METADATA_SIZE = 16 * 1024 * 1024
METADATA_MAGIC = b"meta"
METADATA_MANIFEST = "metadata-manifest.json"
METADATA_SPECS = (
    ("v15", 15, "metadata-v15.scale"),
    ("v16", 16, "metadata-v16.scale"),
)
CORE_ASSET_KEYS = (
    ("wasm", "subtensor.wasm"),
    ("digest", "subtensor-digest.json"),
    ("call_data", "proxy_proxy_blob.hex"),
    ("pending_release", "pending-release.json"),
    ("manifest", "upgrade-manifest.json"),
)
METADATA_ASSET_KEYS = (
    ("metadata_v15", "metadata-v15.scale"),
    ("metadata_v16", "metadata-v16.scale"),
    ("metadata_manifest", METADATA_MANIFEST),
)


class ValidationError(ValueError):
    """The artifact does not match the expected immutable release identity."""


def _hash(value: str, name: str) -> str:
    match = HASH_RE.fullmatch(value)
    if match is None:
        raise ValidationError(f"{name} must be a lowercase 32-byte hex digest")
    return match.group(1)


def _no_duplicate_keys(pairs: list[tuple[str, Any]], name: str) -> dict[str, Any]:
    obj: dict[str, Any] = {}
    for key, value in pairs:
        if key in obj:
            raise ValidationError(f"{name} contains duplicate JSON key {key!r}")
        obj[key] = value
    return obj


def _reject_json_constant(token: str, name: str) -> Any:
    raise ValidationError(f"{name} contains non-standard JSON constant {token!r}")


def _object(data: bytes, name: str) -> dict[str, Any]:
    if len(data) > MAX_JSON_SIZE:
        raise ValidationError(f"{name} is unexpectedly large")
    try:
        value = json.loads(
            data,
            object_pairs_hook=lambda pairs: _no_duplicate_keys(pairs, name),
            parse_constant=lambda token: _reject_json_constant(token, name),
        )
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValidationError(f"{name} is not valid JSON") from error
    if not isinstance(value, dict):
        raise ValidationError(f"{name} must contain a JSON object")
    return value


def _require_equal(actual: object, expected: object, name: str) -> None:
    if type(actual) is not type(expected) or actual != expected:
        raise ValidationError(f"{name} is {actual!r}, expected {expected!r}")


def _read_regular_file(path: Path, *, max_size: int, name: str) -> bytes:
    if path.is_symlink() or not path.is_file():
        raise ValidationError(f"{name} must be a regular non-symlink file")
    size = path.stat().st_size
    if not 0 < size <= max_size:
        raise ValidationError(f"{name} has an invalid size")
    return path.read_bytes()


def _verify_expected_metadata_dir(
    expected_dir: Path,
    *,
    expected_spec: int,
    expected_commit: str,
    wasm_sha256: str,
    wasm_code_hash: str,
    metadata_blobs: dict[str, bytes],
    archive_manifest_bytes: bytes,
) -> None:
    """Compare archive metadata byte-for-byte against an isolated WASM export."""
    if expected_dir.is_symlink() or not expected_dir.is_dir():
        raise ValidationError(
            "expected metadata directory must be a non-symlink directory"
        )
    ref_manifest_bytes = _read_regular_file(
        expected_dir / METADATA_MANIFEST,
        max_size=MAX_JSON_SIZE,
        name=f"expected {METADATA_MANIFEST}",
    )
    ref_manifest = _object(ref_manifest_bytes, f"expected {METADATA_MANIFEST}")
    _require_equal(
        ref_manifest.get("kind"),
        "runtime-metadata-manifest",
        "expected metadata manifest kind",
    )
    _require_equal(
        ref_manifest.get("spec_version"),
        expected_spec,
        "expected metadata manifest spec_version",
    )
    if ref_manifest.get("commit") is not None:
        _require_equal(
            ref_manifest.get("commit"),
            expected_commit,
            "expected metadata manifest commit",
        )
    _require_equal(
        _hash(
            str(ref_manifest.get("wasm_sha256", "")),
            "expected metadata manifest wasm_sha256",
        ),
        wasm_sha256,
        "expected metadata manifest wasm_sha256",
    )
    _require_equal(
        _hash(
            str(ref_manifest.get("wasm_code_hash", "")),
            "expected metadata manifest wasm_code_hash",
        ),
        wasm_code_hash,
        "expected metadata manifest wasm_code_hash",
    )
    ref_entries = ref_manifest.get("metadata")
    if not isinstance(ref_entries, dict):
        raise ValidationError("expected metadata manifest missing 'metadata' object")

    for key, version, filename in METADATA_SPECS:
        ref_raw = _read_regular_file(
            expected_dir / filename,
            max_size=MAX_METADATA_SIZE,
            name=f"expected {filename}",
        )
        if len(ref_raw) <= 5 or ref_raw[:4] != METADATA_MAGIC or ref_raw[4] != version:
            raise ValidationError(
                f"expected {filename} does not start with SCALE 'meta' V{version} header"
            )
        ref_entry = ref_entries.get(key)
        if not isinstance(ref_entry, dict):
            raise ValidationError(f"expected metadata manifest missing {key!r} entry")
        _require_equal(ref_entry.get("file"), filename, f"expected metadata {key} file")
        _require_equal(
            ref_entry.get("version"), version, f"expected metadata {key} version"
        )
        _require_equal(
            ref_entry.get("bytes"), len(ref_raw), f"expected metadata {key} bytes"
        )
        ref_sha256 = hashlib.sha256(ref_raw).hexdigest()
        _require_equal(
            _hash(str(ref_entry.get("sha256", "")), f"expected metadata {key} sha256"),
            ref_sha256,
            f"expected metadata {key} sha256",
        )
        if metadata_blobs[filename] != ref_raw:
            raise ValidationError(
                f"{filename} does not match independently exported metadata for verified WASM"
            )

    if archive_manifest_bytes != ref_manifest_bytes:
        raise ValidationError(
            "archive metadata-manifest.json bytes do not match isolated WASM export"
        )


def verify_archive(
    archive: Path,
    *,
    expected_spec: int,
    expected_commit: str,
    expected_code_hash: str,
    expected_repo: str | None = None,
    require_metadata: bool = False,
    expected_metadata_dir: Path | None = None,
    expected_metadata_hashes: dict[str, str] | None = None,
    expected_metadata_manifest_sha256: str | None = None,
    defer_metadata_binding: bool = False,
    extract_verified_wasm: Path | None = None,
    extract_verified_dir: Path | None = None,
) -> dict[str, object]:
    """Validate an Actions artifact zip and return its verified identity."""
    if expected_spec < 0:
        raise ValidationError("expected spec_version must be non-negative")
    if SHA_RE.fullmatch(expected_commit) is None:
        raise ValidationError("expected commit must be a lowercase 40-byte Git SHA")
    code_hash = _hash(expected_code_hash, "expected code hash")
    if expected_repo is not None and REPO_RE.fullmatch(expected_repo) is None:
        raise ValidationError("expected repo must be in 'owner/name' format")

    if defer_metadata_binding and (
        expected_metadata_dir is not None
        or expected_metadata_hashes is not None
        or expected_metadata_manifest_sha256 is not None
    ):
        raise ValidationError(
            "defer_metadata_binding cannot be combined with expected metadata bindings"
        )

    if (expected_metadata_hashes is None) != (
        expected_metadata_manifest_sha256 is None
    ):
        raise ValidationError(
            "hash-based metadata binding requires all three digests: "
            "expected_metadata_hashes ('v15', 'v16') and expected_metadata_manifest_sha256"
        )

    normalized_expected_hashes: dict[str, str] | None = None
    normalized_expected_manifest_sha256: str | None = None
    if expected_metadata_hashes is not None:
        assert expected_metadata_manifest_sha256 is not None
        expected_keys = {key for key, _, _ in METADATA_SPECS}
        if set(expected_metadata_hashes.keys()) != expected_keys:
            raise ValidationError(
                f"expected_metadata_hashes must define exactly {sorted(expected_keys)}"
            )
        normalized_expected_hashes = {
            key: _hash(str(expected_metadata_hashes[key]), f"expected metadata {key} sha256")
            for key in sorted(expected_keys)
        }
        normalized_expected_manifest_sha256 = _hash(
            expected_metadata_manifest_sha256,
            "expected metadata manifest sha256",
        )

    # Explicit expected metadata bindings always require metadata in the archive.
    if (
        expected_metadata_dir is not None
        or normalized_expected_hashes is not None
        or normalized_expected_manifest_sha256 is not None
    ):
        require_metadata = True

    try:
        artifact = zipfile.ZipFile(archive)
    except (OSError, zipfile.BadZipFile) as error:
        raise ValidationError("artifact is not a readable zip file") from error

    metadata_manifest: dict[str, Any] | None = None
    metadata_manifest_bytes: bytes | None = None
    metadata_blobs: dict[str, bytes] = {}
    verified_files: dict[str, bytes] = {}
    with artifact:
        files: dict[str, zipfile.ZipInfo] = {}
        total_size = 0
        for member in artifact.infolist():
            if member.is_dir():
                continue
            name = member.filename
            mode = member.external_attr >> 16
            if stat.S_ISLNK(mode):
                raise ValidationError(f"artifact contains symlink member {name!r}")
            if (
                not name
                or "/" in name
                or "\\" in name
                or "\x00" in name
                or name in {".", ".."}
                or Path(name).name != name
            ):
                raise ValidationError(f"artifact contains unsafe member {name!r}")
            if name in files:
                raise ValidationError(f"artifact contains duplicate member {name!r}")
            total_size += member.file_size
            files[name] = member
        if total_size > MAX_ARCHIVE_SIZE:
            raise ValidationError("artifact expands beyond the size limit")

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

        wasm_info = files["subtensor.wasm"]
        if not 0 < wasm_info.file_size <= MAX_WASM_SIZE:
            raise ValidationError("subtensor.wasm has an invalid size")
        wasm = artifact.read(wasm_info)

        call_data_info = files["proxy_proxy_blob.hex"]
        if not 0 < call_data_info.file_size <= MAX_CALL_DATA_SIZE:
            raise ValidationError("proxy_proxy_blob.hex has an invalid size")
        call_data_bytes = artifact.read(call_data_info)

        pending_bytes = artifact.read(files["pending-release.json"])
        pending = _object(pending_bytes, "pending-release.json")
        digest_bytes = artifact.read(files["subtensor-digest.json"])
        digest = _object(digest_bytes, "subtensor-digest.json")
        manifest_bytes = artifact.read(files["upgrade-manifest.json"])
        manifest = _object(manifest_bytes, "upgrade-manifest.json")

        verified_files.update(
            {
                "subtensor.wasm": wasm,
                "subtensor-digest.json": digest_bytes,
                "proxy_proxy_blob.hex": call_data_bytes,
                "pending-release.json": pending_bytes,
                "upgrade-manifest.json": manifest_bytes,
            }
        )

        metadata_members = {
            METADATA_MANIFEST,
            *(filename for _, _, filename in METADATA_SPECS),
        }
        manifest_assets = manifest.get("assets")
        has_metadata_assets = isinstance(manifest_assets, dict) and any(
            key.startswith("metadata_") for key in manifest_assets
        )
        has_metadata = (
            require_metadata
            or bool(metadata_members & files.keys())
            or "metadata" in manifest
            or has_metadata_assets
        )
        allowed_members = required | (metadata_members if has_metadata else set())
        unexpected = sorted(files.keys() - allowed_members)
        if unexpected:
            raise ValidationError(
                f"artifact contains unexpected member(s): {', '.join(unexpected)}"
            )
        if has_metadata:
            missing_meta = sorted(metadata_members - files.keys())
            if missing_meta:
                raise ValidationError(
                    f"artifact is missing metadata files: {', '.join(missing_meta)}"
                )
            metadata_manifest_bytes = artifact.read(files[METADATA_MANIFEST])
            metadata_manifest = _object(metadata_manifest_bytes, METADATA_MANIFEST)
            verified_files[METADATA_MANIFEST] = metadata_manifest_bytes
            for _, _, filename in METADATA_SPECS:
                info = files[filename]
                if not 0 < info.file_size <= MAX_METADATA_SIZE:
                    raise ValidationError(f"{filename} has an invalid size")
                blob = artifact.read(info)
                metadata_blobs[filename] = blob
                verified_files[filename] = blob

    _require_equal(
        pending.get("expected_spec_version"),
        expected_spec,
        "pending release spec_version",
    )
    _require_equal(pending.get("commit"), expected_commit, "pending release commit")

    wasm_sha256 = hashlib.sha256(wasm).hexdigest()
    wasm_code_hash = hashlib.blake2b(wasm, digest_size=32).hexdigest()
    _require_equal(wasm_code_hash, code_hash, "runtime code hash")
    _require_equal(
        _hash(str(digest.get("sha256", "")), "srtool sha256"),
        wasm_sha256,
        "srtool sha256",
    )

    _require_equal(manifest.get("spec_version"), expected_spec, "manifest spec_version")
    _require_equal(manifest.get("commit"), expected_commit, "manifest commit")
    _require_equal(
        _hash(str(manifest.get("wasm_sha256", "")), "manifest wasm_sha256"),
        wasm_sha256,
        "manifest wasm_sha256",
    )

    expected_tag = f"v{expected_spec}"
    expected_release_base: str | None = None
    if expected_repo is not None:
        expected_release_base = (
            f"https://github.com/{expected_repo}/releases/download/{expected_tag}"
        )
        if "repo" in manifest:
            _require_equal(manifest.get("repo"), expected_repo, "manifest repo")
        if "tag" in manifest:
            _require_equal(manifest.get("tag"), expected_tag, "manifest tag")
        manifest_assets = manifest.get("assets")
        if isinstance(manifest_assets, dict):
            for asset_key, expected_name in CORE_ASSET_KEYS:
                if has_metadata or asset_key in manifest_assets:
                    _require_equal(
                        manifest_assets.get(asset_key),
                        f"{expected_release_base}/{expected_name}",
                        f"upgrade manifest assets.{asset_key}",
                    )

    result: dict[str, object] = {
        "spec_version": expected_spec,
        "commit": expected_commit,
        "code_hash": f"0x{wasm_code_hash}",
        "wasm_sha256": wasm_sha256,
    }

    if metadata_manifest is not None:
        _require_equal(
            metadata_manifest.get("kind"),
            "runtime-metadata-manifest",
            "metadata manifest kind",
        )
        _require_equal(
            metadata_manifest.get("spec_version"),
            expected_spec,
            "metadata manifest spec_version",
        )
        _require_equal(
            metadata_manifest.get("commit"),
            expected_commit,
            "metadata manifest commit",
        )
        _require_equal(
            _hash(
                str(metadata_manifest.get("wasm_sha256", "")),
                "metadata manifest wasm_sha256",
            ),
            wasm_sha256,
            "metadata manifest wasm_sha256",
        )
        _require_equal(
            _hash(
                str(metadata_manifest.get("wasm_code_hash", "")),
                "metadata manifest wasm_code_hash",
            ),
            wasm_code_hash,
            "metadata manifest wasm_code_hash",
        )
        entries = metadata_manifest.get("metadata")
        if not isinstance(entries, dict):
            raise ValidationError("metadata manifest missing 'metadata' object")

        verified_metadata: dict[str, dict[str, object]] = {}
        for key, version, filename in METADATA_SPECS:
            raw = metadata_blobs[filename]
            if len(raw) <= 5 or raw[:4] != METADATA_MAGIC or raw[4] != version:
                raise ValidationError(
                    f"{filename} does not start with SCALE 'meta' V{version} header"
                )
            entry = entries.get(key)
            if not isinstance(entry, dict):
                raise ValidationError(f"metadata manifest missing {key!r} entry")
            _require_equal(entry.get("file"), filename, f"metadata {key} file")
            _require_equal(entry.get("version"), version, f"metadata {key} version")
            _require_equal(entry.get("bytes"), len(raw), f"metadata {key} bytes")
            meta_sha256 = hashlib.sha256(raw).hexdigest()
            _require_equal(
                _hash(str(entry.get("sha256", "")), f"metadata {key} sha256"),
                meta_sha256,
                f"metadata {key} sha256",
            )
            verified_metadata[key] = {
                "file": filename,
                "version": version,
                "bytes": len(raw),
                "sha256": meta_sha256,
            }

        _require_equal(
            manifest.get("metadata"),
            entries,
            "upgrade manifest metadata",
        )
        if expected_repo is None or expected_release_base is None:
            raise ValidationError(
                "expected_repo is required to bind upgrade manifest metadata asset URLs"
            )
        _require_equal(manifest.get("repo"), expected_repo, "upgrade manifest repo")
        _require_equal(manifest.get("tag"), expected_tag, "upgrade manifest tag")
        manifest_assets = manifest.get("assets")
        if not isinstance(manifest_assets, dict):
            raise ValidationError("upgrade manifest missing 'assets' object")
        for asset_key, expected_name in METADATA_ASSET_KEYS:
            expected_url = f"{expected_release_base}/{expected_name}"
            _require_equal(
                manifest_assets.get(asset_key),
                expected_url,
                f"upgrade manifest assets.{asset_key}",
            )

        # Bind the archive's metadata bytes to an independent isolated export
        # from the verified WASM. Fail closed if no independent binding was
        # supplied (unless explicitly deferred for candidate selection only).
        bound = False
        if expected_metadata_dir is not None:
            assert metadata_manifest_bytes is not None
            _verify_expected_metadata_dir(
                expected_metadata_dir,
                expected_spec=expected_spec,
                expected_commit=expected_commit,
                wasm_sha256=wasm_sha256,
                wasm_code_hash=wasm_code_hash,
                metadata_blobs=metadata_blobs,
                archive_manifest_bytes=metadata_manifest_bytes,
            )
            bound = True
        if normalized_expected_hashes is not None:
            assert normalized_expected_manifest_sha256 is not None
            assert metadata_manifest_bytes is not None
            for key, _, _ in METADATA_SPECS:
                _require_equal(
                    verified_metadata[key]["sha256"],
                    normalized_expected_hashes[key],
                    f"verified metadata {key} sha256",
                )
            _require_equal(
                hashlib.sha256(metadata_manifest_bytes).hexdigest(),
                normalized_expected_manifest_sha256,
                "verified metadata-manifest.json sha256",
            )
            bound = True
        if not bound and not defer_metadata_binding:
            raise ValidationError(
                "archive contains metadata that is not bound to the verified runtime; "
                "supply --expected-metadata-dir or all three of "
                "--expected-v15-sha256/--expected-v16-sha256/--expected-manifest-sha256"
            )

        result["metadata"] = verified_metadata
        result["metadata_bound"] = bound

    if extract_verified_wasm is not None:
        if extract_verified_wasm.is_symlink():
            raise ValidationError("extract_verified_wasm target must not be a symlink")
        extract_verified_wasm.parent.mkdir(parents=True, exist_ok=True)
        extract_verified_wasm.write_bytes(wasm)

    if extract_verified_dir is not None:
        if extract_verified_dir.is_symlink() or extract_verified_dir.exists():
            raise ValidationError(
                "extract_verified_dir must be a fresh path that does not already exist"
            )
        extract_verified_dir.mkdir(parents=True, exist_ok=False)
        for filename, payload in sorted(verified_files.items()):
            (extract_verified_dir / filename).write_bytes(payload)

    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    parser.add_argument("--spec", type=int, required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--code-hash", required=True)
    parser.add_argument(
        "--repo",
        required=True,
        help="GitHub repository slug ('owner/name') expected in upgrade-manifest.json asset URLs.",
    )
    parser.add_argument("--require-metadata", action="store_true")
    parser.add_argument(
        "--expected-metadata-dir",
        type=Path,
        default=None,
        help="Directory containing metadata independently exported from the verified WASM.",
    )
    parser.add_argument(
        "--expected-v15-sha256",
        default=None,
        help="Expected SHA-256 of metadata-v15.scale from an isolated WASM export.",
    )
    parser.add_argument(
        "--expected-v16-sha256",
        default=None,
        help="Expected SHA-256 of metadata-v16.scale from an isolated WASM export.",
    )
    parser.add_argument(
        "--expected-manifest-sha256",
        default=None,
        help="Expected SHA-256 of metadata-manifest.json from an isolated WASM export.",
    )
    parser.add_argument(
        "--defer-metadata-binding",
        action="store_true",
        help=(
            "Candidate-selection only: validate archive structure before an isolated "
            "export binds metadata to the finalized WASM. Never use for publication."
        ),
    )
    parser.add_argument(
        "--extract-verified-wasm",
        type=Path,
        default=None,
        help="Write the verified subtensor.wasm bytes to this path after validation succeeds.",
    )
    parser.add_argument(
        "--extract-verified-dir",
        type=Path,
        default=None,
        help=(
            "Create this fresh directory and write only the exact validated archive "
            "members from memory after validation succeeds."
        ),
    )
    arguments = parser.parse_args()

    expected_hashes: dict[str, str] | None = None
    hash_args = (
        arguments.expected_v15_sha256,
        arguments.expected_v16_sha256,
        arguments.expected_manifest_sha256,
    )
    if any(arg is not None for arg in hash_args):
        if any(arg is None for arg in hash_args):
            print(
                "invalid release artifact: --expected-v15-sha256, --expected-v16-sha256, "
                "and --expected-manifest-sha256 must all be supplied together",
                file=sys.stderr,
            )
            return 1
        assert arguments.expected_v15_sha256 is not None
        assert arguments.expected_v16_sha256 is not None
        expected_hashes = {
            "v15": arguments.expected_v15_sha256,
            "v16": arguments.expected_v16_sha256,
        }

    try:
        result = verify_archive(
            arguments.archive,
            expected_spec=arguments.spec,
            expected_commit=arguments.commit,
            expected_code_hash=arguments.code_hash,
            expected_repo=arguments.repo,
            require_metadata=arguments.require_metadata,
            expected_metadata_dir=arguments.expected_metadata_dir,
            expected_metadata_hashes=expected_hashes,
            expected_metadata_manifest_sha256=arguments.expected_manifest_sha256,
            defer_metadata_binding=arguments.defer_metadata_binding,
            extract_verified_wasm=arguments.extract_verified_wasm,
            extract_verified_dir=arguments.extract_verified_dir,
        )
    except ValidationError as error:
        print(f"invalid release artifact: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
