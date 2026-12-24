#!/usr/bin/env python3
"""Unit tests for the TypeScript SDK npm release scripts and workflows."""

from __future__ import annotations

import base64, datetime, hashlib, http.client, http.server, importlib.util, io, json, os, platform, re, shutil, stat, subprocess, sys, tarfile, tempfile, threading, unittest, zipfile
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
    d = hashlib.sha512(data).digest()
    return "sha512-" + base64.b64encode(d).decode("ascii"), d.hex()


def der_utf8(text: str) -> bytes:
    raw = text.encode("utf-8")
    assert len(raw) < 128
    return bytes([0x0C, len(raw)]) + raw


def make_env_cert_b64(extensions: dict[str, bytes]) -> str:
    key = ec.generate_private_key(ec.SECP256R1())
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "fulcio-test")])
    b = (
        x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(minutes=5))
        .not_valid_after(now + datetime.timedelta(hours=1))
    )
    for oid, raw in extensions.items():
        b = b.add_extension(x509.UnrecognizedExtension(ObjectIdentifier(oid), raw), critical=False)
    return base64.b64encode(b.sign(key, hashes.SHA256()).public_bytes(serialization.Encoding.DER)).decode("ascii")


def make_slsa_attestations(
    *, package: str, version: str, sha512_hex: str, repository: str = "RaoFoundation/subtensor",
    workflow: str = "release-train.yml", environment: str = "mainnet", ref: str = "refs/heads/main",
    commit: str = TEST_COMMIT, include_env_oid: bool = True, include_sub_oid: bool = True,
    sub_override: str | None = None, extra_exts: dict[str, bytes] | None = None,
    raw_env_override: bytes | None = None, duplicate_count: int = 1,
) -> dict:
    exts: dict[str, bytes] = dict(extra_exts or {})
    if include_env_oid:
        exts["1.3.6.1.4.1.57264.1.23"] = raw_env_override if raw_env_override is not None else der_utf8(environment)
    if include_sub_oid:
        exts["1.3.6.1.4.1.57264.1.24"] = der_utf8(sub_override or f"repo:{repository}:environment:{environment}")
    purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    gh_json = [{
        "verificationResult": {
            "signature": {"certificate": {
                "issuer": "https://token.actions.githubusercontent.com", "runnerEnvironment": "github-hosted",
                "sourceRepositoryURI": f"https://github.com/{repository}", "sourceRepositoryRef": ref,
                "sourceRepositoryDigest": commit, "githubWorkflowRepository": repository,
                "buildSignerURI": f"https://github.com/{repository}/.github/workflows/{workflow}@{ref}",
                "buildSignerDigest": commit,
            }},
            "statement": {
                "_type": "https://in-toto.io/Statement/v1", "predicateType": "https://slsa.dev/provenance/v1",
                "subject": [{"name": purl, "digest": {"sha512": sha512_hex}}],
            },
        },
    }]
    bundle = {
        "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
        "verificationMaterial": {"certificate": {"rawBytes": make_env_cert_b64(exts)}},
        "_testGhResult": gh_json,
    }
    return {"attestations": [{"predicateType": "https://slsa.dev/provenance/v1", "bundle": bundle} for _ in range(duplicate_count)]}


def build_registry_fixture(
    mod, version: str, *, registry: str = "https://registry.npmjs.org", dist_tag: str = "latest",
    platform_packages: tuple[str, ...] | None = None, **kw,
) -> tuple[dict[str, dict], dict[str, bytes]]:
    plats = platform_packages if platform_packages is not None else mod.PLATFORM_PACKAGES
    responses, tarballs, opt_deps = {}, {}, {plat: version for plat in plats}
    for pkg in (*plats, "@bittensor/sdk"):
        raw = f"tarball-{pkg}@{version}".encode()
        sri, sha512_hex = sha512_sri_and_hex(raw)
        enc = pkg.replace("/", "%2F")
        att_url = f"{registry}/-/npm/v1/attestations/{enc}@{version}"
        tgz_url = f"{registry}/{pkg}/-/{pkg.split('/')[-1]}-{version}.tgz"
        tarballs[tgz_url] = raw
        responses[f"{registry}/{enc}"] = {"name": pkg, "dist-tags": {dist_tag: version}}
        responses[f"{registry}/{enc}/{version}"] = {
            "name": pkg, "version": version,
            "dist": {"integrity": sri, "tarball": tgz_url, "attestations": {"url": att_url}},
            **({"optionalDependencies": dict(opt_deps)} if pkg == "@bittensor/sdk" else {}),
        }
        responses[att_url] = make_slsa_attestations(package=pkg, version=version, sha512_hex=sha512_hex, **kw)
    return responses, tarballs


def install_test_napi_bin(sdk_dir: Path) -> None:
    real_nm = REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules"
    if (real_nm / ".bin" / "napi").is_file():
        (sdk_dir / "node_modules").symlink_to(real_nm); return
    bin_dir = sdk_dir / "node_modules" / ".bin"; bin_dir.mkdir(parents=True)
    shim = bin_dir / "napi"
    shim.write_text(f"""#!/usr/bin/env node
const fs = require('node:fs'), path = require('node:path')
const catalog = JSON.parse(fs.readFileSync({json.dumps(str(SCRIPTS_DIR / "ts-targets.json"))}, 'utf8'))
const cwd = process.argv[process.argv.indexOf('--cwd') + 1], npmDir = process.argv[process.argv.indexOf('--npm-dir') + 1]
const root = JSON.parse(fs.readFileSync(path.join(cwd, 'package.json'), 'utf8'))
for (const t of catalog.targets) {{
  const d = path.join(npmDir, t.platformArchABI), bin = `bittensor_sdk.${{t.platformArchABI}}.node`; fs.mkdirSync(d, {{ recursive: true }})
  fs.writeFileSync(path.join(d, 'package.json'), JSON.stringify({{ name: t.name, version: root.version, cpu: t.cpu, main: bin, files: [bin], description: root.description, license: root.license, engines: root.engines, repository: root.repository, publishConfig: {{ access: 'public' }}, os: t.os, ...(t.libc ? {{ libc: t.libc }} : {{}}) }}, null, 2) + '\\n')
  fs.writeFileSync(path.join(d, 'README.md'), `# ${{t.name}}\\n`)
}}
""")
    shim.chmod(shim.stat().st_mode | stat.S_IXUSR)


