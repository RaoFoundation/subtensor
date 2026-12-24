#!/usr/bin/env python3
"""Unit tests for the TypeScript SDK npm release scripts and workflows."""

from __future__ import annotations

import base64
import datetime
import hashlib
import http.client
import http.server
import importlib.util
import io
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

import yaml
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID, ObjectIdentifier

SCRIPTS_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parents[1]
TARGETS = json.loads((SCRIPTS_DIR / "ts-targets.json").read_text())["targets"]
PLATFORMS = tuple(t["platformArchABI"] for t in TARGETS)
TEST_VERSION = "2.4.7"
TEST_COMMIT = "a" * 40


def load_check_ts_release():
    spec = importlib.util.spec_from_file_location("check_ts_release", SCRIPTS_DIR / "check-ts-release.py")
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def sha512_sri_and_hex(data: bytes) -> tuple[str, str]:
    digest = hashlib.sha512(data).digest()
    return "sha512-" + base64.b64encode(digest).decode("ascii"), digest.hex()


def _der_utf8(s: str) -> bytes:
    raw = s.encode("utf-8")
    n = len(raw)
    hdr = bytes([0x0C, n]) if n < 0x80 else (bytes([0x0C, 0x81, n]) if n < 256 else bytes([0x0C, 0x82, n >> 8, n & 0xFF]))
    return hdr + raw


def make_fulcio_cert_and_sign_dsse(extensions: dict[str, str], payload_type: str, payload_bytes: bytes) -> tuple[str, str]:
    key = ec.generate_private_key(ec.SECP256R1())
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "fulcio-test")])
    builder = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(minutes=5))
        .not_valid_after(now + datetime.timedelta(hours=1))
    )
    for oid, val in extensions.items():
        arc = int(oid.rsplit(".", 1)[-1])
        raw = _der_utf8(val) if arc >= 8 else val.encode("utf-8")
        builder = builder.add_extension(x509.UnrecognizedExtension(ObjectIdentifier(oid), raw), critical=False)
    cert_der = builder.sign(key, hashes.SHA256()).public_bytes(serialization.Encoding.DER)
    pt = payload_type.encode("utf-8")
    pae = f"DSSEv1 {len(pt)} ".encode() + pt + f" {len(payload_bytes)} ".encode() + payload_bytes
    sig = key.sign(pae, ec.ECDSA(hashes.SHA256()))
    return base64.b64encode(cert_der).decode("ascii"), base64.b64encode(sig).decode("ascii")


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
    include_env_oid: bool = True,
    include_sub_oid: bool = True,
    sub_override: str | None = None,
    internal_env: str | None = None,
) -> dict:
    purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    wf_path = f".github/workflows/{workflow}"
    gh_int = {"event_name": "push", **({"environment": internal_env} if internal_env else {})}
    statement = {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": purl, "digest": {"sha512": sha512_hex}}],
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": {
            "buildDefinition": {
                "buildType": "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1",
                "externalParameters": {"workflow": {"ref": ref, "repository": f"https://github.com/{repository}", "path": wf_path}},
                "internalParameters": {"github": gh_int},
                "resolvedDependencies": [{"uri": f"git+https://github.com/{repository}@{ref}", "digest": {"gitCommit": commit}}],
            },
            "runDetails": {"builder": {"id": "https://github.com/actions/runner/github-hosted"}},
        },
    }
    payload_bytes = json.dumps(statement).encode("utf-8")
    c_commit, c_ref = (commit if cert_commit is None else cert_commit), (ref if cert_ref is None else cert_ref)
    exts = {
        "1.3.6.1.4.1.57264.1.5": repository,
        "1.3.6.1.4.1.57264.1.8": "https://token.actions.githubusercontent.com",
        "1.3.6.1.4.1.57264.1.9": f"https://github.com/{repository}/{wf_path}@{ref}",
        "1.3.6.1.4.1.57264.1.10": c_commit,
        "1.3.6.1.4.1.57264.1.11": "github-hosted",
        "1.3.6.1.4.1.57264.1.12": f"https://github.com/{repository}",
        "1.3.6.1.4.1.57264.1.13": c_commit,
        "1.3.6.1.4.1.57264.1.14": c_ref,
    }
    if include_env_oid:
        exts["1.3.6.1.4.1.57264.1.23"] = environment
    if include_sub_oid:
        exts["1.3.6.1.4.1.57264.1.24"] = sub_override or f"repo:{repository}:environment:{environment}"
    cert_b64, sig_b64 = make_fulcio_cert_and_sign_dsse(exts, "application/vnd.in-toto+json", payload_bytes)
    return {
        "attestations": [{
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
        }]
    }


