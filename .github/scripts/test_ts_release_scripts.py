#!/usr/bin/env python3
"""Unit and real-npm tests for the TypeScript SDK npm release scripts."""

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
TEST_COMMIT = "a" * 40
PLATFORMS = ("linux-x64-gnu", "linux-arm64-gnu", "darwin-arm64", "darwin-x64")


def load_check_ts_release():
    spec = importlib.util.spec_from_file_location(
        "check_ts_release", SCRIPTS_DIR / "check-ts-release.py"
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def sha512_sri_and_hex(data: bytes) -> tuple[str, str]:
    digest = hashlib.sha512(data).digest()
    return f"sha512-{base64.b64encode(digest).decode('ascii')}", digest.hex()


def make_real_fulcio_cert_and_sign_dsse(
    extensions: dict[str, str], payload_type: str, payload_bytes: bytes
) -> tuple[str, str]:
    """Generate a genuine ECDSA P-256 X.509 cert with Fulcio v2 OIDs and sign DSSE PAE."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        key_pem = root / "key.pem"
        cert_der = root / "cert.der"
        ext_cfg = root / "ext.cnf"
        ext_lines = ["[req]", "distinguished_name=dn", "x509_extensions=v3", "[dn]", "CN=fulcio-test", "[v3]"]
        for oid, val in extensions.items():
            # Escape commas/newlines if any; Fulcio v2 (.8+) uses ASN1:UTF8String.
            last = int(oid.rsplit(".", 1)[-1])
            enc = f"ASN1:UTF8String:{val}" if last >= 8 else f"DER:{val.encode().hex()}"
            ext_lines.append(f"{oid}={enc}")
        ext_cfg.write_text("\n".join(ext_lines) + "\n")
        subprocess.run(
            ["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(key_pem)],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [
                "openssl", "req", "-x509", "-new", "-key", str(key_pem),
                "-subj", "/CN=fulcio-test", "-days", "1", "-config", str(ext_cfg),
                "-outform", "DER", "-out", str(cert_der),
            ],
            check=True,
            capture_output=True,
        )
        pt = payload_type.encode("utf-8")
        pae = f"DSSEv1 {len(pt)} ".encode() + pt + f" {len(payload_bytes)} ".encode() + payload_bytes
        sig_b64 = subprocess.check_output(
            [
                "node", "-e",
                "const c=require('node:crypto'),fs=require('node:fs');"
                "process.stdout.write(c.sign('sha256',fs.readFileSync(0),fs.readFileSync(process.argv[1])).toString('base64'))",
                str(key_pem),
            ],
            input=pae,
        ).decode("ascii")
        return base64.b64encode(cert_der.read_bytes()).decode("ascii"), sig_b64


def make_slsa_attestations(
    *,
    package: str,
    version: str,
    sha512_hex: str,
    repository: str = "RaoFoundation/subtensor",
    workflow: str = "release-train.yml",
    environment: str = "mainnet",
    ref: str = "refs/heads/main",
    commit: str = TEST_COMMIT,
    cert_commit: str | None = None,
    cert_ref: str | None = None,
    runner_env: str = "github-hosted",
    include_env_oid: bool = True,
    include_sub_oid: bool = True,
    sub_override: str | None = None,
    internal_env: str | None = None,
) -> dict:
    purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    wf_path = f".github/workflows/{workflow}"
    gh_internal: dict = {"event_name": "push"}
    if internal_env is not None:
        gh_internal["environment"] = internal_env
    statement = {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": purl, "digest": {"sha512": sha512_hex}}],
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": {
            "buildDefinition": {
                "buildType": "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1",
                "externalParameters": {
                    "workflow": {"ref": ref, "repository": f"https://github.com/{repository}", "path": wf_path}
                },
                "internalParameters": {"github": gh_internal},
                "resolvedDependencies": [
                    {"uri": f"git+https://github.com/{repository}@{ref}", "digest": {"gitCommit": commit}}
                ],
            },
            "runDetails": {"builder": {"id": "https://github.com/actions/runner/github-hosted"}},
        },
    }
    payload_bytes = json.dumps(statement).encode("utf-8")
    actual_cert_commit = commit if cert_commit is None else cert_commit
    actual_cert_ref = ref if cert_ref is None else cert_ref
    exts = {
        "1.3.6.1.4.1.57264.1.5": repository,
        "1.3.6.1.4.1.57264.1.8": "https://token.actions.githubusercontent.com",
        "1.3.6.1.4.1.57264.1.9": f"https://github.com/{repository}/{wf_path}@{ref}",
        "1.3.6.1.4.1.57264.1.10": actual_cert_commit,
        "1.3.6.1.4.1.57264.1.11": runner_env,
        "1.3.6.1.4.1.57264.1.12": f"https://github.com/{repository}",
        "1.3.6.1.4.1.57264.1.13": actual_cert_commit,
        "1.3.6.1.4.1.57264.1.14": actual_cert_ref,
    }
    if include_env_oid:
        exts["1.3.6.1.4.1.57264.1.23"] = environment
    if include_sub_oid:
        exts["1.3.6.1.4.1.57264.1.24"] = sub_override or f"repo:{repository}:environment:{environment}"
    cert_b64, sig_b64 = make_real_fulcio_cert_and_sign_dsse(
        exts,
        "application/vnd.in-toto+json",
        payload_bytes,
    )
    return {
        "attestations": [
            {
                "predicateType": "https://slsa.dev/provenance/v1",
                "bundle": {
                    "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
                    "verificationMaterial": {"certificate": {"rawBytes": cert_b64}},
                    "dsseEnvelope": {
                        "payload": base64.b64encode(payload_bytes).decode("ascii"),
                        "payloadType": "application/vnd.in-toto+json",
                        "signatures": [{"sig": sig_b64}],
                    },
                },
            }
        ]
    }


def build_registry_fixture(
    mod,
    version: str,
    *,
    registry: str = "https://registry.npmjs.org",
    repository: str = "RaoFoundation/subtensor",
    workflow: str = "release-train.yml",
    environment: str = "mainnet",
    ref: str = "refs/heads/main",
    commit: str = TEST_COMMIT,
    dist_tag: str = "latest",
    **att_kwargs,
) -> dict[str, dict]:
    responses: dict[str, dict] = {}
    opt_deps = {plat: version for plat in mod.PLATFORM_PACKAGES}
    for pkg in mod.PACKAGES:
        sri, sha512_hex = sha512_sri_and_hex(f"tarball-{pkg}@{version}".encode())
        enc = pkg.replace("/", "%2F")
        att_url = f"{registry}/-/npm/v1/attestations/{enc}@{version}"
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
        responses[f"{registry}/{enc}"] = {"name": pkg, "dist-tags": {dist_tag: version}}
        responses[f"{registry}/{enc}/{version}"] = meta
        responses[att_url] = make_slsa_attestations(
            package=pkg, version=version, sha512_hex=sha512_hex,
            repository=repository, workflow=workflow, environment=environment, ref=ref, commit=commit,
            **att_kwargs,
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
        (sdk_dir / name).write_bytes((REPO_ROOT / "sdk" / "bittensor-ts" / name).read_bytes())
    license_path = root / "LICENSE"
    license_path.write_bytes((REPO_ROOT / "LICENSE").read_bytes())

    for rel in (
        "dist/index.js", "dist/index.mjs", "dist/index.d.ts", "dist/index.js.map",
        "dist/browser.mjs", "dist/browser.d.ts", "dist/extension-dapp.js",
        "dist/wasm/bittensor_core_wasm.js", "dist/wasm/bittensor_core_wasm_bg.js",
        "dist/wasm/bittensor_core_wasm_bg.wasm",
    ):
        (sdk_dir / rel).write_text(f"// fixture {rel}\n")
    (sdk_dir / "dist" / "wasm" / "package.json").write_text('{"type":"module"}\n')
    (sdk_dir / "bittensor_sdk.linux-x64-gnu.node").write_bytes(b"STRAY_NODE")

    plat_refs = "\n".join(f"// @bittensor/sdk-{p}" for p in PLATFORMS)
    (native_dir / "native.cjs").write_text(
        f"{plat_refs}\n"
        f"if (bindingPackageVersion !== '{version}') "
        f"throw new Error('expected {version} but got ' + bindingPackageVersion);\n"
    )
    (native_dir / "native.generated.d.ts").write_text("export function bindingVersion(): string\n")
    for plat in PLATFORMS:
        (native_dir / f"bittensor_sdk.{plat}.node").write_bytes(f"BIN-{plat}".encode())
    return sdk_dir, native_dir, license_path


class _MockRegistryServer:
    def __init__(self, handler_fn):
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                status, headers, body = handler_fn(self.path)
                self.send_response(status)
                for k, v in headers.items():
                    self.send_header(k, v)
                if body is not None:
                    self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                if body:
                    self.wfile.write(body)

            def log_message(self, format, *args):  # noqa: A002
                return

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    @property
    def origin(self) -> str:
        return f"http://127.0.0.1:{self.server.server_address[1]}"

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


class TsReleaseScriptsTest(unittest.TestCase):
    def test_check_ts_release_provenance_dsse_redirects_and_der(self) -> None:
        mod = load_check_ts_release()
        present = build_registry_fixture(mod, TEST_VERSION)

        # Complete attested release with real ECDSA P-256 DSSE signature + commit(s) + tag.
        verified = mod.check_release(
            version=TEST_VERSION,
            expected_commit=(TEST_COMMIT, "c" * 40),
            expected_tag="latest",
            get_json=present.get,
        )
        self.assertEqual(len(verified), 5)

        # Tampered DSSE payload with unchanged signature MUST fail cryptographic verification.
        tampered = json.loads(json.dumps(present))
        att_key = f"https://registry.npmjs.org/-/npm/v1/attestations/@bittensor%2Fsdk@{TEST_VERSION}"
        env = tampered[att_key]["attestations"][0]["bundle"]["dsseEnvelope"]
        st = json.loads(base64.b64decode(env["payload"]))
        st["predicate"]["buildDefinition"]["internalParameters"]["github"]["event_name"] = "workflow_dispatch"
        env["payload"] = base64.b64encode(json.dumps(st).encode()).decode("ascii")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=tampered.get)

        # Missing, deprecated, bad optionalDeps, wrong tag, wrong ref, wrong commit, wrong env/repo/workflow.
        for mutate in (
            lambda d: d.pop(f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"].__setitem__("deprecated", "bad"),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["optionalDependencies"].pop("@bittensor/sdk-darwin-x64"),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["dist"].pop("integrity"),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["dist"]["attestations"].__setitem__("url", f"https://evil.example/-/npm/v1/attestations/@bittensor%2Fsdk@{TEST_VERSION}"),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk"]["dist-tags"].__setitem__("latest", "2.4.6"),
        ):
            copy = json.loads(json.dumps(present))
            mutate(copy)
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=copy.get)

        for kwargs in (
            {"environment": "testnet"},
            {"repository": "EvilOrg/subtensor"},
            {"workflow": "pr-check.yml"},
            {"ref": "refs/heads/feature"},
            {"commit": "b" * 40},
            {"cert_commit": "b" * 40},
            {"cert_ref": "refs/heads/other"},
            # Untrusted internalParameters.github.environment alone (no Fulcio .23/.24) MUST fail!
            {"include_env_oid": False, "include_sub_oid": False, "internal_env": "mainnet"},
            # Disagreeing .23 and .24 MUST fail!
            {"include_env_oid": True, "include_sub_oid": True, "sub_override": "repo:RaoFoundation/subtensor:environment:testnet"},
        ):
            bad = build_registry_fixture(mod, TEST_VERSION, **kwargs)
            with self.assertRaises(mod.IncompleteRelease, msg=f"expected fail for {kwargs}"):
                mod.check_release(
                    version=TEST_VERSION, expected_commit=TEST_COMMIT, get_json=bad.get
                )

        # Immutable GitHub OIDC subject format accepted when Fulcio .23 matches environment (M2).
        immut = build_registry_fixture(
            mod, TEST_VERSION, sub_override="repo_id:12345:environment:mainnet"
        )
        self.assertEqual(len(mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=immut.get)), 5)

        # Malformed nested registry JSON types raise RegistryError (exit 2), not AttributeError (L7).
        for bad_mut in (
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"].__setitem__("dist", "not-a-dict"),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"].__setitem__("optionalDependencies", ["bad"]),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk"].__setitem__("dist-tags", ["bad"]),
            lambda d: d[att_key].__setitem__("attestations", "not-a-list"),
        ):
            bad_shape = json.loads(json.dumps(present))
            bad_mut(bad_shape)
            with self.assertRaises(mod.RegistryError):
                mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=bad_shape.get)

        # Remote plaintext http:// registry MUST be rejected (M6).
        with self.assertRaises(ValueError):
            mod.check_release(version=TEST_VERSION, registry="http://registry.npmjs.org", get_json=present.get)

        # Prerelease rejected without allow_prerelease, accepted with testnet provenance.
        with self.assertRaises(ValueError):
            mod.check_release(version=f"{TEST_VERSION}-rc.1", get_json=present.get)
        rc_present = build_registry_fixture(
            mod, f"{TEST_VERSION}-rc.1", environment="testnet", workflow="release-train.yml", dist_tag="next"
        )
        self.assertEqual(
            len(mod.check_release(version=f"{TEST_VERSION}-rc.1", allow_prerelease=True, expected_tag="next", get_json=rc_present.get)),
            5,
        )

        # Leading-zero SemVer rejected; HTTPException -> RegistryError (exit 2).
        for bad_ver in ("01.2.3", "1.2.3-rc.01", "1.2.3-rc..1"):
            with self.assertRaises(ValueError):
                mod.check_release(version=bad_ver, allow_prerelease=True, get_json=present.get)
        with mock.patch.object(mod._OPENER, "open", side_effect=http.client.RemoteDisconnected("closed")):
            with self.assertRaises(mod.RegistryError):
                mod.fetch_json("https://registry.npmjs.org/@bittensor%2Fsdk/2.4.7")

        # HTTP 302 redirect MUST be rejected (L1).
        redir = _MockRegistryServer(lambda _p: (302, {"Location": "https://evil.example/"}, b""))
        self.addCleanup(redir.close)
        with self.assertRaises(mod.RegistryError):
            mod.fetch_json(f"{redir.origin}/@bittensor%2Fsdk/{TEST_VERSION}")

        # OpenSSL ASN.1 parser rejects malformed / high-bit 32-bit length DER cleanly (M2/L3).
        with self.assertRaises(ValueError):
            mod.extract_fulcio_extensions(bytes([0x01, 0x84, 0xFF, 0xFF, 0xFF, 0xFA]))

    def test_verify_ts_native_relative_path_macho_allowlist_and_elf_checks(self) -> None:
        # H1 + L3: exercises verify-ts-native.sh cross-platform via mocked toolchain binaries.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            mock_bin = root / "bin"
            mock_bin.mkdir()
            (root / "ts-native-out").mkdir()
            # Valid relative JS module (NO "./" prefix!) proving path.resolve() fixes H1.
            rel_addon = "ts-native-out/bittensor_sdk.darwin-arm64.js"
            (root / rel_addon).write_text(
                "module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => true }\n"
            )
            for name, body in {
                "file": '#!/bin/sh\necho "$1: Mach-O 64-bit dynamically linked shared library arm64"\n',
                "lipo": '#!/bin/sh\n[ "$1" = "-archs" ] && echo "arm64" || echo "Non-fat file: $2 is architecture: arm64"\n',
                "otool": '#!/bin/sh\nif [ "$1" = "-L" ]; then printf "%s:\\n\\t%s\\n\\t/usr/lib/libSystem.B.dylib (compatibility)\\n\\t${MOCK_EXTRA_DYLIB:-/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation} (compatibility)\\n" "$2" "$2"; else printf "cmd LC_BUILD_VERSION\\n  minos 11.0\\n"; fi\n',
                "nm": '#!/bin/sh\necho "0000000000001000 T _napi_register_module_v1"\n',
                "ldd": '#!/bin/sh\necho "libc.so.6 => /lib64/libc.so.6"\n',
                "readelf": '#!/bin/sh\nprintf " 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\\n 0x0000000000000001 (NEEDED) Shared library: [libstdc++.so.6]\\n"\n',
                "objdump": '#!/bin/sh\nprintf "00000000 DF *UND* 0 GLIBC_2.17 memcpy\\n00000000 DF *UND* 0 ${MOCK_CXX_SYM:-GLIBCXX_3.4.19} _Zfoo\\n"\n',
            }.items():
                p = mock_bin / name
                p.write_text(body)
                p.chmod(p.stat().st_mode | stat.S_IXUSR)

            env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}")
            # H1: relative path without "./" loads cleanly via path.resolve().
            subprocess.run(
                [str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_addon, "arm64", "11.0", "true"],
                cwd=root, env=env, check=True, capture_output=True, text=True,
            )
            # L3: non-allowlisted Mach-O dylib rejected.
            bad_dylib = subprocess.run(
                [str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_addon, "arm64", "11.0", "false"],
                cwd=root, env=dict(env, MOCK_EXTRA_DYLIB="/tmp/evil.dylib"), capture_output=True, text=True,
            )
            self.assertNotEqual(bad_dylib.returncode, 0)
            self.assertIn("outside macOS system allowlist", bad_dylib.stdout + bad_dylib.stderr)
            # H1 (ELF): libstdc++.so.6 under ceiling passes; GLIBCXX ceiling breach and GLIBC_PRIVATE fail.
            subprocess.run(
                [str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_addon, "2.17", "3.4.19", "1.3.7"],
                cwd=root, env=env, check=True, capture_output=True, text=True,
            )
            for bad_sym, needle in (("GLIBCXX_3.4.30", "exceeding floor"), ("GLIBC_PRIVATE", "GLIBC_PRIVATE")):
                bad_elf = subprocess.run(
                    [str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_addon, "2.17", "3.4.19", "1.3.7"],
                    cwd=root, env=dict(env, MOCK_CXX_SYM=bad_sym), capture_output=True, text=True,
                )
                self.assertNotEqual(bad_elf.returncode, 0)
                self.assertIn(needle, bad_elf.stdout + bad_elf.stderr)

    def test_package_json_prepublish_and_prepack_guards(self) -> None:
        sdk_root = REPO_ROOT / "sdk" / "bittensor-ts"
        pkg = json.loads((sdk_root / "package.json").read_text())
        for script_name in ("prepublishOnly", "prepack"):
            cmd = pkg["scripts"][script_name].split(" && ")[0]
            direct = subprocess.run(["bash", "-c", cmd], cwd=sdk_root, capture_output=True, text=True)
            self.assertNotEqual(direct.returncode, 0, f"{script_name} must block direct run")
            self.assertIn("prepare-ts-dist.cjs", direct.stderr)
            with tempfile.TemporaryDirectory() as tmp:
                (Path(tmp) / "scripts").mkdir()
                shutil.copy2(sdk_root / "scripts" / "check-publish-layout.cjs", Path(tmp) / "scripts" / "check-publish-layout.cjs")
                staged = dict(pkg)
                staged["optionalDependencies"] = {f"@bittensor/sdk-{p}": pkg["version"] for p in PLATFORMS}
                (Path(tmp) / "package.json").write_text(json.dumps(staged))
                ok = subprocess.run(["bash", "-c", cmd], cwd=tmp, capture_output=True, text=True)
                self.assertEqual(ok.returncode, 0, ok.stderr)

    def test_prepare_relabel_real_npm_and_publish_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            stable_dist = root / "stable-dist"
            rc_dist = root / "rc-dist"
            stable_dist.mkdir()
            (stable_dist / "stale-0.0.1.tgz").write_bytes(b"stale")

            prepare_flags = (
                []
                if (REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules" / ".bin" / "napi").is_file()
                else ["--fallback-npm-dirs"]
            )
            if not prepare_flags:
                (sdk_dir / "node_modules").symlink_to(REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules")
            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"),
                    "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir),
                    "--out-dir", str(stable_dist), "--license", str(license_path),
                    "--source-commit", TEST_COMMIT, *prepare_flags,
                ],
                check=True,
            )
            self.assertFalse((stable_dist / "stale-0.0.1.tgz").exists())
            manifest_bytes = (stable_dist / "manifest.json").read_bytes()
            manifest_sha256 = hashlib.sha256(manifest_bytes).hexdigest()
            manifest = json.loads(manifest_bytes)
            self.assertEqual(manifest["sourceCommit"], TEST_COMMIT)

            # Relabel to RC with matching manifest SHA-256 (and reject mismatch).
            bad_m = subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"),
                    "--in-dir", str(stable_dist), "--out-dir", str(rc_dist),
                    "--version", f"{TEST_VERSION}-rc.42", "--expected-manifest-sha256", "0" * 64,
                ],
                capture_output=True, text=True,
            )
            self.assertNotEqual(bad_m.returncode, 0)
            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"),
                    "--in-dir", str(stable_dist), "--out-dir", str(rc_dist),
                    "--version", f"{TEST_VERSION}-rc.42", "--expected-manifest-sha256", manifest_sha256,
                ],
                check=True,
            )
            rc_manifest_sha256 = hashlib.sha256((rc_dist / "manifest.json").read_bytes()).hexdigest()

            # Negative tarball checks with exact expected error reasons (M1, M2, L7).
            expected_err = {
                "shadow-root": "outside package/",
                "symlink": "non-regular tar entry",
                "inner-npmrc": "Refusing .npmrc",
                "bad-publish-config": 'publishConfig must strictly be {"access":"public"}',
            }
            for case, needle in expected_err.items():
                bad_dir = root / f"bad-{case}"
                shutil.copytree(stable_dist, bad_dir)
                bm = json.loads((bad_dir / "manifest.json").read_text())
                target_tgz = bad_dir / bm["packages"][0]["filename"]
                if case == "bad-publish-config":
                    with tarfile.open(target_tgz, "r:gz") as rf:
                        members = [(m, rf.extractfile(m).read() if m.isfile() else None) for m in rf.getmembers()]
                    with tarfile.open(target_tgz, "w:gz") as wf:
                        for m, data in members:
                            if m.name == "package/package.json":
                                p = json.loads(data)
                                p["publishConfig"]["tag"] = "hijack"
                                data = json.dumps(p).encode()
                                m.size = len(data)
                            wf.addfile(m, io.BytesIO(data) if data is not None else None)
                else:
                    with tarfile.open(target_tgz, "w:gz") as tf:
                        if case == "shadow-root":
                            for name, body in (("package/package.json", b"{}"), ("a/package.json", b"{}")):
                                info = tarfile.TarInfo(name=name); info.size = len(body); tf.addfile(info, io.BytesIO(body))
                        elif case == "symlink":
                            info = tarfile.TarInfo(name="package/link"); info.type = tarfile.SYMTYPE; info.linkname = "/etc/passwd"; tf.addfile(info)
                        elif case == "inner-npmrc":
                            info = tarfile.TarInfo(name="package/.NPMRC"); info.size = 4; tf.addfile(info, io.BytesIO(b"x=1\n"))
                raw = target_tgz.read_bytes()
                bm["packages"][0]["sha256"] = hashlib.sha256(raw).hexdigest()
                bm["packages"][0]["bytes"] = len(raw)
                (bad_dir / "manifest.json").write_text(json.dumps(bm))
                res = subprocess.run(
                    ["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(bad_dir), "--out-dir", str(root / f"out-{case}"), "--version", f"{TEST_VERSION}-rc.9"],
                    capture_output=True, text=True,
                )
                self.assertNotEqual(res.returncode, 0, f"{case} must fail")
                self.assertIn(needle, res.stderr, f"{case} failed for wrong reason: {res.stderr}")

            # M6: preflight_manifest rejects path traversal filenames directly.
            mod = load_check_ts_release()
            bad_manifest = root / "bad-manifest.json"
            bm2 = json.loads((stable_dist / "manifest.json").read_text())
            bm2["packages"][0]["filename"] = "../escape.tgz"
            bad_manifest.write_text(json.dumps(bm2))
            with self.assertRaises(ValueError):
                mod.preflight_manifest(manifest_path=bad_manifest, version=TEST_VERSION, tag="latest", get_json=lambda _u: None)

            # Live local HTTP registry serving packuments, version metadata, and REAL signed attestations.
            sris = {}
            for e in manifest["packages"]:
                sris[e["name"]] = sha512_sri_and_hex((stable_dist / e["filename"]).read_bytes())

            state = {
                "dist_tags": {},         # pkg -> {tag: ver}
                "published": {},         # (pkg, ver) -> metadata dict
                "attestations": {},      # path -> doc
                "race_polls": 0,
                "race_visible_after": 1,
                "race_att_polls": 0,
                "race_att_visible_after": 2,  # M7: version 200 arrives before attestation 200!
                "race_mismatch": False,
            }

            def reg_handler(req_path: str):
                if req_path.startswith("/-/npm/v1/attestations/"):
                    if "darwin-arm64" in req_path and (root / "race-triggered").exists():
                        state["race_att_polls"] += 1
                        if state["race_att_polls"] < state["race_att_visible_after"]:
                            return (404, {}, b"{}")
                    doc = state["attestations"].get(req_path)
                    return (200, {"Content-Type": "application/json"}, json.dumps(doc).encode()) if doc else (404, {}, b"{}")
                parts = req_path.lstrip("/").split("/")
                pkg = parts[0].replace("%2F", "/").replace("%2f", "/")
                if len(parts) == 1:
                    if pkg in state["dist_tags"]:
                        return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "dist-tags": state["dist_tags"][pkg]}).encode())
                    return (404, {}, b"{}")
                ver = parts[1]
                if pkg == "@bittensor/sdk-darwin-arm64" and (root / "race-triggered").exists():
                    state["race_polls"] += 1
                    if state["race_polls"] >= state["race_visible_after"]:
                        sri = "sha512-" + "X" * 86 + "==" if state["race_mismatch"] else sris[pkg][0]
                        att_path = f"/-/npm/v1/attestations/@bittensor%2Fsdk-darwin-arm64@{ver}"
                        meta = {"name": pkg, "version": ver, "dist": {"integrity": sri, "tarball": f"{reg.origin}/{pkg}/-/x.tgz", "attestations": {"url": f"{reg.origin}{att_path}"}}}
                        return (200, {"Content-Type": "application/json"}, json.dumps(meta).encode())
                    return (404, {}, b"{}")
                meta = state["published"].get((pkg, ver))
                if meta is not None:
                    return (200, {"Content-Type": "application/json"}, json.dumps(meta).encode())
                return (404, {}, b"{}")

            reg = _MockRegistryServer(reg_handler)
            self.addCleanup(reg.close)
            for pkg in ("@bittensor/sdk-linux-x64-gnu", "@bittensor/sdk-darwin-arm64", "@bittensor/sdk"):
                enc = pkg.replace("/", "%2F")
                state["attestations"][f"/-/npm/v1/attestations/{enc}@{TEST_VERSION}"] = make_slsa_attestations(
                    package=pkg, version=TEST_VERSION, sha512_hex=sris[pkg][1], environment="mainnet", commit=TEST_COMMIT
                )

            # C1 + M1 REAL npm smoke test: run real `npm` with poisonous cwd .npmrc and env vars!
            poison_cwd = root / "poison-cwd"
            poison_cwd.mkdir()
            (poison_cwd / ".npmrc").write_text("@bittensor:registry=https://evil.example/\nregistry=https://evil.example/\n")
            real_npm_env = dict(
                os.environ,
                NPM_TOKEN="leak", npm_token="leak", NODE_AUTH_TOKEN="leak",
                npm_config_registry="https://evil.example", NPM_ID_TOKEN="leak", SIGSTORE_ID_TOKEN="leak",
            )
            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                    "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION,
                    "--expected-manifest-sha256", manifest_sha256,
                    "--expected-source-commit", TEST_COMMIT, "--expected-commit", TEST_COMMIT,
                    "--registry", reg.origin, "--dry-run", "--allow-old-npm",
                ],
                cwd=poison_cwd, env=real_npm_env, check=True,
            )

            # Mock npm binary verifying distinct user/global configs, empty cwd, scrubbed tokens, and publish order.
            log_file = root / "npm-calls.log"
            mock_npm = root / "mock-npm"
            mock_npm.write_text(
                f"""#!/usr/bin/env bash
set -euo pipefail
if [ "$NPM_CONFIG_USERCONFIG" = "$NPM_CONFIG_GLOBALCONFIG" ] || [ ! -f "$NPM_CONFIG_USERCONFIG" ] || [ ! -f "$NPM_CONFIG_GLOBALCONFIG" ]; then
  echo "ERROR: distinct existing user/global npmrc required" >&2; exit 97
fi
if [ -f ".npmrc" ]; then
  echo "ERROR: npm ran in cwd with .npmrc" >&2; exit 96
fi
while IFS='=' read -r k _; do
  case "$k" in
    NPM_CONFIG_REGISTRY|NPM_CONFIG_USERCONFIG|NPM_CONFIG_GLOBALCONFIG) ;;
    [Nn][Pp][Mm]_[Tt][Oo][Kk][Ee][Nn]|[Nn][Oo][Dd][Ee]_[Aa][Uu][Tt][Hh]_[Tt][Oo][Kk][Ee][Nn]|[Nn][Pp][Mm]_[Cc][Oo][Nn][Ff][Ii][Gg]_*|[Nn][Pp][Mm]_[Ii][Dd]_[Tt][Oo][Kk][Ee][Nn]|[Ss][Ii][Gg][Ss][Tt][Oo][Rr][Ee]_[Ii][Dd]_[Tt][Oo][Kk][Ee][Nn])
      echo "ERROR: leaked env var $k" >&2; exit 99 ;;
  esac