def make_napi_cli_loader(version: str) -> str:
    """Exact @napi-rs/cli@3.7.2 loader error-chaining template (cli.js:658-900) for H1/M9 testing."""
    cases = [f"""
  try {{ return require('./bittensor_sdk.{p}.node') }} catch (e) {{ loadErrors.push(e) }}
  try {{
    const binding = require('@bittensor/sdk-{p}')
    const bindingPackageVersion = require('@bittensor/sdk-{p}/package.json').version
    if (bindingPackageVersion !== '{version}' && process.env.NAPI_RS_ENFORCE_VERSION_CHECK && process.env.NAPI_RS_ENFORCE_VERSION_CHECK !== '0') {{
      throw new Error(`Native binding package version mismatch, expected {version} but got ${{bindingPackageVersion}}. You can reinstall dependencies to fix this issue.`)
    }}
    return binding
  }} catch (e) {{ loadErrors.push(e) }}""" for p in PLATFORMS]
    return f"""const loadErrors = []
function requireNative() {{{''.join(cases)}
  return null
}}
const nativeBinding = requireNative()
if (!nativeBinding) {{
  if (loadErrors.length > 0) {{
    const error = new Error('Cannot find native binding. npm has a bug related to optional dependencies.')
    error.cause = loadErrors.reduce((err, cur) => {{ cur.cause = err; return cur }})
    throw error
  }}
  throw new Error('Failed to load native binding')
}}
module.exports = nativeBinding
"""


def make_fixture_sdk(root: Path, version: str) -> tuple[Path, Path, Path]:
    sdk_dir, native_dir = root / "sdk", root / "native"
    (sdk_dir / "dist" / "wasm").mkdir(parents=True); native_dir.mkdir(parents=True)
    pkg = json.loads((REPO_ROOT / "sdk" / "bittensor-ts" / "package.json").read_text())
    pkg["version"] = version
    (sdk_dir / "package.json").write_text(json.dumps(pkg, indent=2) + "\n")
    for name in ("README.md", "SHARED_POLICY.md"):
        (sdk_dir / name).write_bytes((REPO_ROOT / "sdk" / "bittensor-ts" / name).read_bytes())
    license_path = root / "LICENSE"; license_path.write_bytes((REPO_ROOT / "LICENSE").read_bytes())
    for rel in ("dist/index.js", "dist/index.mjs", "dist/index.d.ts", "dist/index.js.map", "dist/browser.mjs", "dist/browser.d.ts", "dist/extension-dapp.js", "dist/wasm/bittensor_core_wasm.js", "dist/wasm/bittensor_core_wasm_bg.js", "dist/wasm/bittensor_core_wasm_bg.wasm"):
        extra = f"//# sourceMappingURL={Path(rel).name}.map\n" if rel.endswith((".js", ".d.ts")) else ""
        (sdk_dir / rel).write_text(f"// fixture {rel}\n{extra}")
    (sdk_dir / "dist" / "wasm" / "package.json").write_text('{"type":"module"}\n')
    (sdk_dir / "bittensor_sdk.linux-x64-gnu.node").write_bytes(b"STRAY_NODE")
    (native_dir / "native.cjs").write_text(make_napi_cli_loader(version))
    (native_dir / "native.generated.d.ts").write_text("export function bindingVersion(): string\n")
    for plat in PLATFORMS:
        (native_dir / f"bittensor_sdk.{plat}.node").write_bytes(f"BIN-{plat}".encode())
    install_test_napi_bin(sdk_dir)
    return sdk_dir, native_dir, license_path


def write_mock_gh_verify(bin_dir: Path) -> None:
    gh_bin = bin_dir / "gh"
    gh_bin.write_text(f"""#!{sys.executable}
import hashlib, json, sys
from pathlib import Path
args = sys.argv[1:]
if args[:2] == ["attestation", "verify"]:
    res = json.loads(Path(args[args.index("--bundle") + 1]).read_text()).get("_testGhResult")
    if not res: sys.exit("verification failed: missing bundle result")
    if hashlib.sha512(Path(args[2]).read_bytes()).hexdigest() != res[0]["verificationResult"]["statement"]["subject"][0]["digest"]["sha512"]:
        sys.exit("verification failed: digest mismatch")
    print(json.dumps(res)); sys.exit(0)
sys.exit("unexpected gh args: " + str(args))
""")
    gh_bin.chmod(0o755)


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
        self.server.shutdown(); self.server.server_close()