def build_registry_fixture(mod, version: str, *, registry: str = "https://registry.npmjs.org", dist_tag: str = "latest", **kw) -> dict[str, dict]:
    responses: dict[str, dict] = {}
    opt_deps = {plat: version for plat in mod.PLATFORM_PACKAGES}
    for pkg in mod.PACKAGES:
        sri, sha512_hex = sha512_sri_and_hex(f"tarball-{pkg}@{version}".encode())
        enc = pkg.replace("/", "%2F")
        att_url = f"{registry}/-/npm/v1/attestations/{enc}@{version}"
        meta = {
            "name": pkg,
            "version": version,
            "dist": {"integrity": sri, "tarball": f"{registry}/{pkg}/-/{pkg.split('/')[-1]}-{version}.tgz", "attestations": {"url": att_url}},
            **({"optionalDependencies": dict(opt_deps)} if pkg == "@bittensor/sdk" else {}),
        }
        responses[f"{registry}/{enc}"] = {"name": pkg, "dist-tags": {dist_tag: version}}
        responses[f"{registry}/{enc}/{version}"] = meta
        responses[att_url] = make_slsa_attestations(package=pkg, version=version, sha512_hex=sha512_hex, **kw)
    return responses


def install_test_napi_bin(sdk_dir: Path) -> None:
    """Use real @napi-rs/cli when node_modules exists (CI), else a tiny test-only shim."""
    real_nm = REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules"
    if (real_nm / ".bin" / "napi").is_file():
        (sdk_dir / "node_modules").symlink_to(real_nm)
        return
    bin_dir = sdk_dir / "node_modules" / ".bin"
    bin_dir.mkdir(parents=True)
    shim = bin_dir / "napi"
    shim.write_text(f"""#!/usr/bin/env node
const fs = require('node:fs'), path = require('node:path')
const catalog = JSON.parse(fs.readFileSync({json.dumps(str(SCRIPTS_DIR / "ts-targets.json"))}, 'utf8'))
const cwd = process.argv[process.argv.indexOf('--cwd') + 1]
const npmDir = process.argv[process.argv.indexOf('--npm-dir') + 1]
const root = JSON.parse(fs.readFileSync(path.join(cwd, 'package.json'), 'utf8'))
for (const t of catalog.targets) {{
  const d = path.join(npmDir, t.platformArchABI); fs.mkdirSync(d, {{ recursive: true }})
  const bin = `bittensor_sdk.${{t.platformArchABI}}.node`
  fs.writeFileSync(path.join(d, 'package.json'), JSON.stringify({{
    name: t.name, version: root.version, cpu: t.cpu, main: bin, files: [bin],
    description: root.description, license: root.license, engines: root.engines,
    repository: root.repository, publishConfig: {{ access: 'public' }}, os: t.os,
    ...(t.libc ? {{ libc: t.libc }} : {{}}),
  }}, null, 2) + '\\n')
  fs.writeFileSync(path.join(d, 'README.md'), `# ${{t.name}}\\n`)
}}
""")
    shim.chmod(shim.stat().st_mode | stat.S_IXUSR)