done < <(env)
if [ "$1" = "--version" ]; then echo "${{MOCK_NPM_VERSION:-11.5.1}}"; exit 0; fi
echo "$*" >> "{log_file}"
if [ "$1" = "publish" ] && [[ "$2" == *"darwin-arm64"* ]] && [ "${{MOCK_RACE_CONFLICT:-false}}" = "true" ]; then
  touch "{root}/race-triggered"
  echo "npm error code EPUBLISHCONFLICT" >&2
  exit 1
fi
exit 0
"""
            )
            mock_npm.chmod(mock_npm.stat().st_mode | stat.S_IXUSR)

            base_cmd = [
                "node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION,
                "--expected-manifest-sha256", manifest_sha256,
                "--expected-source-commit", TEST_COMMIT, "--expected-commit", TEST_COMMIT,
                "--registry", reg.origin, "--npm-bin", str(mock_npm),
                "--conflict-retry-ms", "10",
            ]

            # Older npm fails closed.
            self.assertNotEqual(subprocess.run(base_cmd, env=dict(os.environ, MOCK_NPM_VERSION="11.5.0"), capture_output=True).returncode, 0)

            # M6: conflict at position 5 (@bittensor/sdk) aborts BEFORE uploading ANY of the 4 platform packages!
            log_file.write_text("")
            state["published"][("@bittensor/sdk", TEST_VERSION)] = {
                "name": "@bittensor/sdk", "version": TEST_VERSION,
                "optionalDependencies": {f"@bittensor/sdk-{p}": TEST_VERSION for p in PLATFORMS},
                "dist": {"integrity": "sha512-" + "Z" * 86 + "==", "tarball": f"{reg.origin}/x.tgz", "attestations": {"url": f"{reg.origin}/-/npm/v1/attestations/@bittensor%2Fsdk@{TEST_VERSION}"}},
            }
            self.assertNotEqual(subprocess.run(base_cmd, capture_output=True).returncode, 0)
            self.assertEqual(log_file.read_text(), "", "M6: zero uploads must occur when preflight fails on pkg 5")
            state["published"].clear()

            # M7: deprecated already-published package fails preflight with zero uploads.
            state["published"][("@bittensor/sdk-linux-x64-gnu", TEST_VERSION)] = {
                "name": "@bittensor/sdk-linux-x64-gnu", "version": TEST_VERSION, "deprecated": "broken",
                "dist": {"integrity": sris["@bittensor/sdk-linux-x64-gnu"][0], "tarball": f"{reg.origin}/x.tgz", "attestations": {"url": f"{reg.origin}/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}"}},
            }
            self.assertNotEqual(subprocess.run(base_cmd, capture_output=True).returncode, 0)
            self.assertEqual(log_file.read_text(), "")
            state["published"].clear()

            # M12: stable `latest` dist-tag downgrade blocked before any upload.
            state["dist_tags"]["@bittensor/sdk"] = {"latest": "2.5.0"}
            self.assertNotEqual(subprocess.run(base_cmd, capture_output=True).returncode, 0)
            self.assertEqual(log_file.read_text(), "")
            state["dist_tags"].clear()

            # M11: RC `next` downgrade blocked even when NO `latest` dist-tag exists!
            state["dist_tags"]["@bittensor/sdk"] = {"placeholder": "0.0.0-placeholder.0", "next": f"{TEST_VERSION}-rc.50"}
            rc_cmd = [
                "node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                "--dist-dir", str(rc_dist), "--expected-version", f"{TEST_VERSION}-rc.42",
                "--expected-manifest-sha256", rc_manifest_sha256,
                "--tag", "next", "--registry", reg.origin, "--npm-bin", str(mock_npm),
            ]
            res_rc = subprocess.run(rc_cmd, capture_output=True, text=True)
            self.assertNotEqual(res_rc.returncode, 0)
            self.assertIn("backward", res_rc.stderr)
            state["dist_tags"].clear()

            # M3: already-published version with matching bytes/provenance but stale `latest` dist-tag fails with repair command.
            state["dist_tags"]["@bittensor/sdk-linux-x64-gnu"] = {"latest": "2.4.6"}
            state["published"][("@bittensor/sdk-linux-x64-gnu", TEST_VERSION)] = {
                "name": "@bittensor/sdk-linux-x64-gnu", "version": TEST_VERSION,
                "dist": {
                    "integrity": sris["@bittensor/sdk-linux-x64-gnu"][0],
                    "tarball": f"{reg.origin}/@bittensor/sdk-linux-x64-gnu/-/x.tgz",
                    "attestations": {"url": f"{reg.origin}/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}"},
                },
            }
            bad_tag = subprocess.run(base_cmd, capture_output=True, text=True)
            self.assertNotEqual(bad_tag.returncode, 0)
            self.assertIn("npm dist-tag add", bad_tag.stderr)

            # Happy path + M7: linux-x64-gnu already published (matching integrity + provenance + `latest` tag),
            # darwin-arm64 hits EPUBLISHCONFLICT where version metadata appears before attestation 200 (M7).
            state["dist_tags"]["@bittensor/sdk-linux-x64-gnu"] = {"latest": TEST_VERSION}
            state["dist_tags"]["@bittensor/sdk-darwin-arm64"] = {"latest": TEST_VERSION}
            log_file.write_text("")
            subprocess.run(
                base_cmd,
                cwd=poison_cwd,
                env=dict(real_npm_env, MOCK_NPM_VERSION="11.5.1", MOCK_RACE_CONFLICT="true"),
                check=True,
            )
            self.assertGreaterEqual(state["race_att_polls"], 2, "M7: expected retry across transient 404 attestation lag")
            pub_calls = [c for c in log_file.read_text().splitlines() if c.startswith("publish ")]
            self.assertEqual(len(pub_calls), 4)
            self.assertIn(f"bittensor-sdk-linux-arm64-gnu-{TEST_VERSION}.tgz --access public --provenance --tag latest", pub_calls[0])
            self.assertIn(f"bittensor-sdk-darwin-arm64-{TEST_VERSION}.tgz --access public --provenance --tag latest", pub_calls[1])
            self.assertIn(f"bittensor-sdk-darwin-x64-{TEST_VERSION}.tgz --access public --provenance --tag latest", pub_calls[2])
            self.assertIn(f"bittensor-sdk-{TEST_VERSION}.tgz --access public --provenance --tag latest", pub_calls[3])

            # H3: partial watcher retry after main advances from commit B to C (omits --expected-commit, keeps --expected-source-commit).
            (root / "race-triggered").unlink(missing_ok=True)
            state["attestations"][f"/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}"] = make_slsa_attestations(
                package="@bittensor/sdk-linux-x64-gnu", version=TEST_VERSION,
                sha512_hex=sris["@bittensor/sdk-linux-x64-gnu"][1],
                workflow="watch-mainnet-release.yml", environment="mainnet", commit="b" * 40,
            )
            log_file.write_text("")
            watcher_cmd = [
                "node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION,
                "--expected-manifest-sha256", manifest_sha256,
                "--expected-source-commit", TEST_COMMIT,
                "--registry", reg.origin, "--npm-bin", str(mock_npm),
            ]
            subprocess.run(watcher_cmd, check=True)
            self.assertEqual(len([c for c in log_file.read_text().splitlines() if c.startswith("publish ")]), 4)

            # EPUBLISHCONFLICT revealing mismatched remote integrity fails closed!
            (root / "race-triggered").unlink(missing_ok=True)
            state["race_polls"] = 0
            state["race_att_polls"] = 0
            state["race_mismatch"] = True
            self.assertNotEqual(
                subprocess.run(base_cmd, env=dict(os.environ, MOCK_RACE_CONFLICT="true"), capture_output=True).returncode,
                0,
            )

    def test_smoke_registry_automatic_optional_dependency(self) -> None:
        node_major = int(subprocess.check_output(["node", "-p", "process.versions.node.split('.')[0]"], text=True).strip())
        if node_major < 22:
            self.skipTest(f"Node >= 22 required for engines.node optionalDependencies check (found Node {node_major})")
        sys_name, mach = platform.system().lower(), platform.machine().lower()
        abi_map = {
            ("darwin", "arm64"): "darwin-arm64", ("darwin", "aarch64"): "darwin-arm64",
            ("darwin", "x86_64"): "darwin-x64", ("linux", "x86_64"): "linux-x64-gnu",
            ("linux", "aarch64"): "linux-arm64-gnu", ("linux", "arm64"): "linux-arm64-gnu",
        }
        host_abi = abi_map.get((sys_name, mach))
        if host_abi is None:
            self.skipTest(f"Unsupported host platform {sys_name}/{mach}")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            dist = root / "dist"
            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"),
                    "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir),
                    "--out-dir", str(dist), "--license", str(license_path), "--fallback-npm-dirs",
                ],
                check=True,
            )
            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"),
                    "--dist-dir", str(dist), "--platform-abi", host_abi,
                    "--only-registry-test", "--stub-external-deps",
                ],
                check=True,
            )


if __name__ == "__main__":
    unittest.main()
