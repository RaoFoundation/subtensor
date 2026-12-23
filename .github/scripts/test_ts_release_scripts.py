#!/usr/bin/env python3
"""Unit tests for the TypeScript SDK npm release scripts."""

from __future__ import annotations

import base64
import hashlib
import http.client
import http.server
import importlib.util
import io
import json
import os
import platform
import shutil
import stat
import subprocess
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent.parent
TEST_VERSION = "2.4.7"
PLATFORMS = ("linux-x64-gnu", "linux-arm64-gnu", "darwin-arm64", "darwin-x64")


def load_check_ts_release():
    spec = importlib.util.spec_from_file_location(
        "check_ts_release", SCRIPTS_DIR / "check-ts-release.py"
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def _der_len(n: int) -> bytes:
    if n < 0x80:
        return bytes([n])
    raw = n.to_bytes((n.bit_length() + 7) // 8, "big")
    return bytes([0x80 | len(raw)]) + raw


def _der_tlv(tag: int, body: bytes) -> bytes:
    return bytes([tag]) + _der_len(len(body)) + body


def _encode_oid(oid: str) -> bytes:
    parts = [int(p) for p in oid.split(".")]
    out = bytearray([parts[0] * 40 + parts[1]])
    for part in parts[2:]:
        chunks = [part & 0x7F]
        part >>= 7
        while part:
            chunks.append(0x80 | (part & 0x7F))
            part >>= 7
        out.extend(reversed(chunks))
    return bytes(out)


def make_fulcio_cert_der(extensions: dict[str, str]) -> bytes:
    """Build a minimal DER X.509 certificate carrying the requested Fulcio OIDs."""
    ext_items = bytearray()
    for oid, text in extensions.items():
        oid_tlv = _der_tlv(0x06, _encode_oid(oid))
        # Wrap Fulcio v2 extensions (.8+) in a DER UTF8String inside OCTET STRING.
        last = int(oid.rsplit(".", 1)[-1])
        val_bytes = _der_tlv(0x0C, text.encode("utf-8")) if last >= 8 else text.encode("utf-8")
        val_tlv = _der_tlv(0x04, val_bytes)
        ext_items.extend(_der_tlv(0x30, oid_tlv + val_tlv))
    exts_seq = _der_tlv(0x30, bytes(ext_items))
    explicit_exts = _der_tlv(0xA3, exts_seq)
    tbs = _der_tlv(0x30, _der_tlv(0x02, b"\x01") + explicit_exts)
    return _der_tlv(0x30, tbs)


def make_slsa_attestations(
    *,
    package: str,
    version: str,
    sha512_hex: str,
    repository: str = "RaoFoundation/subtensor",
    workflow: str = "release-train.yml",
    environment: str = "mainnet",
    ref: str = "refs/heads/main",
    runner_env: str = "github-hosted",
    builder_id: str = "https://github.com/actions/runner/github-hosted",
) -> dict:
    purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    wf_path = f".github/workflows/{workflow}"
    statement = {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": purl, "digest": {"sha512": sha512_hex}}],
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": {
            "buildDefinition": {
                "buildType": "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1",
                "externalParameters": {
                    "workflow": {
                        "ref": ref,
                        "repository": f"https://github.com/{repository}",
                        "path": wf_path,
                    }
                },
                "internalParameters": {"github": {"event_name": "push"}},
            },
            "runDetails": {"builder": {"id": builder_id}},
        },
    }
    cert_der = make_fulcio_cert_der(
        {
            "1.3.6.1.4.1.57264.1.5": repository,
            "1.3.6.1.4.1.57264.1.8": "https://token.actions.githubusercontent.com",
            "1.3.6.1.4.1.57264.1.9": f"https://github.com/{repository}/{wf_path}@{ref}",
            "1.3.6.1.4.1.57264.1.11": runner_env,
            "1.3.6.1.4.1.57264.1.12": f"https://github.com/{repository}",
            "1.3.6.1.4.1.57264.1.23": environment,
            "1.3.6.1.4.1.57264.1.24": f"repo:{repository}:environment:{environment}",
        }
    )
    return {
        "attestations": [
            {
                "predicateType": "https://slsa.dev/provenance/v1",
                "bundle": {
                    "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
                    "verificationMaterial": {
                        "certificate": {
                            "rawBytes": base64.b64encode(cert_der).decode("ascii")
                        }
                    },
                    "dsseEnvelope": {
                        "payload": base64.b64encode(
                            json.dumps(statement).encode("utf-8")
                        ).decode("ascii"),
                        "payloadType": "application/vnd.in-toto+json",
                        "signatures": [{"sig": "AAAA"}],
                    },
                },
            }
        ]
    }


def sha512_sri_and_hex(data: bytes) -> tuple[str, str]:
    digest = hashlib.sha512(data).digest()
    return f"sha512-{base64.b64encode(digest).decode('ascii')}", digest.hex()


def build_registry_fixture(
    mod,
    version: str,
    *,
    registry: str = "https://registry.npmjs.org",
    repository: str = "RaoFoundation/subtensor",
    workflow: str = "release-train.yml",
    environment: str = "mainnet",
) -> dict[str, dict]:
    responses: dict[str, dict] = {}
    opt_deps = {plat: version for plat in mod.PLATFORM_PACKAGES}
    for pkg in mod.PACKAGES:
        sri, sha512_hex = sha512_sri_and_hex(f"tarball-{pkg}@{version}".encode())
        encoded_pkg = pkg.replace("/", "%2F")
        pkg_url = f"{registry}/{encoded_pkg}/{version}"
        att_url = f"{registry}/-/npm/v1/attestations/{encoded_pkg}@{version}"
        meta: dict = {
            "name": pkg,
            "version": version,
            "dist": {
                "integrity": sri,
                "tarball": f"{registry}/{pkg}/-/{pkg.split('/')[-1]}-{version}.tgz",
                "attestations": {"url": att_url},
            },
        }
        if pkg == "@bittensor/sdk":
            meta["optionalDependencies"] = dict(opt_deps)
        responses[pkg_url] = meta
        responses[att_url] = make_slsa_attestations(
            package=pkg,
            version=version,
            sha512_hex=sha512_hex,
            repository=repository,
            workflow=workflow,
            environment=environment,
        )
    return responses


def make_fixture_sdk(root: Path, version: str) -> tuple[Path, Path, Path]:
    sdk_dir = root / "sdk"
    native_dir = root / "native"
    (sdk_dir / "dist" / "wasm").mkdir(parents=True)
    native_dir.mkdir(parents=True)

    pkg = json.loads((REPO_ROOT / "sdk" / "bittensor-ts" / "package.json").read_text())
    pkg["version"] = version
    (sdk_dir / "package.json").write_text(json.dumps(pkg, indent=2) + "\n")
    for name in ("README.md", "SHARED_POLICY.md"):
        (sdk_dir / name).write_bytes(
            (REPO_ROOT / "sdk" / "bittensor-ts" / name).read_bytes()
        )
    license_path = root / "LICENSE"
    license_path.write_bytes((REPO_ROOT / "LICENSE").read_bytes())

    for rel in (
        "dist/index.js",
        "dist/index.mjs",
        "dist/index.d.ts",
        "dist/index.js.map",
        "dist/index.d.ts.map",
        "dist/browser.mjs",
        "dist/browser.d.ts",
        "dist/extension-dapp.js",
        "dist/wasm/bittensor_core_wasm_bg.wasm",
        "dist/wasm/bittensor_core_wasm_bg.js",
    ):
        (sdk_dir / rel).write_text(f"// fixture {rel}\n")
    # Stray .node file that must never be bundled into @bittensor/sdk.
    (sdk_dir / "bittensor_sdk.linux-x64-gnu.node").write_bytes(b"STRAY_NODE")

    plat_refs = "\n".join(f"// @bittensor/sdk-{p}" for p in PLATFORMS)
    (native_dir / "native.cjs").write_text(
        f"{plat_refs}\n"
        f"if (bindingPackageVersion !== '{version}') "
        f"throw new Error('expected {version} but got ' + bindingPackageVersion);\n"
    )
    (native_dir / "native.generated.d.ts").write_text(
        "export function bindingVersion(): string\n"
    )
    for plat in PLATFORMS:
        (native_dir / f"bittensor_sdk.{plat}.node").write_bytes(f"BIN-{plat}".encode())
    return sdk_dir, native_dir, license_path


class _AttestationServer:
    def __init__(self, docs: dict[str, dict]):
        self.docs = docs
        docs_ref = self.docs

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                doc = docs_ref.get(self.path)
                if doc is None:
                    self.send_response(404)
                    self.end_headers()
                    return
                body = json.dumps(doc).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args):  # noqa: A002
                return

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def origin(self) -> str:
        return f"http://127.0.0.1:{self.server.server_address[1]}"

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


