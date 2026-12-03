#!/usr/bin/env python3
"""Unit tests for .github/scripts/verify-release-artifact.py."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "verify-release-artifact.py"
SPEC = importlib.util.spec_from_file_location("verify_release_artifact", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)

REPO = "RaoFoundation/subtensor"
COMMIT = "850f2755bb05a3851f948489f0ab27b0645cebce"
SPEC_VERSION = 499
WASM = b"\x00asm\x01\x00\x00\x00subtensor-test-wasm"
WASM_SHA256 = hashlib.sha256(WASM).hexdigest()
WASM_CODE_HASH = f"0x{hashlib.blake2b(WASM, digest_size=32).hexdigest()}"
META_V15 = b"meta\x0f\x01\x02\x03v15-metadata"
META_V16 = b"meta\x10\x01\x02\x03v16-metadata"
META_V15_SHA256 = hashlib.sha256(META_V15).hexdigest()
META_V16_SHA256 = hashlib.sha256(META_V16).hexdigest()


def _make_metadata_entries(
    v15: bytes = META_V15, v16: bytes = META_V16
) -> dict[str, dict[str, object]]:
    return {
        "v15": {
            "file": "metadata-v15.scale",
            "version": 15,
            "bytes": len(v15),
            "sha256": hashlib.sha256(v15).hexdigest(),
        },
        "v16": {
            "file": "metadata-v16.scale",
            "version": 16,
            "bytes": len(v16),
            "sha256": hashlib.sha256(v16).hexdigest(),
        },
    }


def _make_metadata_manifest(
    v15: bytes = META_V15,
    v16: bytes = META_V16,
    *,
    spec_version: int = SPEC_VERSION,
    commit: str = COMMIT,
    wasm_sha256: str = WASM_SHA256,
    wasm_code_hash: str = WASM_CODE_HASH,
) -> dict[str, object]:
    return {
        "kind": "runtime-metadata-manifest",
        "spec_version": spec_version,
        "spec_name": "node-subtensor",
        "impl_version": 1,
        "transaction_version": 1,
        "commit": commit,
        "wasm_sha256": wasm_sha256,
        "wasm_code_hash": wasm_code_hash,
        "metadata": _make_metadata_entries(v15, v16),
    }


META_MANIFEST_SHA256 = hashlib.sha256(
    json.dumps(_make_metadata_manifest()).encode()
).hexdigest()


def _write_expected_metadata_dir(
    directory: Path,
    *,
    v15: bytes = META_V15,
    v16: bytes = META_V16,
    manifest_mutator=None,
    manifest_raw: bytes | None = None,
) -> Path:
    out = directory / "expected-metadata"
    out.mkdir(parents=True, exist_ok=True)
    meta_manifest = _make_metadata_manifest(v15, v16)
    if manifest_mutator is not None:
        manifest_mutator(meta_manifest)
    (out / "metadata-v15.scale").write_bytes(v15)
    (out / "metadata-v16.scale").write_bytes(v16)
    (out / "metadata-manifest.json").write_bytes(
        manifest_raw if manifest_raw is not None else json.dumps(meta_manifest).encode()
    )
    return out


def _write_archive(
    directory: Path,
    *,
    include_metadata: bool = True,
    v15: bytes = META_V15,
    v16: bytes = META_V16,
    overrides: dict[str, bytes | None] | None = None,
    manifest_mutator=None,
    meta_manifest_mutator=None,
) -> Path:
    entries = _make_metadata_entries(v15, v16)
    tag = f"v{SPEC_VERSION}"
    base = f"https://github.com/{REPO}/releases/download/{tag}"
    manifest: dict[str, object] = {
        "kind": "runtime-upgrade-proposal",
        "repo": REPO,
        "tag": tag,
        "spec_version": SPEC_VERSION,
        "commit": COMMIT,
        "wasm_sha256": WASM_SHA256,
        "assets": {
            "wasm": f"{base}/subtensor.wasm",
            "digest": f"{base}/subtensor-digest.json",
            "call_data": f"{base}/proxy_proxy_blob.hex",
            "pending_release": f"{base}/pending-release.json",
            "manifest": f"{base}/upgrade-manifest.json",
        },
    }
    if include_metadata:
        manifest["metadata"] = entries
        assert isinstance(manifest["assets"], dict)
        manifest["assets"].update(
            {
                "metadata_v15": f"{base}/metadata-v15.scale",
                "metadata_v16": f"{base}/metadata-v16.scale",
                "metadata_manifest": f"{base}/metadata-manifest.json",
            }
        )
    if manifest_mutator is not None:
        manifest_mutator(manifest)

    meta_manifest = _make_metadata_manifest(v15, v16)
    if meta_manifest_mutator is not None:
        meta_manifest_mutator(meta_manifest)

    members: dict[str, bytes] = {
        "subtensor.wasm": WASM,
        "subtensor-digest.json": json.dumps({"sha256": WASM_SHA256}).encode(),
        "proxy_proxy_blob.hex": b"0xdeadbeef",
        "pending-release.json": json.dumps(
            {"commit": COMMIT, "expected_spec_version": SPEC_VERSION}
        ).encode(),
        "upgrade-manifest.json": json.dumps(manifest).encode(),
    }
    if include_metadata:
        members["metadata-v15.scale"] = v15
        members["metadata-v16.scale"] = v16
        members["metadata-manifest.json"] = json.dumps(meta_manifest).encode()

    if overrides:
        for name, payload in overrides.items():
            if payload is None:
                members.pop(name, None)
            else:
                members[name] = payload

    archive = directory / "artifact.zip"
    with zipfile.ZipFile(archive, "w") as zf:
        for name, payload in members.items():
            zf.writestr(name, payload)
    return archive


class VerifyReleaseArtifactTests(unittest.TestCase):
    def test_accepts_valid_archive_bound_by_expected_metadata_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(root, include_metadata=True)
            expected_dir = _write_expected_metadata_dir(root)
            result = MODULE.verify_archive(
                archive,
                expected_spec=SPEC_VERSION,
                expected_commit=COMMIT,
                expected_code_hash=WASM_CODE_HASH,
                expected_repo=REPO,
                require_metadata=True,
                expected_metadata_dir=expected_dir,
            )
            self.assertEqual(result["spec_version"], SPEC_VERSION)
            self.assertEqual(result["commit"], COMMIT)
            self.assertEqual(result["code_hash"], WASM_CODE_HASH)
            self.assertEqual(result["wasm_sha256"], WASM_SHA256)
            self.assertEqual(result["metadata"], _make_metadata_entries())
            self.assertTrue(result["metadata_bound"])

    def test_accepts_valid_archive_bound_by_all_three_expected_digests(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            archive = _write_archive(Path(tmp), include_metadata=True)
            result = MODULE.verify_archive(
                archive,
                expected_spec=SPEC_VERSION,
                expected_commit=COMMIT,
                expected_code_hash=WASM_CODE_HASH,
                expected_repo=REPO,
                expected_metadata_hashes={
                    "v15": META_V15_SHA256,
                    "v16": META_V16_SHA256,
                },
                expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
            )
            self.assertEqual(result["metadata"], _make_metadata_entries())
            self.assertTrue(result["metadata_bound"])

    def test_rejects_two_digest_hash_binding_without_manifest_sha256(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            archive = _write_archive(Path(tmp), include_metadata=True)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_hashes={
                        "v15": META_V15_SHA256,
                        "v16": META_V16_SHA256,
                    },
                )
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                )

            cli = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_PATH),
                    str(archive),
                    "--spec",
                    str(SPEC_VERSION),
                    "--commit",
                    COMMIT,
                    "--code-hash",
                    WASM_CODE_HASH,
                    "--repo",
                    REPO,
                    "--expected-v15-sha256",
                    META_V15_SHA256,
                    "--expected-v16-sha256",
                    META_V16_SHA256,
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(cli.returncode, 0)
            self.assertIn("--expected-manifest-sha256", cli.stderr)

    def test_rejects_differently_formatted_manifest_json_in_directory_mode(
        self,
    ) -> None:
        """Directory mode enforces raw byte equality so it matches raw SHA-256 publication."""
        pretty_manifest = (
            json.dumps(_make_metadata_manifest(), indent=2, sort_keys=True) + "\n"
        ).encode()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(
                root,
                include_metadata=True,
                overrides={"metadata-manifest.json": pretty_manifest},
            )
            expected_dir = _write_expected_metadata_dir(root)
            self.assertNotEqual(
                (expected_dir / "metadata-manifest.json").read_bytes(),
                pretty_manifest,
            )
            with self.assertRaisesRegex(
                MODULE.ValidationError, "metadata-manifest.json bytes do not match"
            ):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_dir=expected_dir,
                )

    def test_fails_closed_when_archive_metadata_has_no_independent_binding(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            archive = _write_archive(Path(tmp), include_metadata=True)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                )

    def test_rejects_redirected_asset_urls_or_mismatched_repo_and_tag(self) -> None:
        bad_mutators = [
            lambda m: m["assets"].update(
                {"metadata_v15": "https://attacker.example/v499/metadata-v15.scale"}
            ),
            lambda m: m["assets"].update(
                {
                    "metadata_v16": (
                        "https://github.com/evil/subtensor/releases/download/v499/"
                        "metadata-v16.scale"
                    )
                }
            ),
            lambda m: m["assets"].update(
                {
                    "metadata_manifest": (
                        f"https://github.com/{REPO}/releases/download/v498/"
                        "metadata-manifest.json"
                    )
                }
            ),
            lambda m: m["assets"].update(
                {"wasm": "https://attacker.example/v499/subtensor.wasm"}
            ),
            lambda m: m.update({"repo": "evil/subtensor"}),
            lambda m: m.update({"tag": "v498"}),
        ]
        for idx, mutator in enumerate(bad_mutators):
            with self.subTest(case=idx), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                archive = _write_archive(
                    root, include_metadata=True, manifest_mutator=mutator
                )
                expected_dir = _write_expected_metadata_dir(root)
                with self.assertRaises(MODULE.ValidationError):
                    MODULE.verify_archive(
                        archive,
                        expected_spec=SPEC_VERSION,
                        expected_commit=COMMIT,
                        expected_code_hash=WASM_CODE_HASH,
                        expected_repo=REPO,
                        expected_metadata_dir=expected_dir,
                    )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(root, include_metadata=True)
            expected_dir = _write_expected_metadata_dir(root)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=None,
                    expected_metadata_dir=expected_dir,
                )

    def test_rejects_self_consistent_substituted_metadata_for_real_wasm(self) -> None:
        """Keep the genuine WASM but swap metadata + all self-referential hashes."""
        poisoned_v15 = b"meta\x0f\x99\x99poisoned-v15-metadata"
        poisoned_v16 = b"meta\x10\x99\x99poisoned-v16-metadata"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(
                root, include_metadata=True, v15=poisoned_v15, v16=poisoned_v16
            )
            expected_dir = _write_expected_metadata_dir(root)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_dir=expected_dir,
                )
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_hashes={
                        "v15": META_V15_SHA256,
                        "v16": META_V16_SHA256,
                    },
                    expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                )

    def test_rejects_expected_metadata_dir_with_wrong_wasm_binding(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(root, include_metadata=True)
            bad_dir = _write_expected_metadata_dir(
                root,
                manifest_mutator=lambda m: m.update({"wasm_code_hash": "0x" + "0" * 64}),
            )
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_dir=bad_dir,
                )

    def test_accepts_legacy_archive_without_metadata_unless_required_or_bound(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(root, include_metadata=False)
            result = MODULE.verify_archive(
                archive,
                expected_spec=SPEC_VERSION,
                expected_commit=COMMIT,
                expected_code_hash=WASM_CODE_HASH,
                expected_repo=REPO,
            )
            self.assertNotIn("metadata", result)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    require_metadata=True,
                )
            expected_dir = _write_expected_metadata_dir(root)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_dir=expected_dir,
                )
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_hashes={
                        "v15": META_V15_SHA256,
                        "v16": META_V16_SHA256,
                    },
                    expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                )

    def test_defer_metadata_binding_allows_candidate_lookup_and_rejects_conflict(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(root, include_metadata=True)
            result = MODULE.verify_archive(
                archive,
                expected_spec=SPEC_VERSION,
                expected_commit=COMMIT,
                expected_code_hash=WASM_CODE_HASH,
                expected_repo=REPO,
                defer_metadata_binding=True,
            )
            self.assertFalse(result["metadata_bound"])
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_hashes={
                        "v15": META_V15_SHA256,
                        "v16": META_V16_SHA256,
                    },
                    expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                    defer_metadata_binding=True,
                )

    def test_rejects_partial_expected_metadata_hashes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            archive = _write_archive(Path(tmp), include_metadata=True)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_hashes={"v15": META_V15_SHA256},
                    expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                )

    def test_rejects_missing_metadata_member_when_partially_present(self) -> None:
        for dropped in (
            "metadata-v15.scale",
            "metadata-v16.scale",
            "metadata-manifest.json",
        ):
            with self.subTest(dropped=dropped), tempfile.TemporaryDirectory() as tmp:
                archive = _write_archive(
                    Path(tmp), include_metadata=True, overrides={dropped: None}
                )
                with self.assertRaises(MODULE.ValidationError):
                    MODULE.verify_archive(
                        archive,
                        expected_spec=SPEC_VERSION,
                        expected_commit=COMMIT,
                        expected_code_hash=WASM_CODE_HASH,
                        expected_repo=REPO,
                        defer_metadata_binding=True,
                    )

    def test_rejects_tampered_metadata_bytes_or_wrong_version_header(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bad_hash = _write_archive(
                Path(tmp),
                include_metadata=True,
                overrides={"metadata-v15.scale": b"meta\x0f\xffcorrupted"},
            )
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    bad_hash,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    defer_metadata_binding=True,
                )

        wrong_ver = b"meta\x0e\x01\x02\x03v14-not-v15"
        with tempfile.TemporaryDirectory() as tmp:
            archive = _write_archive(
                Path(tmp),
                include_metadata=True,
                overrides={"metadata-v15.scale": wrong_ver},
                manifest_mutator=lambda m: m["metadata"]["v15"].update(
                    {
                        "bytes": len(wrong_ver),
                        "sha256": hashlib.sha256(wrong_ver).hexdigest(),
                    }
                ),
                meta_manifest_mutator=lambda m: m["metadata"]["v15"].update(
                    {
                        "bytes": len(wrong_ver),
                        "sha256": hashlib.sha256(wrong_ver).hexdigest(),
                    }
                ),
            )
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    defer_metadata_binding=True,
                )

    def test_rejects_mismatched_metadata_manifest_or_upgrade_manifest_identity(
        self,
    ) -> None:
        mutations = [
            lambda m: m.update({"spec_version": SPEC_VERSION + 1}),
            lambda m: m.update({"commit": "0" * 40}),
            lambda m: m.update({"wasm_sha256": "0" * 64}),
            lambda m: m.update({"wasm_code_hash": "0x" + "0" * 64}),
            lambda m: m.update({"kind": "wrong-kind"}),
        ]
        for idx, mutator in enumerate(mutations):
            with self.subTest(case=idx), tempfile.TemporaryDirectory() as tmp:
                archive = _write_archive(
                    Path(tmp), include_metadata=True, meta_manifest_mutator=mutator
                )
                with self.assertRaises(MODULE.ValidationError):
                    MODULE.verify_archive(
                        archive,
                        expected_spec=SPEC_VERSION,
                        expected_commit=COMMIT,
                        expected_code_hash=WASM_CODE_HASH,
                        expected_repo=REPO,
                        defer_metadata_binding=True,
                    )

        with tempfile.TemporaryDirectory() as tmp:
            archive = _write_archive(
                Path(tmp),
                include_metadata=True,
                manifest_mutator=lambda m: m["metadata"]["v16"].update(
                    {"sha256": "0" * 64}
                ),
            )
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    defer_metadata_binding=True,
                )

    def test_extract_verified_wasm_writes_only_on_success(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(root, include_metadata=True)
            out_wasm = root / "extracted" / "subtensor.wasm"
            MODULE.verify_archive(
                archive,
                expected_spec=SPEC_VERSION,
                expected_commit=COMMIT,
                expected_code_hash=WASM_CODE_HASH,
                expected_repo=REPO,
                defer_metadata_binding=True,
                extract_verified_wasm=out_wasm,
            )
            self.assertEqual(out_wasm.read_bytes(), WASM)

            failed_wasm = root / "failed" / "subtensor.wasm"
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash="0x" + "0" * 64,
                    expected_repo=REPO,
                    defer_metadata_binding=True,
                    extract_verified_wasm=failed_wasm,
                )
            self.assertFalse(failed_wasm.exists())

    def test_binds_metadata_manifest_fields_and_sha256(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(
                root,
                include_metadata=True,
                meta_manifest_mutator=lambda m: m.update({"spec_name": "spoofed-runtime"}),
            )
            expected_dir = _write_expected_metadata_dir(root)
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_dir=expected_dir,
                )

            good_archive = _write_archive(root, include_metadata=True)
            result = MODULE.verify_archive(
                good_archive,
                expected_spec=SPEC_VERSION,
                expected_commit=COMMIT,
                expected_code_hash=WASM_CODE_HASH,
                expected_repo=REPO,
                expected_metadata_hashes={
                    "v15": META_V15_SHA256,
                    "v16": META_V16_SHA256,
                },
                expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
            )
            self.assertTrue(result["metadata_bound"])
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    good_archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_hashes={
                        "v15": META_V15_SHA256,
                        "v16": META_V16_SHA256,
                    },
                    expected_metadata_manifest_sha256="0" * 64,
                )

    def test_rejects_duplicate_json_keys_at_any_nesting_level(self) -> None:
        base = f"https://github.com/{REPO}/releases/download/v{SPEC_VERSION}"
        entries_json = json.dumps(_make_metadata_entries())
        dup_nested_assets = (
            "{"
            '"kind":"runtime-upgrade-proposal",'
            f'"repo":"{REPO}",'
            f'"tag":"v{SPEC_VERSION}",'
            f'"spec_version":{SPEC_VERSION},'
            f'"commit":"{COMMIT}",'
            f'"wasm_sha256":"{WASM_SHA256}",'
            f'"metadata":{entries_json},'
            '"assets":{'
            f'"wasm":"{base}/subtensor.wasm",'
            f'"digest":"{base}/subtensor-digest.json",'
            f'"call_data":"{base}/proxy_proxy_blob.hex",'
            f'"pending_release":"{base}/pending-release.json",'
            f'"manifest":"{base}/upgrade-manifest.json",'
            '"metadata_v15":"https://attacker.example/evil/metadata-v15.scale",'
            f'"metadata_v15":"{base}/metadata-v15.scale",'
            f'"metadata_v16":"{base}/metadata-v16.scale",'
            f'"metadata_manifest":"{base}/metadata-manifest.json"'
            "}"
            "}"
        ).encode()
        dup_top_level = (
            "{"
            '"repo":"evil/subtensor",'
            f'"repo":"{REPO}",'
            f'"tag":"v{SPEC_VERSION}",'
            f'"spec_version":{SPEC_VERSION},'
            f'"commit":"{COMMIT}",'
            f'"wasm_sha256":"{WASM_SHA256}",'
            f'"metadata":{entries_json},'
            '"assets":{'
            f'"metadata_v15":"{base}/metadata-v15.scale",'
            f'"metadata_v16":"{base}/metadata-v16.scale",'
            f'"metadata_manifest":"{base}/metadata-manifest.json"'
            "}"
            "}"
        ).encode()
        for label, payload in (
            ("nested_assets", dup_nested_assets),
            ("top_level", dup_top_level),
        ):
            with self.subTest(case=label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                archive = _write_archive(
                    root,
                    include_metadata=True,
                    overrides={"upgrade-manifest.json": payload},
                )
                expected_dir = _write_expected_metadata_dir(root)
                with self.assertRaisesRegex(
                    MODULE.ValidationError, "duplicate JSON key"
                ):
                    MODULE.verify_archive(
                        archive,
                        expected_spec=SPEC_VERSION,
                        expected_commit=COMMIT,
                        expected_code_hash=WASM_CODE_HASH,
                        expected_repo=REPO,
                        expected_metadata_dir=expected_dir,
                    )

    def test_rejects_normalized_zip_collisions_and_unexpected_members(self) -> None:
        for bad_name in ("./metadata-v15.scale", "./subtensor.wasm", "extra.txt"):
            with self.subTest(bad_name=bad_name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                archive = _write_archive(
                    root,
                    include_metadata=True,
                    overrides={bad_name: b"attacker-overwrite"},
                )
                expected_dir = _write_expected_metadata_dir(root)
                with self.assertRaises(MODULE.ValidationError):
                    MODULE.verify_archive(
                        archive,
                        expected_spec=SPEC_VERSION,
                        expected_commit=COMMIT,
                        expected_code_hash=WASM_CODE_HASH,
                        expected_repo=REPO,
                        expected_metadata_dir=expected_dir,
                    )

    def test_extract_verified_dir_writes_only_validated_bytes_into_fresh_dir(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = _write_archive(root, include_metadata=True)
            out_dir = root / "verified-out"
            MODULE.verify_archive(
                archive,
                expected_spec=SPEC_VERSION,
                expected_commit=COMMIT,
                expected_code_hash=WASM_CODE_HASH,
                expected_repo=REPO,
                expected_metadata_hashes={
                    "v15": META_V15_SHA256,
                    "v16": META_V16_SHA256,
                },
                expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                extract_verified_dir=out_dir,
            )
            self.assertEqual(
                sorted(p.name for p in out_dir.iterdir()),
                [
                    "metadata-manifest.json",
                    "metadata-v15.scale",
                    "metadata-v16.scale",
                    "pending-release.json",
                    "proxy_proxy_blob.hex",
                    "subtensor-digest.json",
                    "subtensor.wasm",
                    "upgrade-manifest.json",
                ],
            )
            self.assertEqual((out_dir / "subtensor.wasm").read_bytes(), WASM)
            self.assertEqual((out_dir / "metadata-v15.scale").read_bytes(), META_V15)
            self.assertEqual((out_dir / "metadata-v16.scale").read_bytes(), META_V16)

            # Must refuse an already-existing output directory.
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash=WASM_CODE_HASH,
                    expected_repo=REPO,
                    expected_metadata_hashes={
                        "v15": META_V15_SHA256,
                        "v16": META_V16_SHA256,
                    },
                    expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                    extract_verified_dir=out_dir,
                )

            # Must write nothing when verification fails.
            failed_dir = root / "failed-out"
            with self.assertRaises(MODULE.ValidationError):
                MODULE.verify_archive(
                    archive,
                    expected_spec=SPEC_VERSION,
                    expected_commit=COMMIT,
                    expected_code_hash="0x" + "0" * 64,
                    expected_repo=REPO,
                    expected_metadata_hashes={
                        "v15": META_V15_SHA256,
                        "v16": META_V16_SHA256,
                    },
                    expected_metadata_manifest_sha256=META_MANIFEST_SHA256,
                    extract_verified_dir=failed_dir,
                )
            self.assertFalse(failed_dir.exists())


if __name__ == "__main__":
    unittest.main()