class TsReleaseScriptsTest(unittest.TestCase):
    def test_check_ts_release_gh_authority_superseded_and_errors(self) -> None:
        mod = load_check_ts_release()
        present, tarballs = build_registry_fixture(mod, TEST_VERSION, duplicate_count=2)

        def mock_verify(tarball_path, bundle, **_kw):
            res = bundle.get("_testGhResult")
            if not res:
                return None
            return res if hashlib.sha512(tarball_path.read_bytes()).hexdigest() == res[0]["verificationResult"]["statement"]["subject"][0]["digest"]["sha512"] else None

        dl_counts: dict[str, int] = {}
        def counting_bytes(url: str) -> bytes | None:
            dl_counts[url] = dl_counts.get(url, 0) + 1
            return tarballs.get(url)

        # Complete release + L5 single cached tarball download across multiple attestations.
        self.assertEqual(len(mod.check_release(version=TEST_VERSION, expected_commit=(TEST_COMMIT, "c" * 40), expected_tag="latest", get_json=present.get, get_bytes=counting_bytes, verify_bundle=mock_verify)), 5)
        self.assertTrue(all(c == 1 for c in dl_counts.values()))

        # L5: Pass 1 missing package fails with zero tarball downloads.
        dl_counts.clear()
        incomplete = {k: v for k, v in present.items() if k != f"https://registry.npmjs.org/@bittensor%2Fsdk-darwin-x64/{TEST_VERSION}"}
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=incomplete.get, get_bytes=counting_bytes, verify_bundle=mock_verify)
        self.assertEqual(dl_counts, {})

        # Policy & L3 canonical DER rejections.
        for kw in (
            {"environment": "testnet"}, {"repository": "EvilOrg/subtensor"}, {"workflow": "pr-check.yml"},
            {"ref": "refs/heads/feature"}, {"commit": "b" * 40}, {"include_env_oid": False, "include_sub_oid": False},
            {"sub_override": "repo:RaoFoundation/subtensor:environment:testnet"}, {"raw_env_override": b"\x0c\x81\x07mainnet"},
        ):
            bad, bad_tgz = build_registry_fixture(mod, TEST_VERSION, **kw)
            with self.assertRaises(mod.IncompleteRelease, msg=f"expected fail for {kw}"):
                mod.check_release(version=TEST_VERSION, expected_commit=TEST_COMMIT, get_json=bad.get, get_bytes=bad_tgz.get, verify_bundle=mock_verify)

        # L3: unknown extra Fulcio extension ignored cleanly; immutable sub accepted.
        extra_ok, extra_tgz = build_registry_fixture(mod, TEST_VERSION, sub_override="repo_id:12345:environment:mainnet", extra_exts={"1.3.6.1.4.1.57264.1.99": b"\x04\x02\xff\xfe"})
        self.assertEqual(len(mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=extra_ok.get, get_bytes=extra_tgz.get, verify_bundle=mock_verify)), 5)

        # L4 (--allow-superseded derives targets from newer release's optionalDependencies) + L6 (--reject-older).
        newer, newer_tgz = build_registry_fixture(mod, "2.5.0", platform_packages=(*mod.PLATFORM_PACKAGES, "@bittensor/sdk-win32-x64-msvc"))
        self.assertEqual(len(mod.check_release(version=TEST_VERSION, expected_tag="latest", allow_superseded=True, get_json=newer.get, get_bytes=newer_tgz.get, verify_bundle=mock_verify)), 6)
        with self.assertRaises(mod.RegistryError):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", reject_older=True, get_json=newer.get, get_bytes=newer_tgz.get, verify_bundle=mock_verify)

        self.assertEqual(len(mod.any_package_exists(version=TEST_VERSION, get_json={f"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu/{TEST_VERSION}": {"name": "@bittensor/sdk-linux-x64-gnu"}}.get)), 1)
        self.assertEqual(mod.any_package_exists(version=TEST_VERSION, get_json=lambda _u: None), [])

        # M6: missing cryptography -> RegistryError (exit 2); gh infra/CLI/JSON errors -> RegistryError; clear mismatch -> None.
        orig_import = __import__
        with mock.patch("builtins.__import__", side_effect=lambda n, *a, **kw: (_ for _ in ()).throw(ImportError("no crypto")) if n == "cryptography" or n.startswith("cryptography.") else orig_import(n, *a, **kw)):
            with self.assertRaises(mod.RegistryError):
                mod.extract_fulcio_env_extensions("AAAA")

        with tempfile.NamedTemporaryFile(suffix=".tgz") as tf:
            b_kw = dict(repository="RaoFoundation/subtensor", expected_ref="refs/heads/main", expected_commits=None)
            with mock.patch.object(mod.shutil, "which", return_value=None):
                with self.assertRaises(mod.RegistryError):
                    mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
            with mock.patch.object(mod.shutil, "which", return_value="/usr/bin/gh"):
                for stderr in ("failed to fetch TUF trusted root", "unknown flag: --bad", "unexpected init panic"):
                    with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr=stderr)):
                        with self.assertRaises(mod.RegistryError):
                            mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=0, stdout="not-json", stderr="")):
                    with self.assertRaises(mod.RegistryError):
                        mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr="verification failed: certificate mismatch")):
                    self.assertIsNone(mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw))

        att_key = f"https://registry.npmjs.org/-/npm/v1/attestations/@bittensor%2Fsdk@{TEST_VERSION}"
        for mut in (
            lambda d: d[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"].__setitem__("dist", "bad"),
            lambda d: d["https://registry.npmjs.org/@bittensor%2Fsdk"].__setitem__("dist-tags", ["bad"]),
            lambda d: d[att_key].__setitem__("attestations", "bad"),
        ):
            copy = json.loads(json.dumps(present)); mut(copy)
            with self.assertRaises(mod.RegistryError):
                mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=copy.get, get_bytes=tarballs.get, verify_bundle=mock_verify)
        with self.assertRaises(ValueError):
            mod.check_release(version=TEST_VERSION, registry="http://registry.npmjs.org", get_json=present.get)
        with mock.patch.object(mod._OPENER, "open", side_effect=http.client.RemoteDisconnected("closed")):
            with self.assertRaises(mod.RegistryError):
                mod.fetch_json("https://registry.npmjs.org/@bittensor%2Fsdk/2.4.7")
        redir = _MockRegistryServer(lambda _p: (302, {"Location": "https://evil.example/"}, b""))
        self.addCleanup(redir.close)
        with self.assertRaises(mod.RegistryError):
            mod.fetch_json(f"{redir.origin}/@bittensor%2Fsdk/{TEST_VERSION}")

    def test_real_napi_loader_mismatch_and_browser_exports_parity(self) -> None:
        # H1 + M9: real @napi-rs/cli@3.7.2 nested error.cause chain verified via assertVersionMismatchGuard.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_nm, plat_nm = root / "node_modules" / "@bittensor" / "sdk", root / "node_modules" / "@bittensor" / "sdk-linux-x64-gnu"
            sdk_nm.mkdir(parents=True); plat_nm.mkdir(parents=True)
            (sdk_nm / "package.json").write_text(json.dumps({"name": "@bittensor/sdk", "version": TEST_VERSION, "exports": {"./native": "./native.cjs"}}))
            (sdk_nm / "native.cjs").write_text(make_napi_cli_loader(TEST_VERSION))
            (plat_nm / "package.json").write_text(json.dumps({"name": "@bittensor/sdk-linux-x64-gnu", "version": TEST_VERSION, "main": "index.js"}))
            (plat_nm / "index.js").write_text("module.exports = { bindingVersion: () => '1.0.0' }\n")
            subprocess.run(["node", "-e", f"""
const {{ hardenNativeLoader }} = require({json.dumps(str(SCRIPTS_DIR / "ts-dist-lib.cjs"))})
const {{ assertVersionMismatchGuard }} = require({json.dumps(str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"))})
hardenNativeLoader({json.dumps(str(sdk_nm / "native.cjs"))}, {json.dumps(TEST_VERSION)}, {json.dumps(TEST_VERSION)})
const env = {{ ...process.env }}; delete env.NAPI_RS_ENFORCE_VERSION_CHECK
assertVersionMismatchGuard({json.dumps(str(root))}, {json.dumps(str(plat_nm))}, {json.dumps(TEST_VERSION)}, env)
"""], check=True)

        # H2 + M9 + L10: verify every sdk.<prop> in browser smoke is exported by sdk/bittensor-ts/src/browser.ts!
        visited: set[Path] = set(); exports: set[str] = set()
        def collect_exports(p: Path) -> None:
            r = p.resolve()
            if r in visited or not r.is_file():
                return
            visited.add(r); text = r.read_text(encoding="utf-8")
            exports.update(re.findall(r"^export\s+(?:async\s+)?(?:function|const|class|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)", text, re.M))
            for grp in re.findall(r"^export\s*\{([^}]+)\}", text, re.M):
                for part in grp.split(","):
                    part = part.strip()
                    if part and not part.startswith("type "):
                        exports.add(part.split(" as ")[-1].strip())
            for rel in re.findall(r"^export\s+\*\s+from\s+['\"]([^'\"]+)['\"]", text, re.M):
                c = r.parent / f"{rel}.ts"
                collect_exports(c if c.is_file() else r.parent / rel / "index.ts")
        collect_exports(REPO_ROOT / "sdk" / "bittensor-ts" / "src" / "browser.ts")
        entry_code = subprocess.check_output(["node", "-e", f"console.log(require({json.dumps(str(SCRIPTS_DIR / 'smoke-test-ts-tarballs.cjs'))}).buildBrowserSmokeEntry('@bittensor/sdk', '00'))"], text=True)
        referenced = set(re.findall(r"\bsdk\.([A-Za-z_$][A-Za-z0-9_$]*)", entry_code))
        self.assertTrue(referenced)
        self.assertEqual(sorted(referenced - exports), [])
        self.assertIn("/nested/route/index.html", (SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs").read_text())
        self.assertIn("/nested/route/package.html", (REPO_ROOT / "sdk/bittensor-ts/scripts/browser-smoke.cjs").read_text())

    def test_verify_ts_native_turn_lock_fallback_and_candidate_selection(self) -> None:
        # verify-ts-native.sh (ELF, Mach-O enabled, Mach-O disabled PQ prover via shared helper M8/L18).
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); mock_bin = root / "bin"; mock_bin.mkdir(); (root / "ts-native-out").mkdir()
            rel_en, rel_dis = "ts-native-out/bittensor_sdk.darwin-arm64.js", "ts-native-out/bittensor_sdk.darwin-x64.js"
            (root / rel_en).write_text("module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => true }\n")
            (root / rel_dis).write_text("const r = (n) => async () => { throw new Error('[BITTENSOR_CORE:CRYPTO] ' + n) }; module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => false, migrateProof: r('m'), proveMnemonicMigration: r('mn'), proveLedgerMigration: r('l'), proveEvmMigration: r('e'), proveLedgerMnemonicMigration: r('lm'), proveEvmMnemonicMigration: r('em') }\n")
            cargo_id = "/Users/runner/work/subtensor/target/aarch64-apple-darwin/release/deps/libbittensor_ts_native.dylib"
            for name, body in {
                "file": '#!/bin/sh\necho "$1: Mach-O 64-bit dynamically linked shared library ${MOCK_ARCH:-arm64}"\n',
                "lipo": '#!/bin/sh\n[ "$1" = "-archs" ] && echo "${MOCK_ARCH:-arm64}" || echo "Non-fat file: $2 is architecture: ${MOCK_ARCH:-arm64}"\n',
                "otool": f'#!/bin/sh\nif [ "$1" = "-D" ]; then printf "%s:\\n{cargo_id}\\n" "$2"; elif [ "$1" = "-L" ]; then printf "%s:\\n\\t{cargo_id} (compatibility)\\n\\t/usr/lib/libSystem.B.dylib (compatibility)\\n\\t${{MOCK_EXTRA_DYLIB:-/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation}} (compatibility)\\n" "$2"; else printf "cmd LC_BUILD_VERSION\\n  minos 11.0\\n"; fi\n',
                "nm": '#!/bin/sh\necho "0000000000001000 T _napi_register_module_v1"\n',
                "ldd": '#!/bin/sh\necho "libc.so.6 => /lib64/libc.so.6"\n',
                "readelf": '#!/bin/sh\nprintf " 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\\n 0x0000000000000001 (NEEDED) Shared library: [libstdc++.so.6]\\n"\n',
                "objdump": '#!/bin/sh\nprintf "00000000 DF *UND* 0 GLIBC_2.17 memcpy\\n00000000 DF *UND* 0 ${MOCK_CXX_SYM:-GLIBCXX_3.4.19} _Zfoo\\n"\n',
            }.items():
                p = mock_bin / name; p.write_text(body); p.chmod(0o755)
            env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}")
            pq_h = str(REPO_ROOT / "sdk/bittensor-ts/scripts/check-pq-prover-disabled.cjs")
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "true"], cwd=root, env=env, check=True, capture_output=True)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_dis, "x86_64", "11.0", "false", pq_h, "true"], cwd=root, env=dict(env, MOCK_ARCH="x86_64"), check=True, capture_output=True)
            for bad in ("@rpath/libfoo.dylib", "@loader_path/libfoo.dylib", "/tmp/evil.dylib"):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_EXTRA_DYLIB=bad), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0); self.assertIn("outside macOS system allowlist", res.stdout + res.stderr)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_en, "2.17", "3.4.19", "1.3.7", "true"], cwd=root, env=env, check=True, capture_output=True)
            for sym, needle in (("GLIBCXX_3.4.30", "exceeding floor"), ("GLIBC_PRIVATE", "GLIBC_PRIVATE")):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_en, "2.17", "3.4.19", "1.3.7", "false"], cwd=root, env=dict(env, MOCK_CXX_SYM=sym), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0); self.assertIn(needle, res.stdout + res.stderr)

        # Workflow job-name parity check.
        wf_dir = REPO_ROOT / ".github" / "workflows"
        wf_jobs = {f: yaml.safe_load((wf_dir / f).read_text())["jobs"] for f in ("release-train.yml", "build-ts-native.yml", "publish-ts-stable.yml", "watch-mainnet-release.yml")}
        all_rt = {j.get("name", "") for j in (*wf_jobs["release-train.yml"].values(), *wf_jobs["build-ts-native.yml"].values())}
        m = re.search(r'test\("\^\(([^)]+)\)"\)', next(s["run"] for s in wf_jobs["release-train.yml"]["publish-ts-on-enactment"]["steps"] if s.get("id") == "build_check"))
        self.assertIsNotNone(m)
        for prefix in m.group(1).split("|"):
            self.assertTrue(any(n.startswith(prefix) for n in all_rt))
        watch_names = {j.get("name", "") for j in wf_jobs["watch-mainnet-release.yml"].values()}
        fb_src = (SCRIPTS_DIR / "ts-watcher-fallback-state.sh").read_text()
        for needed in ("Compare chain spec_version with main", "Build bittensor-ts native addons", "Build the stable TypeScript SDK distribution", "Publish TypeScript packages to npm"):
            self.assertIn(needed, watch_names); self.assertIn(needed, fb_src)

        # H3: wait-ts-publish-turn.sh ignores pre-turn train runs, yields to earlier started_at, fails closed on HTTP 503.
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"; mock_bin.mkdir()
            (mock_bin / "gh").write_text("""#!/usr/bin/env bash
ep="${!#}"; [ "${MOCK_GH_FAIL:-false}" != "true" ] || { echo "HTTP 503" >&2; exit 1; }
case "$ep" in
  *release-train.yml/runs*) echo '[{"workflow_runs":[{"id":50,"head_branch":"main"}]}]' ;;
  *publish-ts-stable.yml/runs*) echo '[{"workflow_runs":[{"id":99,"head_branch":"main"}]}]' ;;
  *watch-mainnet-release.yml/runs*) echo '[{"workflow_runs":[]}]' ;;
  *actions/runs/99/jobs*) echo '[{"jobs":[{"id":990,"name":"Publish stable TypeScript packages to npm","status":"in_progress","steps":[{"name":"Acquire npm publish turn","started_at":"2026-12-24T01:00:10Z"},{"name":"Publish to npm","status":"queued"}]}]}]' ;;
  *actions/runs/50/jobs*) ts=$([ "${MOCK_EARLIER_TURN:-false}" = "true" ] && echo '"2026-12-24T01:00:05Z"' || echo 'null'); echo '[{"jobs":[{"id":500,"name":"Publish stable TypeScript once mainnet runs this upgrade","status":"in_progress","steps":[{"name":"Acquire npm publish turn","started_at":'"$ts"'},{"name":"Publish to npm","status":"queued"}]}]}]' ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            b_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="99", TS_PUBLISH_JOB_NAME="Publish stable TypeScript packages to npm", TS_PUBLISH_TURN_TIMEOUT_SECONDS="2", TS_PUBLISH_TURN_POLL_SECONDS="1", TS_PUBLISH_TURN_SETTLE_SECONDS="0", GH_API_RETRY_DELAY="0")
            subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=b_env, check=True, capture_output=True)
            self.assertIn("Timed out", subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_EARLIER_TURN="true"), capture_output=True, text=True).stderr)
            self.assertNotEqual(subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_GH_FAIL="true"), capture_output=True).returncode, 0)

        # M1: ts-watcher-fallback-state.sh ignores Python-only retries, yields to active TS run, stops retry loop on prior failure, fails closed.
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"; mock_bin.mkdir()
            (mock_bin / "gh").write_text("""#!/usr/bin/env bash
ep="${!#}"; empty='[{"workflow_runs":[]}]'; [ "${MOCK_FB_FAIL:-false}" != "true" ] || { echo "HTTP 503" >&2; exit 1; }
case "$ep" in
  *status=waiting*) echo "${MOCK_WAITING:-$empty}" ;;
  *status=completed*) echo "${MOCK_COMPLETED:-$empty}" ;;
  *status=*) echo "$empty" ;;
  *runs/201/jobs*) echo '[{"jobs":[{"name":"Compare chain spec_version with main","status":"completed"},{"name":"Publish TypeScript packages to npm","status":"completed","conclusion":"skipped"}]}]' ;;
  *runs/202/jobs*) echo '[{"jobs":[{"name":"Compare chain spec_version with main","status":"completed"},{"name":"Publish TypeScript packages to npm","status":"waiting","conclusion":null}]}]' ;;
  *runs/203/jobs*) echo '[{"jobs":[{"name":"Compare chain spec_version with main","status":"completed"},{"name":"Publish TypeScript packages to npm","status":"completed","conclusion":"failure"}]}]' ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            fb_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="300", GH_API_RETRY_DELAY="0")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "2026-12-24T00:00:00Z"], env=dict(fb_env, MOCK_WAITING='[{"workflow_runs":[{"id":201,"head_branch":"main"}]}]'), text=True).strip(), "ts_auto_fallback=true")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "2026-12-24T00:00:00Z"], env=dict(fb_env, MOCK_WAITING='[{"workflow_runs":[{"id":202,"head_branch":"main"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "2026-12-24T00:00:00Z"], env=dict(fb_env, MOCK_COMPLETED='[{"workflow_runs":[{"id":203,"head_branch":"main"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertNotEqual(subprocess.run([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh")], env=dict(fb_env, MOCK_FB_FAIL="true"), capture_output=True).returncode, 0)

        # M5 + L2 + L15: select-ts-dist-artifact.sh skips broken candidate 1 -> selects valid candidate 2; propagates exit 2; ts-archive rejects traversal.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); bad_zip = root / "bad.zip"
            with zipfile.ZipFile(bad_zip, "w") as zf:
                zf.writestr("../escape.txt", b"x")
            self.assertNotEqual(subprocess.run(["python3", str(SCRIPTS_DIR / "ts-archive.py"), "extract-zip", str(bad_zip), str(root / "out")], capture_output=True).returncode, 0)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION); good_dist = root / "good-dist"
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(good_dist), "--license", str(license_path), "--source-commit", TEST_COMMIT], check=True, capture_output=True)
            good_zip = root / "good.zip"
            with zipfile.ZipFile(good_zip, "w") as zf:
                for f in sorted(good_dist.iterdir()):
                    zf.write(f, f.name)
            sel_scripts = root / "scripts"; shutil.copytree(SCRIPTS_DIR, sel_scripts)
            (sel_scripts / "check-ts-release.py").write_text('#!/usr/bin/env python3\nimport os, sys\nsys.exit(int(os.environ.get("MOCK_CHECK_RC", "0")))\n')
            (sel_scripts / "check-ts-release.py").chmod(0o755)
            mock_bin = root / "sel-bin"; mock_bin.mkdir()
            (mock_bin / "gh").write_text(f'#!/usr/bin/env bash\n[ "$1" != "attestation" ] || exit 0\ncase "${{!#}}" in *artifacts/111/zip*) echo corrupt ;; *artifacts/222/zip*) cat "{good_zip}" ;; *) exit 1 ;; esac\n')
            (mock_bin / "gh").chmod(0o755)
            out_file = root / "gh-out"
            sel_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", TS_ARTIFACT_IDS="111,222", TS_VERSION=TEST_VERSION, RELEASE_SHA=TEST_COMMIT, PACKAGE_JSON=str(sdk_dir / "package.json"), OUT_DIR=str(root / "selected"), GITHUB_OUTPUT=str(out_file), GH_API_RETRY_DELAY="0")
            subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=sel_env, check=True, capture_output=True)
            self.assertIn("manifest_sha256=", out_file.read_text())
            res_t = subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=dict(sel_env, MOCK_CHECK_RC="2"), capture_output=True, text=True)
            self.assertEqual(res_t.returncode, 2); self.assertIn("Transient npm registry", res_t.stderr); self.assertNotIn("mixed bytes", res_t.stderr)

    def test_package_json_guards_and_unknown_triple_rejection(self) -> None:
        sdk_root = REPO_ROOT / "sdk" / "bittensor-ts"
        pkg = json.loads((sdk_root / "package.json").read_text())
        guard = str(sdk_root / "scripts" / "check-publish-layout.cjs")
        for s in ("prepublishOnly", "prepack"):
            res = subprocess.run(["bash", "-c", pkg["scripts"][s].split(" && ")[0]], cwd=sdk_root, capture_output=True, text=True)
            self.assertNotEqual(res.returncode, 0); self.assertIn("prepare-ts-dist.cjs", res.stderr)
        with tempfile.TemporaryDirectory() as tmp:
            staged = dict(pkg, optionalDependencies={f"@bittensor/sdk-{p}": pkg["version"] for p in PLATFORMS})
            (Path(tmp) / "package.json").write_text(json.dumps(staged))
            subprocess.run(["node", guard], cwd=tmp, check=True)
            staged["napi"] = dict(pkg["napi"], targets=[*pkg["napi"]["targets"], "x86_64-pc-windows-msvc"])
            (Path(tmp) / "package.json").write_text(json.dumps(staged))
            bad = subprocess.run(["node", guard], cwd=tmp, capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0); self.assertIn("Unknown napi target triple", bad.stderr)

    def test_prepare_relabel_real_npm_and_publish_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            stable_dist, rc_dist = root / "stable-dist", root / "rc-dist"
            stable_dist.mkdir(); (stable_dist / "stale-0.0.1.tgz").write_bytes(b"stale")
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(stable_dist), "--license", str(license_path), "--source-commit", TEST_COMMIT], check=True)
            self.assertFalse((stable_dist / "stale-0.0.1.tgz").exists())
            manifest_bytes = (stable_dist / "manifest.json").read_bytes()
            manifest_sha256, manifest = hashlib.sha256(manifest_bytes).hexdigest(), json.loads(manifest_bytes)
            with tarfile.open(stable_dist / manifest["packages"][-1]["filename"], "r:gz") as tf:
                loader_src = tf.extractfile("package/native.cjs").read().decode()
                packed_pkg = json.loads(tf.extractfile("package/package.json").read().decode())
                packed_js = tf.extractfile("package/dist/index.js").read().decode()
            self.assertNotIn("NAPI_RS_ENFORCE_VERSION_CHECK", loader_src)
            self.assertIn(f"if (bindingPackageVersion !== '{TEST_VERSION}')", loader_src)
            self.assertNotIn("sourceMappingURL=", packed_js)
            self.assertNotIn("overrides", packed_pkg)

            subprocess.run(["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(stable_dist), "--out-dir", str(rc_dist), "--version", f"{TEST_VERSION}-rc.42", "--expected-manifest-sha256", manifest_sha256, "--package-json", str(sdk_dir / "package.json")], check=True)
            rc_manifest_sha256 = hashlib.sha256((rc_dist / "manifest.json").read_bytes()).hexdigest()

            for case, needle in (("shadow-root", "outside package/"), ("symlink-member", "non-regular tar entry"), ("inner-npmrc", "Refusing .npmrc"), ("bad-publish-config", 'publishConfig must strictly be {"access":"public"}'), ("symlink-tarball", "non-regular tarball file")):
                bad_dir = root / f"bad-{case}"; shutil.copytree(stable_dist, bad_dir)
                bm = json.loads((bad_dir / "manifest.json").read_text()); target_tgz = bad_dir / bm["packages"][0]["filename"]
                if case == "symlink-tarball":
                    rc = root / "real-target.tgz"; shutil.copy2(target_tgz, rc); target_tgz.unlink(); target_tgz.symlink_to(rc)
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
                            for n, b in (("package/package.json", b"{}"), ("a/package.json", b"{}")):
                                info = tarfile.TarInfo(name=n); info.size = len(b); tf.addfile(info, io.BytesIO(b))
                        elif case == "symlink-member":
                            info = tarfile.TarInfo(name="package/link"); info.type = tarfile.SYMTYPE; info.linkname = "/etc/passwd"; tf.addfile(info)
                        else:
                            info = tarfile.TarInfo(name="package/.NPMRC"); info.size = 4; tf.addfile(info, io.BytesIO(b"x=1\n"))
                if case != "symlink-tarball":
                    raw = target_tgz.read_bytes(); bm["packages"][0]["sha256"] = hashlib.sha256(raw).hexdigest(); bm["packages"][0]["bytes"] = len(raw)
                    (bad_dir / "manifest.json").write_text(json.dumps(bm))
                res = subprocess.run(["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(bad_dir), "--out-dir", str(root / f"out-{case}"), "--version", f"{TEST_VERSION}-rc.9"], capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0); self.assertIn(needle, res.stderr)

            mod = load_check_ts_release()
            empty_dir = root / "empty-dist"; empty_dir.mkdir()
            (empty_dir / "manifest.json").write_text(json.dumps({"schema": 1, "version": TEST_VERSION, "packages": []}))
            with self.assertRaises(ValueError):
                mod.preflight_manifest(manifest_path=empty_dir / "manifest.json", version=TEST_VERSION, tag="latest", get_json=lambda _u: None)

            mock_bin = root / "mock-gh-bin"; mock_bin.mkdir(); write_mock_gh_verify(mock_bin)
            gh_path = f"{mock_bin}:{os.environ.get('PATH', '')}"
            sris = {e["name"]: sha512_sri_and_hex((stable_dist / e["filename"]).read_bytes()) for e in manifest["packages"]}
            state = {"dist_tags": {}, "published": {}, "attestations": {}, "race_polls": 0, "race_mismatch": False}

            def reg_handler(req_path: str):
                if req_path.startswith("/-/npm/v1/attestations/"):
                    doc = state["attestations"].get(req_path)
                    return (200, {"Content-Type": "application/json"}, json.dumps(doc).encode()) if doc else (404, {}, b"{}")
                parts = req_path.lstrip("/").split("/"); pkg = parts[0].replace("%2F", "/").replace("%2f", "/")
                if len(parts) == 1:
                    if pkg == "@bittensor/sdk-darwin-arm64" and (root / "race-triggered").exists():
                        return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "dist-tags": {"latest": "2.4.6" if state["race_polls"] < 2 else TEST_VERSION}}).encode())
                    return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "dist-tags": state["dist_tags"][pkg]}).encode()) if pkg in state["dist_tags"] else (404, {}, b"{}")
                ver = parts[1]
                if pkg == "@bittensor/sdk-darwin-arm64" and (root / "race-triggered").exists():
                    state["race_polls"] += 1
                    sri = "sha512-" + "X" * 86 + "==" if state["race_mismatch"] else sris[pkg][0]
                    dist_obj = {"integrity": sri, "tarball": f"{reg.origin}/{pkg}/-/x.tgz"}
                    if state["race_polls"] >= 2 or state["race_mismatch"]:
                        dist_obj["attestations"] = {"url": f"{reg.origin}/-/npm/v1/attestations/@bittensor%2Fsdk-darwin-arm64@{ver}"}
                    return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "version": ver, "dist": dist_obj}).encode())
                meta = state["published"].get((pkg, ver))
                return (200, {"Content-Type": "application/json"}, json.dumps(meta).encode()) if meta else (404, {}, b"{}")

            reg = _MockRegistryServer(reg_handler); self.addCleanup(reg.close)
            for pkg in ("@bittensor/sdk-linux-x64-gnu", "@bittensor/sdk-darwin-arm64", "@bittensor/sdk"):
                state["attestations"][f"/-/npm/v1/attestations/{pkg.replace('/', '%2F')}@{TEST_VERSION}"] = make_slsa_attestations(package=pkg, version=TEST_VERSION, sha512_hex=sris[pkg][1], environment="mainnet", commit=TEST_COMMIT)

            poison_cwd = root / "poison-cwd"; poison_cwd.mkdir()
            (poison_cwd / ".npmrc").write_text("@bittensor:registry=https://evil.example/\nregistry=https://evil.example/\n")
            real_npm_env = dict(os.environ, PATH=gh_path, NPM_TOKEN="leak", NODE_AUTH_TOKEN="leak", npm_config_registry="https://evil.example", NPM_ID_TOKEN="leak", SIGSTORE_ID_TOKEN="leak")
            subprocess.run(["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION, "--expected-manifest-sha256", manifest_sha256, "--expected-source-commit", TEST_COMMIT, "--expected-commit", TEST_COMMIT, "--registry", reg.origin, "--dry-run", "--allow-old-npm"], cwd=poison_cwd, env=real_npm_env, check=True)

            log_file, mock_npm = root / "npm-calls.log", root / "mock-npm"
            mock_npm.write_text(f"""#!/usr/bin/env bash
set -euo pipefail
[ "$NPM_CONFIG_USERCONFIG" != "$NPM_CONFIG_GLOBALCONFIG" ] && [ -f "$NPM_CONFIG_USERCONFIG" ] && [ -f "$NPM_CONFIG_GLOBALCONFIG" ] && [ ! -f ".npmrc" ]
[ "$1" != "--version" ] || {{ echo "${{MOCK_NPM_VERSION:-11.5.1}}"; exit 0; }}
echo "$*" >> "{log_file}"
if [ "$1" = "publish" ] && [[ "$2" == *"darwin-arm64"* ]] && [ "${{MOCK_RACE_CONFLICT:-false}}" = "true" ]; then
  touch "{root}/race-triggered"; echo "npm error code EPUBLISHCONFLICT" >&2; exit 1
fi
""")
            mock_npm.chmod(0o755)
            base_cmd = ["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION, "--expected-manifest-sha256", manifest_sha256, "--expected-source-commit", TEST_COMMIT, "--expected-commit", TEST_COMMIT, "--registry", reg.origin, "--npm-bin", str(mock_npm), "--conflict-retry-ms", "10"]
            gh_env = dict(os.environ, PATH=gh_path)

            log_file.write_text("")
            state["dist_tags"]["@bittensor/sdk"] = {"latest": "2.5.0"}
            self.assertNotEqual(subprocess.run(base_cmd, env=gh_env, capture_output=True).returncode, 0)
            self.assertEqual(log_file.read_text(), "")
            state["dist_tags"]["@bittensor/sdk"] = {"placeholder": "0.0.0-placeholder.0", "next": f"{TEST_VERSION}-rc.50"}
            res_rc = subprocess.run(["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(rc_dist), "--expected-version", f"{TEST_VERSION}-rc.42", "--expected-manifest-sha256", rc_manifest_sha256, "--tag", "next", "--registry", reg.origin, "--npm-bin", str(mock_npm)], env=gh_env, capture_output=True, text=True)
            self.assertNotEqual(res_rc.returncode, 0); self.assertIn("backward", res_rc.stderr)
            state["dist_tags"].clear()

            state["dist_tags"]["@bittensor/sdk-linux-x64-gnu"] = {"latest": TEST_VERSION}
            state["published"][("@bittensor/sdk-linux-x64-gnu", TEST_VERSION)] = {"name": "@bittensor/sdk-linux-x64-gnu", "version": TEST_VERSION, "dist": {"integrity": sris["@bittensor/sdk-linux-x64-gnu"][0], "tarball": f"{reg.origin}/@bittensor/sdk-linux-x64-gnu/-/x.tgz", "attestations": {"url": f"{reg.origin}/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}"}}}
            log_file.write_text("")
            subprocess.run(base_cmd, cwd=poison_cwd, env=dict(real_npm_env, MOCK_RACE_CONFLICT="true"), check=True)
            self.assertGreaterEqual(state["race_polls"], 3)
            self.assertEqual(len([c for c in log_file.read_text().splitlines() if c.startswith("publish ")]), 4)

            (root / "race-triggered").unlink(missing_ok=True); state["race_polls"] = 0; state["race_mismatch"] = True
            bad_race = subprocess.run(base_cmd, env=dict(gh_env, MOCK_RACE_CONFLICT="true"), capture_output=True, text=True)
            self.assertNotEqual(bad_race.returncode, 0); self.assertGreaterEqual(state["race_polls"], 1); self.assertIn("dist.integrity mismatch", bad_race.stderr)

    def test_smoke_registry_automatic_optional_dependency(self) -> None:
        node_major = int(subprocess.check_output(["node", "-p", "process.versions.node.split('.')[0]"], text=True).strip())
        if node_major < 22:
            self.skipTest(f"Node >= 22 required for engines.node optionalDependencies check (found Node {node_major})")
        abi = {("darwin", "arm64"): "darwin-arm64", ("darwin", "aarch64"): "darwin-arm64", ("darwin", "x86_64"): "darwin-x64", ("linux", "x86_64"): "linux-x64-gnu", ("linux", "aarch64"): "linux-arm64-gnu", ("linux", "arm64"): "linux-arm64-gnu"}.get((platform.system().lower(), platform.machine().lower()))
        if abi is None:
            self.skipTest("Unsupported host platform")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION); dist = root / "dist"
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(dist), "--license", str(license_path)], check=True)
            subprocess.run(["node", str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"), "--dist-dir", str(dist), "--platform-abi", abi, "--only-registry-test", "--stub-external-deps"], check=True)


if __name__ == "__main__":
    unittest.main()