def make_fixture_sdk(root: Path, version: str) -> tuple[Path, Path, Path]:
    sdk_dir, native_dir = root / "sdk", root / "native"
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
        "dist/wasm/bittensor_core_wasm.js", "dist/wasm/bittensor_core_wasm_bg.js", "dist/wasm/bittensor_core_wasm_bg.wasm",
    ):
        (sdk_dir / rel).write_text(f"// fixture {rel}\n")
    (sdk_dir / "dist" / "wasm" / "package.json").write_text('{"type":"module"}\n')
    (sdk_dir / "bittensor_sdk.linux-x64-gnu.node").write_bytes(b"STRAY_NODE")
    # Emit real @napi-rs/cli@3.7.2 NAPI_RS_ENFORCE_VERSION_CHECK guard (M13).
    blocks = []
    for p in PLATFORMS:
        blocks.append(
            f"// @bittensor/sdk-{p}\n"
            f"if (bindingPackageVersion !== '{version}' && process.env.NAPI_RS_ENFORCE_VERSION_CHECK && process.env.NAPI_RS_ENFORCE_VERSION_CHECK !== '0') {{\n"
            f"  throw new Error(`Native binding package version mismatch, expected {version} but got ${{bindingPackageVersion}}.`)\n"
            f"}}\n"
        )
    (native_dir / "native.cjs").write_text("\n".join(blocks))
    (native_dir / "native.generated.d.ts").write_text("export function bindingVersion(): string\n")
    for plat in PLATFORMS:
        (native_dir / f"bittensor_sdk.{plat}.node").write_bytes(f"BIN-{plat}".encode())
    install_test_napi_bin(sdk_dir)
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
    def test_check_ts_release_cryptography_gh_superseded_and_errors(self) -> None:
        mod = load_check_ts_release()
        present = build_registry_fixture(mod, TEST_VERSION)

        # Complete release + verify_bundle invoked for all 5 packages (M3, M4).
        tarball_bytes = {
            f"https://registry.npmjs.org/{pkg}/-/{pkg.split('/')[-1]}-{TEST_VERSION}.tgz": f"tarball-{pkg}@{TEST_VERSION}".encode()
            for pkg in mod.PACKAGES
        }
        bundle_calls = []
        verified = mod.check_release(
            version=TEST_VERSION, expected_commit=(TEST_COMMIT, "c" * 40), expected_tag="latest",
            get_json=present.get,
            get_bytes=tarball_bytes.get,
            verify_bundle=lambda *a, **kw: (bundle_calls.append(kw["workflow_path"]), True)[1],
        )
        self.assertEqual((len(verified), len(bundle_calls)), (5, 5))

        # Tampered DSSE payload fails cryptographic ECDSA verification.
        tampered = json.loads(json.dumps(present))
        att_key = f"https://registry.npmjs.org/-/npm/v1/attestations/@bittensor%2Fsdk@{TEST_VERSION}"
        env = tampered[att_key]["attestations"][0]["bundle"]["dsseEnvelope"]
        st = json.loads(base64.b64decode(env["payload"]))
        st["predicate"]["buildDefinition"]["internalParameters"]["github"]["event_name"] = "workflow_dispatch"
        env["payload"] = base64.b64encode(json.dumps(st).encode()).decode("ascii")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, get_json=tampered.get)

        # Policy failures (env, repo, workflow, ref, commit, cert commit/ref, untrusted internal env, disagreeing .23/.24).
        for kw in (
            {"environment": "testnet"}, {"repository": "EvilOrg/subtensor"}, {"workflow": "pr-check.yml"},
            {"ref": "refs/heads/feature"}, {"commit": "b" * 40}, {"cert_commit": "b" * 40}, {"cert_ref": "refs/heads/other"},
            {"include_env_oid": False, "include_sub_oid": False, "internal_env": "mainnet"},
            {"sub_override": "repo:RaoFoundation/subtensor:environment:testnet"},
        ):
            bad = build_registry_fixture(mod, TEST_VERSION, **kw)
            with self.assertRaises(mod.IncompleteRelease, msg=f"expected fail for {kw}"):
                mod.check_release(version=TEST_VERSION, expected_commit=TEST_COMMIT, get_json=bad.get)

        # Immutable subject format accepted when .23 matches.
        immut = build_registry_fixture(mod, TEST_VERSION, sub_override="repo_id:12345:environment:mainnet")
        self.assertEqual(len(mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=immut.get)), 5)

        # M6: verified complete newer stable 2.5.0 supersedes 2.4.7; incomplete 2.5.0 does not.
        newer = build_registry_fixture(mod, "2.5.0")
        self.assertEqual(
            len(mod.check_release(version=TEST_VERSION, expected_tag="latest", allow_superseded=True, get_json=newer.get)),
            5,
        )
        newer_incomplete = dict(newer)
        newer_incomplete.pop("https://registry.npmjs.org/@bittensor%2Fsdk-darwin-x64/2.5.0")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", allow_superseded=True, get_json=newer_incomplete.get)

        # M5: any_package_exists detects partial stable publication.
        partial = {f"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu/{TEST_VERSION}": {"name": "@bittensor/sdk-linux-x64-gnu"}}
        self.assertEqual(len(mod.any_package_exists(version=TEST_VERSION, get_json=partial.get)), 1)
        self.assertEqual(mod.any_package_exists(version=TEST_VERSION, get_json=lambda _u: None), [])

        # M3: verify_bundle_with_gh fails closed on missing gh, timeout, and TUF/network error (RegistryError exit 2),
        # and returns False on policy failure (exit 1).
        with tempfile.NamedTemporaryFile(suffix=".tgz") as tf:
            b_kw = dict(repository="RaoFoundation/subtensor", workflow_path=".github/workflows/release-train.yml", expected_ref="refs/heads/main", expected_commits=None)
            with mock.patch.object(mod.shutil, "which", return_value=None):
                with self.assertRaises(mod.RegistryError):
                    mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
            with mock.patch.object(mod.shutil, "which", return_value="/usr/bin/gh"):
                with mock.patch.object(mod.subprocess, "run", side_effect=subprocess.TimeoutExpired("gh", 30)):
                    with self.assertRaises(mod.RegistryError):
                        mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr="failed to fetch TUF trusted root")):
                    with self.assertRaises(mod.RegistryError):
                        mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr="verification failed: certificate mismatch")):
                    self.assertFalse(mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw))

        # L7/M6/L1: malformed JSON -> RegistryError, remote http:// -> ValueError, 302 redirect -> RegistryError.
        for bad_mut in (
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"].__setitem__("dist", "bad"),
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk"].__setitem__("dist-tags", ["bad"]),
            lambda d: d[att_key].__setitem__("attestations", "bad"),
        ):
            copy = json.loads(json.dumps(present))
            bad_mut(copy)
            with self.assertRaises(mod.RegistryError):
                mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=copy.get)
        with self.assertRaises(ValueError):
            mod.check_release(version=TEST_VERSION, registry="http://registry.npmjs.org", get_json=present.get)
        with mock.patch.object(mod._OPENER, "open", side_effect=http.client.RemoteDisconnected("closed")):
            with self.assertRaises(mod.RegistryError):
                mod.fetch_json("https://registry.npmjs.org/@bittensor%2Fsdk/2.4.7")
        redir = _MockRegistryServer(lambda _p: (302, {"Location": "https://evil.example/"}, b""))
        self.addCleanup(redir.close)
        with self.assertRaises(mod.RegistryError):
            mod.fetch_json(f"{redir.origin}/@bittensor%2Fsdk/{TEST_VERSION}")

    def test_verify_ts_native_and_workflow_job_name_parity(self) -> None:
        # H1 + M10: realistic otool -D / otool -L with Cargo deps path; reject @rpath/@loader_path/external dylibs.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            mock_bin = root / "bin"
            mock_bin.mkdir()
            (root / "ts-native-out").mkdir()
            rel_addon = "ts-native-out/bittensor_sdk.darwin-arm64.js"
            (root / rel_addon).write_text("module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => true }\n")
            cargo_id = "/Users/runner/work/subtensor/target/aarch64-apple-darwin/release/deps/libbittensor_ts_native.dylib"
            for name, body in {
                "file": '#!/bin/sh\necho "$1: Mach-O 64-bit dynamically linked shared library arm64"\n',
                "lipo": '#!/bin/sh\n[ "$1" = "-archs" ] && echo "arm64" || echo "Non-fat file: $2 is architecture: arm64"\n',
                "otool": f'#!/bin/sh\nif [ "$1" = "-D" ]; then printf "%s:\\n{cargo_id}\\n" "$2"; elif [ "$1" = "-L" ]; then printf "%s:\\n\\t{cargo_id} (compatibility)\\n\\t/usr/lib/libSystem.B.dylib (compatibility)\\n\\t${{MOCK_EXTRA_DYLIB:-/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation}} (compatibility)\\n" "$2"; else printf "cmd LC_BUILD_VERSION\\n  minos 11.0\\n"; fi\n',
                "nm": '#!/bin/sh\necho "0000000000001000 T _napi_register_module_v1"\n',
                "ldd": '#!/bin/sh\necho "libc.so.6 => /lib64/libc.so.6"\n',
                "readelf": '#!/bin/sh\nprintf " 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\\n 0x0000000000000001 (NEEDED) Shared library: [libstdc++.so.6]\\n"\n',
                "objdump": '#!/bin/sh\nprintf "00000000 DF *UND* 0 GLIBC_2.17 memcpy\\n00000000 DF *UND* 0 ${MOCK_CXX_SYM:-GLIBCXX_3.4.19} _Zfoo\\n"\n',
            }.items():
                p = mock_bin / name; p.write_text(body); p.chmod(p.stat().st_mode | stat.S_IXUSR)
            env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}")
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_addon, "arm64", "11.0", "true"], cwd=root, env=env, check=True, capture_output=True)
            for bad_lib in ("@rpath/libfoo.dylib", "@loader_path/libfoo.dylib", "/tmp/evil.dylib"):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_addon, "arm64", "11.0", "false"], cwd=root, env=dict(env, MOCK_EXTRA_DYLIB=bad_lib), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0, f"{bad_lib} must be rejected")
                self.assertIn("outside macOS system allowlist", res.stdout + res.stderr)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_addon, "2.17", "3.4.19", "1.3.7"], cwd=root, env=env, check=True, capture_output=True)
            for sym, needle in (("GLIBCXX_3.4.30", "exceeding floor"), ("GLIBC_PRIVATE", "GLIBC_PRIVATE")):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_addon, "2.17", "3.4.19", "1.3.7"], cwd=root, env=dict(env, MOCK_CXX_SYM=sym), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0)
                self.assertIn(needle, res.stdout + res.stderr)

        # M1: verify every job name referenced by release-train.yml build_check and wait-ts-publish-turn.sh exists!
        wf_dir = REPO_ROOT / ".github" / "workflows"
        rt_jobs = yaml.safe_load((wf_dir / "release-train.yml").read_text())["jobs"]
        native_jobs = yaml.safe_load((wf_dir / "build-ts-native.yml").read_text())["jobs"]
        all_names = {j.get("name", "") for j in (*rt_jobs.values(), *native_jobs.values())}
        build_check_run = next(s["run"] for s in rt_jobs["publish-ts-on-enactment"]["steps"] if s.get("id") == "build_check")
        m = re.search(r'test\("\^\(([^)]+)\)"\)', build_check_run)
        self.assertIsNotNone(m)
        for prefix in m.group(1).split("|"):
            self.assertTrue(any(n.startswith(prefix) for n in all_names), f"build_check prefix {prefix!r} matches no job")

        # H2: test wait-ts-publish-turn.sh ignores waiting train runs and waits for active publisher / lower run_id.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            mock_bin = root / "bin"
            mock_bin.mkdir()
            (mock_bin / "gh").write_text("""#!/usr/bin/env bash
case "${!#}" in
  *release-train.yml/runs*) echo '{"workflow_runs":[{"id":50,"head_branch":"main"}]}' ;;
  *actions/runs/50/jobs*) echo '[{"jobs":[{"name":"Publish stable TypeScript once mainnet runs this upgrade","status":"in_progress","steps":[{"name":"Wait until mainnet runs this runtime","conclusion":null}]}]}]' ;;
  *) echo '{"workflow_runs":[]}' ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="99", TS_PUBLISH_TURN_TIMEOUT_SECONDS="2", TS_PUBLISH_TURN_POLL_SECONDS="1")
            subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=env, check=True, capture_output=True)

    def test_package_json_guards_and_unknown_triple_rejection(self) -> None:
        sdk_root = REPO_ROOT / "sdk" / "bittensor-ts"
        pkg = json.loads((sdk_root / "package.json").read_text())
        guard = str(sdk_root / "scripts" / "check-publish-layout.cjs")
        for script_name in ("prepublishOnly", "prepack"):
            cmd = pkg["scripts"][script_name].split(" && ")[0]
            direct = subprocess.run(["bash", "-c", cmd], cwd=sdk_root, capture_output=True, text=True)
            self.assertNotEqual(direct.returncode, 0)
            self.assertIn("prepare-ts-dist.cjs", direct.stderr)
        with tempfile.TemporaryDirectory() as tmp:
            staged = dict(pkg)
            staged["optionalDependencies"] = {f"@bittensor/sdk-{p}": pkg["version"] for p in PLATFORMS}
            (Path(tmp) / "package.json").write_text(json.dumps(staged))
            subprocess.run(["node", guard], cwd=tmp, check=True)
            # L3: unknown triple must fail closed (never silently filtered out).
            staged["napi"] = dict(pkg["napi"], targets=[*pkg["napi"]["targets"], "x86_64-pc-windows-msvc"])
            (Path(tmp) / "package.json").write_text(json.dumps(staged))
            bad = subprocess.run(["node", guard], cwd=tmp, capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("Unknown napi target triple", bad.stderr)

    def test_prepare_relabel_real_npm_and_publish_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            stable_dist, rc_dist = root / "stable-dist", root / "rc-dist"
            stable_dist.mkdir()
            (stable_dist / "stale-0.0.1.tgz").write_bytes(b"stale")

            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"),
                    "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir),
                    "--out-dir", str(stable_dist), "--license", str(license_path),
                    "--source-commit", TEST_COMMIT,
                ],
                check=True,
            )
            self.assertFalse((stable_dist / "stale-0.0.1.tgz").exists())
            manifest_bytes = (stable_dist / "manifest.json").read_bytes()
            manifest_sha256 = hashlib.sha256(manifest_bytes).hexdigest()
            manifest = json.loads(manifest_bytes)
            # M13: staged main tarball must enforce version checks unconditionally (no NAPI_RS_ENFORCE_VERSION_CHECK).
            with tarfile.open(stable_dist / manifest["packages"][-1]["filename"], "r:gz") as tf:
                loader_src = tf.extractfile("package/native.cjs").read().decode()
            self.assertNotIn("NAPI_RS_ENFORCE_VERSION_CHECK", loader_src)
            self.assertIn(f"if (bindingPackageVersion !== '{TEST_VERSION}')", loader_src)

            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"),
                    "--in-dir", str(stable_dist), "--out-dir", str(rc_dist),
                    "--version", f"{TEST_VERSION}-rc.42", "--expected-manifest-sha256", manifest_sha256,
                ],
                check=True,
            )
            rc_manifest_sha256 = hashlib.sha256((rc_dist / "manifest.json").read_bytes()).hexdigest()

            # Negative tarball & symlink checks (M1, M2, L5, L7, L11).
            expected_err = {
                "shadow-root": "outside package/",
                "symlink-member": "non-regular tar entry",
                "inner-npmrc": "Refusing .npmrc",
                "bad-publish-config": 'publishConfig must strictly be {"access":"public"}',
                "symlink-tarball": "non-regular tarball file",
            }
            for case, needle in expected_err.items():
                bad_dir = root / f"bad-{case}"
                shutil.copytree(stable_dist, bad_dir)
                bm = json.loads((bad_dir / "manifest.json").read_text())
                target_tgz = bad_dir / bm["packages"][0]["filename"]
                if case == "symlink-tarball":
                    real_copy = root / "real-target.tgz"
                    shutil.copy2(target_tgz, real_copy)
                    target_tgz.unlink()
                    target_tgz.symlink_to(real_copy)
                elif case == "bad-publish-config":
                    with tarfile.open(target_tgz, "r:gz") as rf:
                        members = [(m, rf.extractfile(m).read() if m.isfile() else None) for m in rf.getmembers()]
                    with tarfile.open(target_tgz, "w:gz") as wf:
                        for m, data in members:
                            if m.name == "package/package.json":
                                p = json.loads(data); p["publishConfig"]["tag"] = "hijack"; data = json.dumps(p).encode(); m.size = len(data)
                            wf.addfile(m, io.BytesIO(data) if data is not None else None)
                else:
                    with tarfile.open(target_tgz, "w:gz") as tf:
                        if case == "shadow-root":
                            for name, body in (("package/package.json", b"{}"), ("a/package.json", b"{}")):
                                info = tarfile.TarInfo(name=name); info.size = len(body); tf.addfile(info, io.BytesIO(body))
                        elif case == "symlink-member":
                            info = tarfile.TarInfo(name="package/link"); info.type = tarfile.SYMTYPE; info.linkname = "/etc/passwd"; tf.addfile(info)
                        elif case == "inner-npmrc":
                            info = tarfile.TarInfo(name="package/.NPMRC"); info.size = 4; tf.addfile(info, io.BytesIO(b"x=1\n"))
                if case != "symlink-tarball":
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

            # L11: Python rejects empty packages array in manifest.
            mod = load_check_ts_release()
            empty_m = root / "empty-manifest.json"
            empty_m.write_text(json.dumps({"schema": 1, "version": TEST_VERSION, "packages": []}))
            with self.assertRaises(ValueError):
                mod.preflight_manifest(manifest_path=empty_m, version=TEST_VERSION, tag="latest", get_json=lambda _u: None)

            # Live local HTTP registry for real npm + conflict/lag/downgrade tests.
            sris = {e["name"]: sha512_sri_and_hex((stable_dist / e["filename"]).read_bytes()) for e in manifest["packages"]}
            state = {
                "dist_tags": {}, "published": {}, "attestations": {},
                "race_polls": 0, "race_mismatch": False,
            }

            def reg_handler(req_path: str):
                if req_path.startswith("/-/npm/v1/attestations/"):
                    doc = state["attestations"].get(req_path)
                    return (200, {"Content-Type": "application/json"}, json.dumps(doc).encode()) if doc else (404, {}, b"{}")
                parts = req_path.lstrip("/").split("/")
                pkg = parts[0].replace("%2F", "/").replace("%2f", "/")
                if len(parts) == 1:
                    if pkg == "@bittensor/sdk-darwin-arm64" and (root / "race-triggered").exists():
                        # M2: lag dist-tags behind on poll 1 & 2, catch up on poll 3!
                        tag_ver = "2.4.6" if state["race_polls"] < 2 else TEST_VERSION
                        return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "dist-tags": {"latest": tag_ver}}).encode())
                    if pkg in state["dist_tags"]:
                        return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "dist-tags": state["dist_tags"][pkg]}).encode())
                    return (404, {}, b"{}")
                ver = parts[1]
                if pkg == "@bittensor/sdk-darwin-arm64" and (root / "race-triggered").exists():
                    state["race_polls"] += 1
                    sri = "sha512-" + "X" * 86 + "==" if state["race_mismatch"] else sris[pkg][0]
                    att_path = f"/-/npm/v1/attestations/@bittensor%2Fsdk-darwin-arm64@{ver}"
                    # M2: poll 1 omits dist.attestations completely (propagation lag); poll 2+ includes it!
                    dist_obj = {"integrity": sri, "tarball": f"{reg.origin}/{pkg}/-/x.tgz"}
                    if state["race_polls"] >= 2 or state["race_mismatch"]:
                        dist_obj["attestations"] = {"url": f"{reg.origin}{att_path}"}
                    return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "version": ver, "dist": dist_obj}).encode())
                meta = state["published"].get((pkg, ver))
                return (200, {"Content-Type": "application/json"}, json.dumps(meta).encode()) if meta else (404, {}, b"{}")

            reg = _MockRegistryServer(reg_handler)
            self.addCleanup(reg.close)
            for pkg in ("@bittensor/sdk-linux-x64-gnu", "@bittensor/sdk-darwin-arm64", "@bittensor/sdk"):
                state["attestations"][f"/-/npm/v1/attestations/{pkg.replace('/', '%2F')}@{TEST_VERSION}"] = make_slsa_attestations(
                    package=pkg, version=TEST_VERSION, sha512_hex=sris[pkg][1], environment="mainnet", commit=TEST_COMMIT
                )

            # C1 + M1 REAL npm smoke test with poisoned cwd .npmrc and env vars!
            poison_cwd = root / "poison-cwd"
            poison_cwd.mkdir()
            (poison_cwd / ".npmrc").write_text("@bittensor:registry=https://evil.example/\nregistry=https://evil.example/\n")
            real_npm_env = dict(os.environ, NPM_TOKEN="leak", NODE_AUTH_TOKEN="leak", npm_config_registry="https://evil.example", NPM_ID_TOKEN="leak", SIGSTORE_ID_TOKEN="leak")
            subprocess.run(
                [
                    "node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                    "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION,
                    "--expected-manifest-sha256", manifest_sha256, "--expected-source-commit", TEST_COMMIT,
                    "--expected-commit", TEST_COMMIT, "--registry", reg.origin, "--dry-run", "--allow-old-npm",
                ],
                cwd=poison_cwd, env=real_npm_env, check=True,
            )

            log_file = root / "npm-calls.log"
            mock_npm = root / "mock-npm"
            mock_npm.write_text(f"""#!/usr/bin/env bash
set -euo pipefail
[ "$NPM_CONFIG_USERCONFIG" != "$NPM_CONFIG_GLOBALCONFIG" ] && [ -f "$NPM_CONFIG_USERCONFIG" ] && [ -f "$NPM_CONFIG_GLOBALCONFIG" ] && [ ! -f ".npmrc" ]
if [ "$1" = "--version" ]; then echo "${{MOCK_NPM_VERSION:-11.5.1}}"; exit 0; fi
echo "$*" >> "{log_file}"
if [ "$1" = "publish" ] && [[ "$2" == *"darwin-arm64"* ]] && [ "${{MOCK_RACE_CONFLICT:-false}}" = "true" ]; then
  touch "{root}/race-triggered"; echo "npm error code EPUBLISHCONFLICT" >&2; exit 1
fi
""")
            mock_npm.chmod(0o755)
            base_cmd = [
                "node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION,
                "--expected-manifest-sha256", manifest_sha256, "--expected-source-commit", TEST_COMMIT,
                "--expected-commit", TEST_COMMIT, "--registry", reg.origin, "--npm-bin", str(mock_npm),
                "--conflict-retry-ms", "10",
            ]

            # M6/M7/M12/M11: preflight fails atomically (zero uploads) on pkg 5 conflict, deprecation, latest/next downgrade.
            log_file.write_text("")
            state["dist_tags"]["@bittensor/sdk"] = {"latest": "2.5.0"}
            self.assertNotEqual(subprocess.run(base_cmd, capture_output=True).returncode, 0)
            self.assertEqual(log_file.read_text(), "")
            state["dist_tags"]["@bittensor/sdk"] = {"placeholder": "0.0.0-placeholder.0", "next": f"{TEST_VERSION}-rc.50"}
            res_rc = subprocess.run(
                ["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(rc_dist), "--expected-version", f"{TEST_VERSION}-rc.42", "--expected-manifest-sha256", rc_manifest_sha256, "--tag", "next", "--registry", reg.origin, "--npm-bin", str(mock_npm)],
                capture_output=True, text=True,
            )
            self.assertNotEqual(res_rc.returncode, 0); self.assertIn("backward", res_rc.stderr)
            state["dist_tags"].clear()

            # M2: EPUBLISHCONFLICT recovers across BOTH missing dist.attestations (poll 1) AND lagging dist-tag (poll 2 -> poll 3)!
            state["dist_tags"]["@bittensor/sdk-linux-x64-gnu"] = {"latest": TEST_VERSION}
            state["published"][("@bittensor/sdk-linux-x64-gnu", TEST_VERSION)] = {
                "name": "@bittensor/sdk-linux-x64-gnu", "version": TEST_VERSION,
                "dist": {"integrity": sris["@bittensor/sdk-linux-x64-gnu"][0], "tarball": f"{reg.origin}/@bittensor/sdk-linux-x64-gnu/-/x.tgz", "attestations": {"url": f"{reg.origin}/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}"}},
            }
            log_file.write_text("")
            subprocess.run(base_cmd, cwd=poison_cwd, env=dict(real_npm_env, MOCK_RACE_CONFLICT="true"), check=True)
            self.assertGreaterEqual(state["race_polls"], 3, "M2: expected backoff across missing attestations + lagging dist-tag")
            self.assertEqual(len([c for c in log_file.read_text().splitlines() if c.startswith("publish ")]), 4)

            # L8: clean reset before negative conflict test; assert race actually triggered AND failed on dist.integrity mismatch!
            (root / "race-triggered").unlink(missing_ok=True)
            state["race_polls"] = 0
            state["race_mismatch"] = True
            bad_race = subprocess.run(base_cmd, env=dict(os.environ, MOCK_RACE_CONFLICT="true"), capture_output=True, text=True)
            self.assertNotEqual(bad_race.returncode, 0)
            self.assertGreaterEqual(state["race_polls"], 1, "L8: race handler must actually trigger")
            self.assertIn("dist.integrity mismatch", bad_race.stderr)

    def test_smoke_registry_automatic_optional_dependency(self) -> None:
        node_major = int(subprocess.check_output(["node", "-p", "process.versions.node.split('.')[0]"], text=True).strip())
        if node_major < 22:
            self.skipTest(f"Node >= 22 required for engines.node optionalDependencies check (found Node {node_major})")
        abi_map = {
            ("darwin", "arm64"): "darwin-arm64", ("darwin", "aarch64"): "darwin-arm64", ("darwin", "x86_64"): "darwin-x64",
            ("linux", "x86_64"): "linux-x64-gnu", ("linux", "aarch64"): "linux-arm64-gnu", ("linux", "arm64"): "linux-arm64-gnu",
        }
        host_abi = abi_map.get((platform.system().lower(), platform.machine().lower()))
        if host_abi is None:
            self.skipTest("Unsupported host platform")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            dist = root / "dist"
            subprocess.run(
                ["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(dist), "--license", str(license_path)],
                check=True,
            )
            subprocess.run(
                ["node", str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"), "--dist-dir", str(dist), "--platform-abi", host_abi, "--only-registry-test", "--stub-external-deps"],
                check=True,
            )


if __name__ == "__main__":
    unittest.main()