class TsReleaseScriptsTest(unittest.TestCase):
    @staticmethod
    def _host_platform_abi() -> str | None:
        sys_name = platform.system().lower()
        machine = platform.machine().lower()
        if sys_name == "darwin" and machine in ("arm64", "aarch64"):
            return "darwin-arm64"
        if sys_name == "darwin" and machine in ("x86_64", "amd64"):
            return "darwin-x64"
        if sys_name == "linux" and machine in ("x86_64", "amd64"):
            return "linux-x64-gnu"
        if sys_name == "linux" and machine in ("aarch64", "arm64"):
            return "linux-arm64-gnu"
        return None

    @staticmethod
    def _node_major() -> int:
        out = subprocess.check_output(
            ["node", "-p", "process.versions.node.split('.')[0]"], text=True
        ).strip()
        return int(out)

    def test_check_ts_release_metadata_provenance_and_errors(self) -> None:
        mod = load_check_ts_release()
        present = build_registry_fixture(mod, TEST_VERSION)

        # Complete attested release succeeds (and uses %2F encoding).
        verified = mod.check_release(version=TEST_VERSION, get_json=present.get)
        self.assertEqual(len(verified), 5)

        # Missing package fails with IncompleteRelease.
        partial = dict(present)
        partial.pop(f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=partial.get)

        # Deprecated package is rejected.
        deprecated = json.loads(json.dumps(present))
        deprecated[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["deprecated"] = "yanked"
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=deprecated.get)

        # Missing optionalDependencies entry on @bittensor/sdk is rejected.
        bad_opt = json.loads(json.dumps(present))
        del bad_opt[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"][
            "optionalDependencies"
        ]["@bittensor/sdk-darwin-x64"]
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=bad_opt.get)

        # Missing dist.integrity is rejected.
        no_integrity = json.loads(json.dumps(present))
        del no_integrity[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"][
            "dist"
        ]["integrity"]
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=no_integrity.get)

        # Off-origin attestations URL is rejected.
        off_origin = json.loads(json.dumps(present))
        off_origin[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"][
            "dist"
        ]["attestations"]["url"] = (
            f"https://evil.example/-/npm/v1/attestations/@bittensor%2Fsdk@{TEST_VERSION}"
        )
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=off_origin.get)

        # Wrong environment in provenance (testnet instead of mainnet) is rejected.
        wrong_env = build_registry_fixture(mod, TEST_VERSION, environment="testnet")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(
                version=TEST_VERSION, environment="mainnet", get_json=wrong_env.get
            )

        # Wrong repository in provenance is rejected.
        wrong_repo = build_registry_fixture(mod, TEST_VERSION, repository="EvilOrg/subtensor")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=wrong_repo.get)

        # Disallowed workflow is rejected.
        wrong_wf = build_registry_fixture(mod, TEST_VERSION, workflow="pr-check.yml")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=wrong_wf.get)

        # Prerelease rejected without allow_prerelease, accepted with testnet provenance.
        with self.assertRaises(ValueError):
            mod.check_release(version=f"{TEST_VERSION}-rc.1", get_json=present.get)
        rc_present = build_registry_fixture(
            mod, f"{TEST_VERSION}-rc.1", environment="testnet", workflow="release-train.yml"
        )
        verified_rc = mod.check_release(
            version=f"{TEST_VERSION}-rc.1",
            allow_prerelease=True,
            get_json=rc_present.get,
        )
        self.assertEqual(len(verified_rc), 5)

        # Strict SemVer 2.0.0 rejects leading zeros and empty prerelease identifiers.
        for bad_ver in ("01.2.3", "1.02.3", "1.2.03", "1.2.3-rc.01", "1.2.3-rc..1"):
            with self.assertRaises(ValueError, msg=f"expected ValueError for {bad_ver}"):
                mod.check_release(
                    version=bad_ver, allow_prerelease=True, get_json=present.get
                )

    def test_check_ts_release_http_exception_returns_exit_2(self) -> None:
        mod = load_check_ts_release()
        with mock.patch.object(
            mod, "urlopen", side_effect=http.client.RemoteDisconnected("closed")
        ):
            with self.assertRaises(mod.RegistryError):
                mod.fetch_json("https://registry.npmjs.org/@bittensor%2Fsdk/2.4.7")
        with mock.patch.object(
            mod, "urlopen", side_effect=http.client.IncompleteRead(b"partial")
        ), mock.patch.object(
            mod.sys, "argv", ["check-ts-release.py", "--version", TEST_VERSION]
        ):
            self.assertEqual(mod.main(), 2)

    def test_package_json_prepublish_only_guard(self) -> None:
        pkg_path = REPO_ROOT / "sdk" / "bittensor-ts" / "package.json"
        pkg = json.loads(pkg_path.read_text())
        guard = pkg["scripts"]["prepublishOnly"]

        # Running prepublishOnly directly from sdk/bittensor-ts/ must fail closed.
        direct = subprocess.run(
            ["bash", "-c", guard],
            cwd=REPO_ROOT / "sdk" / "bittensor-ts",
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(direct.returncode, 0)
        self.assertIn("prepare-ts-dist.cjs", direct.stderr)

        # With all 4 exact-version optionalDependencies present, it succeeds.
        with tempfile.TemporaryDirectory() as tmp:
            staged = dict(pkg)
            staged["optionalDependencies"] = {
                f"@bittensor/sdk-{p}": pkg["version"] for p in PLATFORMS
            }
            (Path(tmp) / "package.json").write_text(json.dumps(staged, indent=2) + "\n")
            ok = subprocess.run(
                ["bash", "-c", guard],
                cwd=tmp,
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)

    def test_prepare_relabel_and_publish_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            stable_dist = root / "stable-dist"
            rc_dist = root / "rc-dist"

            # Plant stale files in outDir to confirm prepare-ts-dist.cjs cleans them.
            stable_dist.mkdir(parents=True)
            (stable_dist / "stale-old-0.0.1.tgz").write_bytes(b"stale")
            (stable_dist / "manifest.json").write_text("{}")

            subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "prepare-ts-dist.cjs"),
                    "--sdk-dir",
                    str(sdk_dir),
                    "--native-dir",
                    str(native_dir),
                    "--out-dir",
                    str(stable_dist),
                    "--license",
                    str(license_path),
                    "--fallback-npm-dirs",
                ],
                check=True,
            )
            self.assertFalse((stable_dist / "stale-old-0.0.1.tgz").exists())

            manifest_bytes = (stable_dist / "manifest.json").read_bytes()
            manifest_sha256 = hashlib.sha256(manifest_bytes).hexdigest()
            manifest = json.loads(manifest_bytes)
            self.assertEqual(manifest["version"], TEST_VERSION)
            self.assertEqual(
                [p["name"] for p in manifest["packages"]],
                [
                    "@bittensor/sdk-linux-x64-gnu",
                    "@bittensor/sdk-linux-arm64-gnu",
                    "@bittensor/sdk-darwin-arm64",
                    "@bittensor/sdk-darwin-x64",
                    "@bittensor/sdk",
                ],
            )

            # Verify root tarball contents directly.
            main_tgz = stable_dist / manifest["packages"][-1]["filename"]
            with tarfile.open(main_tgz, "r:gz") as tf:
                names = set(tf.getnames())
                self.assertIn("package/dist/wasm/bittensor_core_wasm_bg.wasm", names)
                self.assertIn("package/native.cjs", names)
                self.assertIn("package/LICENSE", names)
                self.assertFalse(any(n.endswith(".node") for n in names))
                self.assertFalse(any(n.endswith(".map") for n in names))
                pkg_json = json.loads(tf.extractfile("package/package.json").read().decode())
                self.assertNotIn("private", pkg_json)
                self.assertEqual(pkg_json["publishConfig"], {"access": "public"})
                self.assertEqual(
                    pkg_json["optionalDependencies"],
                    {f"@bittensor/sdk-{p}": TEST_VERSION for p in PLATFORMS},
                )

            # Verify smoke-test-ts-tarballs.cjs automatic optionalDependencies
            # resolution via its ephemeral local npm HTTP registry (requires
            # Node >= 22 because npm skips optionalDependencies whose engines
            # field is unsatisfied on older runtimes).
            host_abi = self._host_platform_abi()
            if host_abi is not None and self._node_major() >= 22:
                subprocess.run(
                    [
                        "node",
                        str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"),
                        "--dist-dir",
                        str(stable_dist),
                        "--platform-abi",
                        host_abi,
                        "--only-registry-test",
                        "--stub-external-deps",
                    ],
                    check=True,
                )

            # Negative: prepare-ts-dist.cjs fails closed on no-op native.cjs rewrite.
            bad_native_dir = root / "bad-native"
            shutil.copytree(native_dir, bad_native_dir)
            (bad_native_dir / "native.cjs").write_text("// missing version check\n")
            res_noop = subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "prepare-ts-dist.cjs"),
                    "--sdk-dir",
                    str(sdk_dir),
                    "--native-dir",
                    str(bad_native_dir),
                    "--out-dir",
                    str(root / "noop-dist"),
                    "--version",
                    "2.4.8",
                    "--fallback-npm-dirs",
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_noop.returncode, 0)
            self.assertIn("missing expected version check", res_noop.stderr)

            # Negative: relabel-ts-dist.cjs rejects mismatched manifest SHA-256.
            res_bad_msha = subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "relabel-ts-dist.cjs"),
                    "--in-dir",
                    str(stable_dist),
                    "--out-dir",
                    str(rc_dist),
                    "--version",
                    f"{TEST_VERSION}-rc.42",
                    "--expected-manifest-sha256",
                    "0" * 64,
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_bad_msha.returncode, 0)
            self.assertIn("SHA-256 mismatch", res_bad_msha.stderr)

            # Positive: relabel-ts-dist.cjs with matching manifest SHA-256.
            subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "relabel-ts-dist.cjs"),
                    "--in-dir",
                    str(stable_dist),
                    "--out-dir",
                    str(rc_dist),
                    "--version",
                    f"{TEST_VERSION}-rc.42",
                    "--expected-manifest-sha256",
                    manifest_sha256,
                ],
                check=True,
            )
            rc_manifest_bytes = (rc_dist / "manifest.json").read_bytes()
            rc_manifest_sha256 = hashlib.sha256(rc_manifest_bytes).hexdigest()
            rc_manifest = json.loads(rc_manifest_bytes)
            self.assertEqual(rc_manifest["version"], f"{TEST_VERSION}-rc.42")
            rc_main_tgz = rc_dist / rc_manifest["packages"][-1]["filename"]
            with tarfile.open(rc_main_tgz, "r:gz") as tf:
                pkg_json = json.loads(tf.extractfile("package/package.json").read().decode())
                self.assertEqual(pkg_json["version"], f"{TEST_VERSION}-rc.42")
                self.assertEqual(
                    pkg_json["optionalDependencies"]["@bittensor/sdk-linux-x64-gnu"],
                    f"{TEST_VERSION}-rc.42",
                )
                loader = tf.extractfile("package/native.cjs").read().decode()
                self.assertIn(f"bindingPackageVersion !== '{TEST_VERSION}-rc.42'", loader)

            # Negative: relabel-ts-dist.cjs rejects path-traversal and symlink tarballs.
            for bad_case in ("traversal", "symlink"):
                bad_in = root / f"bad-in-{bad_case}"
                shutil.copytree(stable_dist, bad_in)
                bad_manifest = json.loads((bad_in / "manifest.json").read_text())
                evil_tgz = bad_in / bad_manifest["packages"][0]["filename"]
                with tarfile.open(evil_tgz, "w:gz") as tf:
                    if bad_case == "traversal":
                        info = tarfile.TarInfo(name="../escape.txt")
                        info.size = 4
                        tf.addfile(info, io.BytesIO(b"evil"))
                    else:
                        info = tarfile.TarInfo(name="package/link")
                        info.type = tarfile.SYMTYPE
                        info.linkname = "/etc/passwd"
                        tf.addfile(info)
                evil_bytes = evil_tgz.read_bytes()
                bad_manifest["packages"][0]["sha256"] = hashlib.sha256(evil_bytes).hexdigest()
                bad_manifest["packages"][0]["bytes"] = len(evil_bytes)
                (bad_in / "manifest.json").write_text(json.dumps(bad_manifest))
                res_evil = subprocess.run(
                    [
                        "node",
                        str(SCRIPTS_DIR / "relabel-ts-dist.cjs"),
                        "--in-dir",
                        str(bad_in),
                        "--out-dir",
                        str(root / f"bad-out-{bad_case}"),
                        "--version",
                        f"{TEST_VERSION}-rc.99",
                    ],
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(res_evil.returncode, 0, f"{bad_case} must fail")

            # Compute exact SHA-512 SRI + provenance for linux-x64-gnu and darwin-arm64.
            linux_x64_tgz = stable_dist / manifest["packages"][0]["filename"]
            linux_x64_sri, linux_x64_hex = sha512_sri_and_hex(linux_x64_tgz.read_bytes())
            darwin_arm64_tgz = stable_dist / manifest["packages"][2]["filename"]
            darwin_arm64_sri, darwin_arm64_hex = sha512_sri_and_hex(darwin_arm64_tgz.read_bytes())

            att_server = _AttestationServer(
                {
                    f"/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}": make_slsa_attestations(
                        package="@bittensor/sdk-linux-x64-gnu",
                        version=TEST_VERSION,
                        sha512_hex=linux_x64_hex,
                        environment="mainnet",
                    ),
                    f"/-/npm/v1/attestations/@bittensor%2Fsdk-darwin-arm64@{TEST_VERSION}": make_slsa_attestations(
                        package="@bittensor/sdk-darwin-arm64",
                        version=TEST_VERSION,
                        sha512_hex=darwin_arm64_hex,
                        environment="mainnet",
                    ),
                    f"/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}-wrong-env": make_slsa_attestations(
                        package="@bittensor/sdk-linux-x64-gnu",
                        version=TEST_VERSION,
                        sha512_hex=linux_x64_hex,
                        environment="testnet",
                    ),
                }
            )
            self.addCleanup(att_server.close)

            # Build a flexible mock npm script that verifies env scrubbing,
            # --registry pinning, structured E404 JSON, integrity checks,
            # EPUBLISHCONFLICT races, and dist-tag downgrade prevention.
            log_file = root / "npm-calls.log"
            mock_npm = root / "mock-npm"
            mock_npm.write_text(
                f"""#!/usr/bin/env bash
set -euo pipefail
if [ "$1" = "--version" ]; then
  echo "${{MOCK_NPM_VERSION:-11.5.1}}"
  exit 0
fi
# Ensure all token and arbitrary npm_config_* vars were scrubbed (only pinned ones allowed).
while IFS='=' read -r k v; do
  case "$k" in
    NPM_CONFIG_REGISTRY|NPM_CONFIG_USERCONFIG|NPM_CONFIG_GLOBALCONFIG) ;;
    [Nn][Pp][Mm]_[Tt][Oo][Kk][Ee][Nn]|[Nn][Oo][Dd][Ee]_[Aa][Uu][Tt][Hh]_[Tt][Oo][Kk][Ee][Nn]|[Nn][Pp][Mm]_[Cc][Oo][Nn][Ff][Ii][Gg]_*)
      echo "ERROR: unscrubbed npm env var leaked: $k" >&2
      exit 99
      ;;
  esac
done < <(env)
if [ "${{NPM_CONFIG_USERCONFIG:-}}" != "/dev/null" ] || [ "${{NPM_CONFIG_GLOBALCONFIG:-}}" != "/dev/null" ]; then
  echo "ERROR: NPM_CONFIG_USERCONFIG/GLOBALCONFIG not pinned to /dev/null" >&2
  exit 98
fi
echo "$*" >> "{log_file}"
if [ "$1" = "view" ]; then
  if [ "${{3:-}}" = "dist-tags" ]; then
    if [ -n "${{MOCK_DIST_TAGS:-}}" ]; then
      echo "$MOCK_DIST_TAGS"
      exit 0
    fi
    echo '{{"error":{{"code":"E404","summary":"Not Found"}}}}'
    exit 1
  fi
  if [ "$2" = "@bittensor/sdk-linux-x64-gnu@{TEST_VERSION}" ] && [ "${{MOCK_EXISTING_MODE:-match}}" != "none" ]; then
    sri="{linux_x64_sri}"
    att_path="/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}"
    if [ "${{MOCK_EXISTING_MODE:-match}}" = "mismatch" ]; then
      sri="sha512-$(printf 'X%.0s' {{1..86}})=="
    elif [ "${{MOCK_EXISTING_MODE:-match}}" = "wrong_env" ]; then
      att_path="/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}-wrong-env"
    fi
    cat <<JSON
{{"name":"@bittensor/sdk-linux-x64-gnu","version":"{TEST_VERSION}","dist":{{"integrity":"$sri","attestations":{{"url":"{att_server.origin}$att_path"}}}}}}
JSON
    exit 0
  fi
  if [ "$2" = "@bittensor/sdk-darwin-arm64@{TEST_VERSION}" ] && [ -f "{root}/race-published" ]; then
    sri="{darwin_arm64_sri}"
    if [ "${{MOCK_RACE_MISMATCH:-false}}" = "true" ]; then
      sri="sha512-$(printf 'Y%.0s' {{1..86}})=="
    fi
    cat <<JSON
{{"name":"@bittensor/sdk-darwin-arm64","version":"{TEST_VERSION}","dist":{{"integrity":"$sri","attestations":{{"url":"{att_server.origin}/-/npm/v1/attestations/@bittensor%2Fsdk-darwin-arm64@{TEST_VERSION}"}}}}}}
JSON
    exit 0
  fi
  echo '{{"error":{{"code":"E404","summary":"Not Found"}}}}'
  exit 1
fi
if [ "$1" = "publish" ]; then
  if [[ "$2" == *"darwin-arm64"* ]] && [ "${{MOCK_RACE_CONFLICT:-false}}" = "true" ]; then
    touch "{root}/race-published"
    echo "npm error code EPUBLISHCONFLICT" >&2
    echo "npm error 403 You cannot publish over the previously published versions: {TEST_VERSION}." >&2
    exit 1
  fi
  exit 0
fi
exit 2
"""
            )
            mock_npm.chmod(mock_npm.stat().st_mode | stat.S_IXUSR)

            base_cmd = [
                "node",
                str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                "--dist-dir",
                str(stable_dist),
                "--expected-version",
                TEST_VERSION,
                "--expected-manifest-sha256",
                manifest_sha256,
                "--registry",
                att_server.origin,
                "--environment",
                "mainnet",
                "--npm-bin",
                str(mock_npm),
            ]

            # 1. Older npm fails closed.
            res_old = subprocess.run(
                base_cmd,
                env=dict(os.environ, MOCK_NPM_VERSION="11.5.0"),
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_old.returncode, 0)
            self.assertIn("11.5.1", res_old.stderr)

            # 2. Prerelease without --tag or with --tag latest fails closed.
            for extra in ([], ["--tag", "latest"]):
                res_pre = subprocess.run(
                    [
                        "node",
                        str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                        "--dist-dir",
                        str(rc_dist),
                        "--expected-version",
                        f"{TEST_VERSION}-rc.42",
                        "--expected-manifest-sha256",
                        rc_manifest_sha256,
                        "--registry",
                        att_server.origin,
                        "--npm-bin",
                        str(mock_npm),
                        *extra,
                    ],
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(res_pre.returncode, 0)

            # 3. Existing registry version with DIFFERENT dist.integrity fails closed.
            res_mismatch = subprocess.run(
                base_cmd,
                env=dict(os.environ, MOCK_EXISTING_MODE="mismatch"),
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_mismatch.returncode, 0)
            self.assertIn("dist.integrity", res_mismatch.stderr)

            # 4. Existing registry version with matching integrity but wrong env fails closed.
            res_wrong_env = subprocess.run(
                base_cmd,
                env=dict(os.environ, MOCK_EXISTING_MODE="wrong_env"),
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_wrong_env.returncode, 0)
            self.assertIn("provenance", res_wrong_env.stderr)

            # 5. .npmrc inside distDir fails closed.
            npmrc_file = stable_dist / ".npmrc"
            npmrc_file.write_text("//registry.npmjs.org/:_authToken=evil\n")
            try:
                res_npmrc = subprocess.run(base_cmd, capture_output=True, text=True)
                self.assertNotEqual(res_npmrc.returncode, 0)
                self.assertIn(".npmrc", res_npmrc.stderr)
            finally:
                npmrc_file.unlink()

            # 6. Tampered tarball fails closed.
            tampered_dist = root / "tampered-dist"
            shutil.copytree(stable_dist, tampered_dist)
            tampered_tgz = tampered_dist / manifest["packages"][1]["filename"]
            tampered_tgz.write_bytes(tampered_tgz.read_bytes() + b"x")
            res_tamper = subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                    "--dist-dir",
                    str(tampered_dist),
                    "--expected-version",
                    TEST_VERSION,
                    "--registry",
                    att_server.origin,
                    "--npm-bin",
                    str(mock_npm),
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_tamper.returncode, 0)

            # 7. RC dist-tag downgrade (existing next is rc.50 > rc.42) fails closed.
            res_downgrade = subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                    "--dist-dir",
                    str(rc_dist),
                    "--expected-version",
                    f"{TEST_VERSION}-rc.42",
                    "--expected-manifest-sha256",
                    rc_manifest_sha256,
                    "--tag",
                    "next",
                    "--registry",
                    att_server.origin,
                    "--environment",
                    "testnet",
                    "--npm-bin",
                    str(mock_npm),
                ],
                env=dict(
                    os.environ,
                    MOCK_DIST_TAGS=json.dumps({"next": f"{TEST_VERSION}-rc.50"}),
                ),
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_downgrade.returncode, 0)
            self.assertIn("newer version", res_downgrade.stderr)

            # 8. Happy path: scrubs case-insensitive npm env vars, skips already-published
            # linux-x64-gnu (matching integrity+provenance), recovers EPUBLISHCONFLICT on
            # darwin-arm64 after matching integrity+provenance, and publishes in platform-first order.
            log_file.write_text("")
            ok_env = dict(
                os.environ,
                MOCK_NPM_VERSION="11.5.1",
                MOCK_EXISTING_MODE="match",
                MOCK_RACE_CONFLICT="true",
                NPM_TOKEN="should-be-stripped",
                npm_token="should-be-stripped",
                NODE_AUTH_TOKEN="should-be-stripped",
                npm_config_registry="https://evil.example",
                NPM_CONFIG__AUTHTOKEN="should-be-stripped",
            )
            subprocess.run(base_cmd, env=ok_env, check=True)
            calls = log_file.read_text().splitlines()
            publish_calls = [c for c in calls if c.startswith("publish ")]
            self.assertEqual(len(publish_calls), 4)
            self.assertIn(
                f"bittensor-sdk-linux-arm64-gnu-{TEST_VERSION}.tgz --access public --provenance --registry {att_server.origin}",
                publish_calls[0],
            )
            self.assertIn(
                f"bittensor-sdk-darwin-arm64-{TEST_VERSION}.tgz --access public --provenance --registry {att_server.origin}",
                publish_calls[1],
            )
            self.assertIn(
                f"bittensor-sdk-darwin-x64-{TEST_VERSION}.tgz --access public --provenance --registry {att_server.origin}",
                publish_calls[2],
            )
            self.assertIn(
                f"bittensor-sdk-{TEST_VERSION}.tgz --access public --provenance --registry {att_server.origin}",
                publish_calls[3],
            )

            # 9. EPUBLISHCONFLICT race with MISMATCHED remote integrity fails closed!
            (root / "race-published").unlink(missing_ok=True)
            res_race_bad = subprocess.run(
                base_cmd,
                env=dict(
                    os.environ,
                    MOCK_EXISTING_MODE="match",
                    MOCK_RACE_CONFLICT="true",
                    MOCK_RACE_MISMATCH="true",
                ),
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_race_bad.returncode, 0)
            self.assertIn("dist.integrity", res_race_bad.stderr)


if __name__ == "__main__":
    unittest.main()
