#!/usr/bin/env python3
"""Unit tests for the TypeScript SDK npm release scripts and workflows."""

from __future__ import annotations

import base64, datetime, hashlib, http.client, http.server, importlib.util, io, json, os, platform, re, shutil, stat, subprocess, sys, tarfile, tempfile, threading, time, unittest, zipfile
from pathlib import Path
from unittest import mock

import yaml
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.name import _ASN1Type
from cryptography.x509.oid import NameOID, ObjectIdentifier

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))
import release_archive  # noqa: E402

REPO_ROOT = SCRIPTS_DIR.parents[1]
TARGETS = release_archive.load_ts_catalog()["targets"]
PLATFORMS = tuple(t["platformArchABI"] for t in TARGETS)
TEST_VERSION = "2.4.7"
TEST_COMMIT = "a" * 40
TEST_REPO_ID = "123456789"


def load_script_module(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS_DIR / filename)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def load_check_ts_release():
    return load_script_module("check_ts_release", "check-ts-release.py")


_CHECK_TS_MOD = load_check_ts_release()


def sha512_sri_and_hex(data: bytes) -> tuple[str, str]:
    d = hashlib.sha512(data).digest()
    return "sha512-" + base64.b64encode(d).decode("ascii"), d.hex()


def _encode_der_utf8(text: str) -> bytes:
    """L13: independent DER UTF8String oracle generated directly via cryptography's X.509 ASN.1 encoder."""
    if len(text.encode("utf-8")) > _CHECK_TS_MOD.MAX_DER_UTF8_BYTES:
        raise ValueError(f"DER UTF8String exceeds max length ({_CHECK_TS_MOD.MAX_DER_UTF8_BYTES} bytes)")
    oid = ObjectIdentifier("1.2.3.4")
    oid_der = bytes.fromhex("06032a0304")
    raw = x509.Name([x509.NameAttribute(oid, text, _type=_ASN1Type.UTF8String)]).public_bytes()
    return raw[raw.index(oid_der) + len(oid_der) :]


# Independent RFC/X.690 canonical DER UTF8String hex test vectors across length boundaries (M1).
_DER_UTF8_VECTORS: tuple[tuple[str, bytes], ...] = (
    ("", bytes.fromhex("0c00")),
    ("mainnet", bytes.fromhex("0c076d61696e6e6574")),
    ("a" * 127, bytes.fromhex("0c7f") + b"a" * 127),
    ("b" * 128, bytes.fromhex("0c8180") + b"b" * 128),
    ("c" * 255, bytes.fromhex("0c81ff") + b"c" * 255),
    ("d" * 256, bytes.fromhex("0c820100") + b"d" * 256),
    ("y" * 300, bytes.fromhex("0c82012c") + b"y" * 300),
)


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
    repository_id: str = TEST_REPO_ID, workflow: str = "release-train.yml", environment: str = "mainnet",
    ref: str = "refs/heads/main", commit: str = TEST_COMMIT, include_env_oid: bool = True,
    include_sub_oid: bool = True, sub_override: str | None = None,
    extra_exts: dict[str, bytes] | None = None, raw_env_override: bytes | None = None,
    duplicate_count: int = 1,
) -> dict:
    exts: dict[str, bytes] = dict(extra_exts or {})
    if include_env_oid:
        exts["1.3.6.1.4.1.57264.1.23"] = raw_env_override if raw_env_override is not None else _encode_der_utf8(environment)
    if include_sub_oid:
        exts["1.3.6.1.4.1.57264.1.24"] = _encode_der_utf8(sub_override or f"repo:{repository}:environment:{environment}")
    purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    gh_json = [{
        "verificationResult": {
            "signature": {"certificate": {
                "issuer": "https://token.actions.githubusercontent.com", "runnerEnvironment": "github-hosted",
                "sourceRepositoryURI": f"https://github.com/{repository}",
                "sourceRepositoryIdentifier": repository_id,
                "sourceRepositoryRef": ref,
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
        responses[f"{registry}/{enc}"] = {"name": pkg, "dist-tags": {dist_tag: version}, "versions": {version: {"version": version}}}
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
    if os.environ.get("CI") == "true" or os.environ.get("GITHUB_ACTIONS") == "true":
        raise AssertionError("CI must install real @napi-rs/cli in sdk/bittensor-ts/node_modules before running tests")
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


def host_platform_abi() -> str | None:
    """L10: return matching catalog ABI for this host, or None if unsupported."""
    host_key = f"{platform.system().lower()}/{platform.machine().lower()}"
    return next((t["platformArchABI"] for t in TARGETS if host_key in t.get("hostKeys", ())), None)


def make_napi_cli_loader_fixture(version: str) -> str:
    """Generate native.cjs via real @napi-rs/cli writeJsBinding when installed (mandatory in CI, L12)."""
    napi_pkg = REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules" / "@napi-rs" / "cli"
    if napi_pkg.is_dir():
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run(
                ["node", "--input-type=module", "-e", f"""
import {{ pathToFileURL }} from 'node:url'
const {{ writeJsBinding }} = await import(pathToFileURL({json.dumps(str(napi_pkg / "dist" / "index.js"))}).href)
await writeJsBinding({{
  platform: true, binaryName: 'bittensor_sdk', packageName: '@bittensor/sdk',
  idents: ['bindingVersion'], version: {json.dumps(version)},
  outputDir: {json.dumps(tmp)}, jsBinding: 'native.cjs', esm: false,
}})
"""],
                check=True,
            )
            return (Path(tmp) / "native.cjs").read_text(encoding="utf-8")
    if os.environ.get("CI") == "true" or os.environ.get("GITHUB_ACTIONS") == "true":
        raise AssertionError("CI must install real @napi-rs/cli in sdk/bittensor-ts/node_modules before running tests")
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
    for rel in ("dist/index.js", "dist/index.mjs", "dist/index.d.ts", "dist/index.js.map", "dist/browser.js", "dist/browser.mjs", "dist/browser.d.ts", "dist/wasm-url.mjs", "dist/extension-dapp.js", "dist/wasm/bittensor_core_wasm.js", "dist/wasm/bittensor_core_wasm_bg.js", "dist/wasm/bittensor_core_wasm_bg.wasm"):
        extra = f"//# sourceMappingURL={Path(rel).name}.map\n" if rel.endswith((".js", ".d.ts")) else ""
        (sdk_dir / rel).write_text(f"// fixture {rel}\n{extra}")
    (sdk_dir / "dist" / "wasm" / "package.json").write_text('{"type":"module"}\n')
    (sdk_dir / "bittensor_sdk.linux-x64-gnu.node").write_bytes(b"STRAY_NODE")
    (native_dir / "native.cjs").write_text(make_napi_cli_loader_fixture(version))
    (native_dir / "native.generated.d.ts").write_text("export function bindingVersion(): string\n")
    for plat in PLATFORMS:
        (native_dir / f"bittensor_sdk.{plat}.node").write_bytes(f"BIN-{plat}".encode())
    install_test_napi_bin(sdk_dir)
    return sdk_dir, native_dir, license_path


def write_mock_gh_verify(bin_dir: Path) -> None:
    gh_bin = bin_dir / "gh"
    gh_bin.write_text(f"""#!{sys.executable}
import hashlib, json, os, sys
from pathlib import Path
args = sys.argv[1:]
if os.environ.get("MOCK_GH_ARGS_LOG"):
    with open(os.environ["MOCK_GH_ARGS_LOG"], "a", encoding="utf-8") as fh:
        fh.write(json.dumps(args) + "\\n")
if args[:2] == ["attestation", "verify"]:
    res = json.loads(Path(args[args.index("--bundle") + 1]).read_text()).get("_testGhResult")
    if not res: sys.exit("verification failed: missing bundle result")
    if hashlib.sha512(Path(args[2]).read_bytes()).hexdigest() != res[0]["verificationResult"]["statement"]["subject"][0]["digest"]["sha512"]:
        sys.exit("verification failed: digest mismatch")
    print(json.dumps(res)); sys.exit(0)
sys.exit("unexpected gh args: " + str(args))
""")
    gh_bin.chmod(0o755)


def native_loader_guard_snippet() -> str:
    """M-8: verify deterministic published native.cjs template + byte-exact verification rejects all obfuscation/bypass attempts."""
    return f"""
const assert = require('node:assert/strict')
const {{ assertLoaderVersionBeforeRequire, renderPublishedNativeLoader }} = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))})
const oneTarget = [{{ name: '@bittensor/sdk-linux-x64-gnu', platformArchABI: 'linux-x64-gnu', os: ['linux'], cpu: ['x64'], libc: ['glibc'] }}]
const twoTargets = [
  {{ name: '@bittensor/sdk-linux-x64-gnu', platformArchABI: 'linux-x64-gnu', os: ['linux'], cpu: ['x64'], libc: ['glibc'] }},
  {{ name: '@bittensor/sdk-darwin-arm64', platformArchABI: 'darwin-arm64', os: ['darwin'], cpu: ['arm64'] }},
]
const okOne = renderPublishedNativeLoader('2.4.7', oneTarget, ['bindingVersion'])
const okTwo = renderPublishedNativeLoader('2.4.7', twoTargets, ['bindingVersion'])
assertLoaderVersionBeforeRequire(okOne, oneTarget, '2.4.7', 'ok-one.cjs')
assertLoaderVersionBeforeRequire(okTwo, twoTargets, '2.4.7', 'ok-two.cjs')
const badCases = [
  ['escaped-require', 'requ\\\\u0069re("@bittensor/sdk-linux-x64-gnu")\\n' + okOne],
  ['unreachable-guard', okOne.replace('if (bindingPackageVersion !== EXPECTED_VERSION)', 'if (false && bindingPackageVersion !== EXPECTED_VERSION)')],
  ['trailing-comma-extra', okOne.replace('require("@bittensor/sdk-linux-x64-gnu")', 'require("@bittensor/sdk-linux-x64-gnu",)')],
  ['env-bypass', okOne + '\\n// NAPI_RS_ENFORCE_VERSION_CHECK\\n'],
  ['wrong-version', renderPublishedNativeLoader('2.4.6', oneTarget, ['bindingVersion'])],
  ['missing-target', okOne],
  ['bad-order', 'require("@bittensor/sdk-linux-x64-gnu"); if (bindingPackageVersion !== "2.4.7") {{}}'],
]
for (const [label, src] of badCases) {{
  const targets = label === 'missing-target' ? twoTargets : oneTarget
  assert.throws(
    () => assertLoaderVersionBeforeRequire(src, targets, '2.4.7', label),
    /deterministic published native loader template/,
    `expected rejection for ${{label}}`,
  )
}}
"""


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
    def test_check_ts_release_gh_authority_superseded_caching_and_errors(self) -> None:
        mod = load_check_ts_release()
        present, tarballs = build_registry_fixture(mod, TEST_VERSION, duplicate_count=2)

        def mock_verify(tarball_path, bundle, **_kw):
            res = bundle.get("_testGhResult")
            if not res:
                return None
            return res if hashlib.sha512(tarball_path.read_bytes()).hexdigest() == res[0]["verificationResult"]["statement"]["subject"][0]["digest"]["sha512"] else None

        dl_counts: dict[str, int] = {}
        json_counts: dict[str, int] = {}
        def counting_bytes(url: str) -> bytes | None:
            dl_counts[url] = dl_counts.get(url, 0) + 1
            return tarballs.get(url)
        def counting_json(url: str) -> dict | None:
            json_counts[url] = json_counts.get(url, 0) + 1
            return present.get(url)

        # Complete release + single cached tarball download + R18 single packument fetch per package + L4 repository_id.
        self.assertEqual(
            len(mod.check_release(
                version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_commit=(TEST_COMMIT, "c" * 40),
                expected_tag="latest", allow_superseded=True, get_json=counting_json,
                get_bytes=counting_bytes, verify_bundle=mock_verify,
            )),
            5,
        )
        self.assertTrue(all(c == 1 for c in dl_counts.values()))
        for pkg in mod.PACKAGES:
            self.assertEqual(json_counts[f"https://registry.npmjs.org/{pkg.replace('/', '%2F')}"], 1)

        # Missing package (not listed in packument either) fails with zero tarball downloads.
        dl_counts.clear()
        incomplete = {k: v for k, v in present.items() if k not in (
            f"https://registry.npmjs.org/@bittensor%2Fsdk-darwin-x64/{TEST_VERSION}",
            "https://registry.npmjs.org/@bittensor%2Fsdk-darwin-x64",
        )}
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=incomplete.get, get_bytes=counting_bytes, verify_bundle=mock_verify)
        self.assertEqual(dl_counts, {})

        # M5: contradictory npm metadata (packument lists version, exact endpoint returns 404) raises RegistryError!
        contradictory = {k: v for k, v in present.items() if k != f"https://registry.npmjs.org/@bittensor%2Fsdk-darwin-x64/{TEST_VERSION}"}
        with self.assertRaisesRegex(mod.RegistryError, "contradictory npm metadata"):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=contradictory.get, get_bytes=counting_bytes, verify_bundle=mock_verify)

        # Policy, L4 immutable repository_id, and canonical DER rejections.
        for kw in (
            {"environment": "testnet"}, {"repository": "EvilOrg/subtensor"}, {"repository_id": "999999999"},
            {"workflow": "pr-check.yml"}, {"ref": "refs/heads/feature"}, {"commit": "b" * 40},
            {"include_env_oid": False, "include_sub_oid": False},
            {"sub_override": "repo:RaoFoundation/subtensor:environment:testnet"}, {"raw_env_override": b"\x0c\x81\x07mainnet"},
        ):
            bad, bad_tgz = build_registry_fixture(mod, TEST_VERSION, **kw)
            with self.assertRaises(mod.IncompleteRelease, msg=f"expected fail for {kw}"):
                mod.check_release(version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_commit=TEST_COMMIT, get_json=bad.get, get_bytes=bad_tgz.get, verify_bundle=mock_verify)

        # Unknown extra Fulcio extension ignored cleanly; immutable sub accepted.
        extra_ok, extra_tgz = build_registry_fixture(mod, TEST_VERSION, sub_override="repo_id:12345:environment:mainnet", extra_exts={"1.3.6.1.4.1.57264.1.99": b"\x04\x02\xff\xfe"})
        self.assertEqual(len(mod.check_release(version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest", get_json=extra_ok.get, get_bytes=extra_tgz.get, verify_bundle=mock_verify)), 5)

        # M1: verify canonical DER UTF8String decoder against independent X.690 hex vectors
        # (including 0, 7, 127, 128, 255, 256, 300 bytes), plus <=64-char cryptography CN oracle.
        cn_der = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "mainnet")]).public_bytes()
        oid_cn = bytes.fromhex("0603550403")
        self.assertEqual(cn_der[cn_der.index(oid_cn) + len(oid_cn) :], bytes.fromhex("0c076d61696e6e6574"))
        for expected_str, der_vec in _DER_UTF8_VECTORS:
            self.assertEqual(_encode_der_utf8(expected_str), der_vec)
            self.assertEqual(mod._decode_canonical_der_utf8(der_vec), expected_str)
        for bad_der in (
            b"\x0c\x81\x07mainnet",
            b"\x0c\x82\x00\x80" + b"a" * 128,
            b"\x0c\x80mainnet\x00\x00",
            b"\x13\x07mainnet",
            # L18: 3-byte DER length (>65535 bytes) rejected cleanly by decoder and test encoder.
            b"\x0c\x83\x01\x00\x00" + b"a" * 65536,
        ):
            with self.assertRaises(ValueError):
                mod._decode_canonical_der_utf8(bad_der)
        with self.assertRaises(ValueError):
            _encode_der_utf8("a" * (mod.MAX_DER_UTF8_BYTES + 1))

        # L19: bounded attestation verification cache skips repeated tarball downloads + verify_bundle
        # on identical policy/digest while still checking live metadata, tags, deprecation, and TTL.
        with tempfile.TemporaryDirectory() as cdir:
            cache_path = Path(cdir)
            dl_counts.clear()
            json_counts.clear()
            verify_calls = {"n": 0}
            def counting_verify(tarball_path, bundle, **kw):
                verify_calls["n"] += 1
                return mock_verify(tarball_path, bundle, **kw)
            self.assertEqual(
                len(mod.check_release(
                    version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest",
                    get_json=counting_json, get_bytes=counting_bytes, verify_bundle=counting_verify,
                    attestation_cache_dir=cache_path,
                )),
                5,
            )
            self.assertEqual(sum(dl_counts.values()), 5)
            self.assertEqual(verify_calls["n"], 5)
            self.assertEqual(len(list(cache_path.glob("*.json"))), 5)
            # M4: _attestation_cache_store pruning ONLY deletes SHA-256 stamp files, never unrelated JSON files.
            unrelated_cache = cache_path / "fallback-runs.json"
            unrelated_cache.write_text('{"keep":true}\n', encoding="utf-8")
            with mock.patch.object(mod, "MAX_CACHE_ENTRIES", 2):
                mod._attestation_cache_store(cache_path, "f" * 64)
            self.assertTrue(unrelated_cache.is_file(), "M4: non-SHA256 cache file must never be pruned")
            self.assertEqual(len([p for p in cache_path.glob("*.json") if release_archive.SHA256_RE.fullmatch(p.stem)]), 2)
            unrelated_cache.unlink()
            # Repopulate all 5 stamps after pruning check for the cache-hit assertions below.
            self.assertEqual(
                len(mod.check_release(
                    version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest",
                    get_json=counting_json, get_bytes=counting_bytes, verify_bundle=counting_verify,
                    attestation_cache_dir=cache_path,
                )),
                5,
            )
            # 2nd call hits cache: 0 tarball downloads, 0 verify_bundle calls, live metadata still fetched!
            dl_counts.clear(); json_counts.clear(); verify_calls["n"] = 0
            self.assertEqual(
                len(mod.check_release(
                    version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest",
                    get_json=counting_json, get_bytes=counting_bytes, verify_bundle=counting_verify,
                    attestation_cache_dir=cache_path,
                )),
                5,
            )
            self.assertEqual(sum(dl_counts.values()), 0)
            self.assertEqual(verify_calls["n"], 0)
            self.assertEqual(json_counts[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"], 1)
            # Mutated deprecation or dist.integrity or repository_id or expired TTL busts cache!
            dep_copy = json.loads(json.dumps(present))
            dep_copy[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["deprecated"] = "yanked"
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest", get_json=dep_copy.get, get_bytes=counting_bytes, verify_bundle=counting_verify, attestation_cache_dir=cache_path)
            sri_copy = json.loads(json.dumps(present))
            sri_copy[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["dist"]["integrity"] = "sha512-" + "A" * 86 + "=="
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest", get_json=sri_copy.get, get_bytes=counting_bytes, verify_bundle=counting_verify, attestation_cache_dir=cache_path)
            # Different repository_id misses cache and re-verifies (failing on repo_id mismatch).
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version=TEST_VERSION, repository_id="999999", expected_tag="latest", get_json=present.get, get_bytes=counting_bytes, verify_bundle=counting_verify, attestation_cache_dir=cache_path)
            # L17: changing verifier script digest or gh CLI version busts the attestation cache key!
            dl_counts.clear(); verify_calls["n"] = 0
            with mock.patch.object(mod, "_verifier_fingerprint", return_value={"scripts": {"check-ts-release.py": "changed"}, "gh": "gh version 9.9.9"}):
                self.assertEqual(
                    len(mod.check_release(
                        version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest",
                        get_json=present.get, get_bytes=counting_bytes, verify_bundle=counting_verify,
                        attestation_cache_dir=cache_path,
                    )),
                    5,
                )
            self.assertEqual(sum(dl_counts.values()), 5)
            self.assertEqual(verify_calls["n"], 5)
            # TTL=0 expires stamps and re-verifies all 5 packages.
            dl_counts.clear(); verify_calls["n"] = 0
            self.assertEqual(
                len(mod.check_release(
                    version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest",
                    get_json=present.get, get_bytes=counting_bytes, verify_bundle=counting_verify,
                    attestation_cache_dir=cache_path, attestation_cache_ttl=0,
                )),
                5,
            )
            self.assertEqual(sum(dl_counts.values()), 5)
            self.assertEqual(verify_calls["n"], 5)

        # L3 + L6 + L9 + L21: single SemVer 2.0.0 source of truth in check-ts-release.py
        # matching node-semver's Number.MAX_SAFE_INTEGER (2^53 - 1) ceiling.
        max_safe = (1 << 53) - 1
        ordered = [
            "1.0.0-1", f"1.0.0-{max_safe - 1}", f"1.0.0-{max_safe}", f"1.0.0-{max_safe + 1}", "1.0.0-10000000000000000",
            "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta",
            "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0",
            "11.5.1-beta.0", "11.5.1", f"{max_safe - 1}.0.0", f"{max_safe}.0.0",
        ]
        for i in range(len(ordered) - 1):
            a, b = ordered[i], ordered[i + 1]
            self.assertEqual(mod.compare_semver(a, b), -1)
            self.assertEqual(subprocess.check_output([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--semver", "compare", a, b], text=True).strip(), "-1")
        # L6 + L3: dead ts-dist-lib.cjs semver/inspect-package and release_archive.py inspect-tar/sha256 were removed.
        self.assertEqual(subprocess.run(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "semver", "valid", "1.0.0"], capture_output=True).returncode, 2)
        self.assertEqual(subprocess.run(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "inspect-package", str(REPO_ROOT / "sdk/bittensor-ts/package.json")], capture_output=True).returncode, 2)
        self.assertNotEqual(subprocess.run([sys.executable, str(SCRIPTS_DIR / "release_archive.py"), "sha256", str(SCRIPTS_DIR / "ts-targets.json")], capture_output=True).returncode, 0)
        self.assertNotEqual(subprocess.run([sys.executable, str(SCRIPTS_DIR / "release_archive.py"), "inspect-tar", str(SCRIPTS_DIR / "ts-targets.json")], capture_output=True).returncode, 0)
        self.assertFalse(hasattr(mod, "any_package_exists"))
        for bad_v in ("01.2.3", "1.2.3-rc.01", "1.2.3-rc..1", "1.2.3+build", "v1.2.3", "1.0.\u0660", "1.0.0-\u0660", "1." + "0" * 260, f"{max_safe + 1}.0.0", f"1.{max_safe + 1}.0", f"1.0.{max_safe + 1}"):
            self.assertFalse(mod.is_valid_semver(bad_v), msg=f"expected invalid: {bad_v}")
            self.assertEqual(subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--semver", "valid", bad_v], capture_output=True).returncode, 1)
        # L9: differential boundary parity against real node-semver when installed (CI).
        semver_nm = REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules" / "semver"
        if semver_nm.is_dir():
            parity_pairs = [
                ("1.0.0-1", "1.0.0-alpha"), ("1.0.0-beta.2", "1.0.0-beta.11"),
                ("1.0.0-rc.1", "1.0.0"), ("11.5.1-beta.0", "11.5.1"),
                (f"1.0.0-{max_safe - 1}", f"1.0.0-{max_safe}"),
                (f"1.0.0-{max_safe}", f"1.0.0-{max_safe + 1}"),
                (f"1.0.0-{max_safe + 1}", "1.0.0-10000000000000000"),
                ("1.0.0-10000000000000000", "1.0.0-alpha"),
                (f"{max_safe - 1}.0.0", f"{max_safe}.0.0"),
            ]
            boundary_vers = [f"{max_safe}.0.0", f"{max_safe + 1}.0.0", f"1.0.{max_safe}", f"1.0.{max_safe + 1}", f"1.0.0-{max_safe}", f"1.0.0-{max_safe + 1}"]
            ns_res = json.loads(subprocess.check_output(["node", "-e", f"""
const s = require({json.dumps(str(semver_nm))})
console.log(JSON.stringify({{
  cmp: {json.dumps(parity_pairs)}.map(([a, b]) => s.compare(a, b)),
  valid: {json.dumps(boundary_vers)}.map((v) => s.valid(v) !== null),
}}))
"""], text=True))
            self.assertEqual(ns_res["cmp"], [mod.compare_semver(a, b) for a, b in parity_pairs])
            self.assertEqual(ns_res["valid"], [mod.is_valid_semver(v) for v in boundary_vers])
        self.assertTrue(mod.is_valid_semver("2.5.0+build.1", stable_only=True, allow_build=True))
        self.assertEqual(mod.compare_semver("2.5.0+build.1", "2.4.7", allow_build=True), 1)
        self.assertEqual(mod.compare_semver("2.5.0+build.1", "2.5.0+build.2", allow_build=True), 0)
        # L3: strict dist-tag allowlist (`latest`/`next`) and registry URL validation (reject userinfo, query, fragment, empty host).
        self.assertEqual(mod.validate_dist_tag("latest", TEST_VERSION), "latest")
        self.assertEqual(mod.validate_dist_tag(None, TEST_VERSION), "latest")
        self.assertEqual(mod.validate_dist_tag("next", f"{TEST_VERSION}-rc.1"), "next")
        for bad_tag, ver in ((".", TEST_VERSION), ("..", TEST_VERSION), ("1.2.3rc1", TEST_VERSION), ("beta", TEST_VERSION), ("next", TEST_VERSION), ("latest", f"{TEST_VERSION}-rc.1"), (None, f"{TEST_VERSION}-rc.1")):
            with self.assertRaises(ValueError, msg=f"expected bad tag {bad_tag!r} for {ver}"):
                mod.validate_dist_tag(bad_tag, ver)
        for bad_reg in ("http://registry.npmjs.org", "https://user:pass@registry.npmjs.org", "https://registry.npmjs.org?a=1", "https://registry.npmjs.org#frag", "https:///nohost", ""):
            with self.assertRaises(ValueError, msg=f"expected bad registry {bad_reg!r}"):
                mod.validate_registry_url(bad_reg)
        # Registry dist-tag carrying SemVer build metadata compares cleanly without crashing!
        build_meta_newer = {**present, "https://registry.npmjs.org/@bittensor%2Fsdk": {"name": "@bittensor/sdk", "dist-tags": {"latest": "2.5.0+build.1"}}}
        with self.assertRaises(mod.RegistryError):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", reject_older=True, get_json=build_meta_newer.get, get_bytes=tarballs.get, verify_bundle=mock_verify)
        # L9: newer prerelease on `latest` (2.5.0-rc.1 > 2.4.7) is rejected identically across check_rc_eligible & check_release!
        pre_newer_latest = {**present, "https://registry.npmjs.org/@bittensor%2Fsdk": {"name": "@bittensor/sdk", "dist-tags": {"latest": "2.5.0-rc.1"}}}
        self.assertFalse(mod.check_rc_eligible(version=TEST_VERSION, get_json=pre_newer_latest.get)[0])
        with self.assertRaisesRegex(mod.RegistryError, "2.5.0-rc.1"):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", reject_older=True, get_json=pre_newer_latest.get, get_bytes=tarballs.get, verify_bundle=mock_verify)
        with self.assertRaisesRegex(mod.RegistryError, "already advanced to 2.5.0-rc.1"):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", allow_superseded=True, get_json=pre_newer_latest.get, get_bytes=tarballs.get, verify_bundle=mock_verify)

        # Superseded release with added platform passes; M8 superseded release MISSING a required catalog platform raises RegistryError!
        newer, newer_tgz = build_registry_fixture(mod, "2.5.0", platform_packages=(*mod.PLATFORM_PACKAGES, "@bittensor/sdk-win32-x64-msvc"))
        self.assertEqual(len(mod.check_release(version=TEST_VERSION, expected_tag="latest", allow_superseded=True, get_json=newer.get, get_bytes=newer_tgz.get, verify_bundle=mock_verify)), 6)
        subset_newer, subset_tgz = build_registry_fixture(mod, "2.5.0", platform_packages=("@bittensor/sdk-linux-x64-gnu",))
        with self.assertRaisesRegex(mod.RegistryError, "incomplete on npm"):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", allow_superseded=True, get_json=subset_newer.get, get_bytes=subset_tgz.get, verify_bundle=mock_verify)

        with self.assertRaises(mod.RegistryError):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", reject_older=True, get_json=newer.get, get_bytes=newer_tgz.get, verify_bundle=mock_verify)
        plat_newer = {**present, "https://registry.npmjs.org/@bittensor%2Fsdk-darwin-arm64": {"name": "@bittensor/sdk-darwin-arm64", "dist-tags": {"latest": "2.5.0"}}}
        with self.assertRaises(mod.RegistryError):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", reject_older=True, get_json=plat_newer.get, get_bytes=tarballs.get, verify_bundle=mock_verify)
        with self.assertRaisesRegex(mod.RegistryError, "already advanced to 2.5.0"):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", allow_superseded=True, get_json=plat_newer.get, get_bytes=tarballs.get, verify_bundle=mock_verify)

        # check_rc_eligible (including M4 packument contradiction & L6 superseded RC rejection on `next`).
        self.assertTrue(mod.check_rc_eligible(version=TEST_VERSION, get_json=lambda _u: None)[0])
        self.assertTrue(mod.check_rc_eligible(version=TEST_VERSION, rc_version=f"{TEST_VERSION}-rc.42", get_json={"https://registry.npmjs.org/@bittensor%2Fsdk": {"name": "@bittensor/sdk", "dist-tags": {"latest": "0.0.0-placeholder.0", "next": f"{TEST_VERSION}-rc.41"}}}.get)[0])
        self.assertFalse(mod.check_rc_eligible(version=TEST_VERSION, rc_version=f"{TEST_VERSION}-rc.42", get_json={"https://registry.npmjs.org/@bittensor%2Fsdk": {"name": "@bittensor/sdk", "dist-tags": {"latest": "0.0.0-placeholder.0", "next": f"{TEST_VERSION}-rc.50"}}}.get)[0])
        self.assertFalse(mod.check_rc_eligible(version=TEST_VERSION, get_json={"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu": {"name": "@bittensor/sdk-linux-x64-gnu", "dist-tags": {"latest": "2.5.0"}}}.get)[0])
        self.assertFalse(mod.check_rc_eligible(version=TEST_VERSION, get_json={f"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu/{TEST_VERSION}": {"name": "@bittensor/sdk-linux-x64-gnu"}}.get)[0])
        # M4: packument lists base version (via latest==base OR versions) while exact version endpoint returns 404 -> RegistryError!
        for contra_rc in (
            {"https://registry.npmjs.org/@bittensor%2Fsdk": {"name": "@bittensor/sdk", "dist-tags": {"latest": TEST_VERSION}}},
            {"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu": {"name": "@bittensor/sdk-linux-x64-gnu", "dist-tags": {"latest": "2.4.6"}, "versions": {TEST_VERSION: {}}}},
        ):
            with self.assertRaisesRegex(mod.RegistryError, "contradictory npm metadata"):
                mod.check_rc_eligible(version=TEST_VERSION, get_json=contra_rc.get)
        # M2: absent dist.attestations is PendingConflict (exit 2), distinct from off-origin URL (IncompleteRelease, exit 1).
        no_att = json.loads(json.dumps(present))
        no_att[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["dist"].pop("attestations")
        with self.assertRaises(mod.PendingConflict):
            mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=no_att.get, get_bytes=tarballs.get, verify_bundle=mock_verify)
        bad_att_url = json.loads(json.dumps(present))
        bad_att_url[f"https://registry.npmjs.org/@bittensor%2Fsdk/{TEST_VERSION}"]["dist"]["attestations"] = {"url": "https://evil.example/-/npm/v1/attestations/x"}
        with self.assertRaises(mod.IncompleteRelease) as ctx_att:
            mod.check_release(version=TEST_VERSION, expected_tag="latest", get_json=bad_att_url.get, get_bytes=tarballs.get, verify_bundle=mock_verify)
        self.assertNotIsInstance(ctx_att.exception, mod.PendingConflict)

        # H4: duplicate Fulcio X.509 extension raises ValueError (policy rejection in _matching_slsa_provenance, never uncaught DuplicateExtension).
        valid_cert_b64 = make_env_cert_b64({"1.3.6.1.4.1.57264.1.23": _encode_der_utf8("mainnet")})
        fake_cert = mock.Mock()
        fake_cert.extensions.get_extension_for_oid.side_effect = x509.DuplicateExtension("dup", ObjectIdentifier("1.3.6.1.4.1.57264.1.23"))
        with mock.patch.object(x509, "load_der_x509_certificate", return_value=fake_cert):
            with self.assertRaisesRegex(ValueError, "duplicate Fulcio X.509 extension"):
                mod.extract_fulcio_env_extensions(valid_cert_b64)
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_tag="latest", get_json=present.get, get_bytes=tarballs.get, verify_bundle=mock_verify)

        # Missing cryptography / gh infra errors -> RegistryError; policy rejections -> None.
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
                # H2 + M7: informational banners & Sigstore verifier init errors -> RegistryError (exit 2);
                # real `gh attestation verify --format json` Sigstore rejections (`Error: verifying with issuer "sigstore.dev"`) -> None (exit 1).
                for stderr in (
                    "failed to fetch TUF trusted root",
                    "Error: error creating sigstore verifier: failed to load trusted root",
                    "Error: no valid sigstore verifiers available",
                    "HTTP 503 Service Unavailable",
                    "unknown flag: --bad",
                    "unexpected init panic",
                    "Loaded digest sha512:deadbeef\nLoaded 1 attestation from /tmp/b.json\nError: unexpected internal panic",
                    "Fetching trusted root\nVerifying signature\nError: disk full",
                ):
                    with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr=stderr)):
                        with self.assertRaises(mod.RegistryError, msg=f"expected RegistryError for {stderr!r}"):
                            mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=0, stdout="not-json", stderr="")):
                    with self.assertRaises(mod.RegistryError):
                        mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                for reject_msg in (
                    'Error: verifying with issuer "sigstore.dev"',
                    'Loaded digest sha512:deadbeef\nError: verifying with issuer "sigstore.dev": digest mismatch',
                    'Error: verifying with issuer "sigstore.dev": subject "tuf-tls-eof" mismatch',
                    "Error: failed to choose verifier based on provided bundle issuer: leaf certificate issuer is not recognized",
                    "Error: failed to get bundle issuer: expected the leaf certificate issuer to only have one organization",
                    "Error: leaf certificate issuer is not recognized",
                    "Loaded digest sha512:deadbeef\nError: verification failed: certificate mismatch",
                    "expected SourceRepositoryRef to be refs/heads/main, got refs/heads/other",
                    "expected SourceRepositoryDigest to be deadbeef503cafebabe000000000000000000000",
                ):
                    with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr=reject_msg)):
                        self.assertIsNone(mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw), msg=f"expected None for {reject_msg!r}")

        # L11: exercise check_release through the real verify_bundle_with_gh subprocess path (with mock gh logging CLI flags)
        # so exact gh attestation verify flags (--repo, --source-ref, --deny-self-hosted-runners, --format json) are verified.
        with tempfile.TemporaryDirectory() as gh_cli_tmp:
            mock_gh_dir = Path(gh_cli_tmp) / "bin"; mock_gh_dir.mkdir()
            write_mock_gh_verify(mock_gh_dir)
            args_log = Path(gh_cli_tmp) / "gh-args.log"
            with mock.patch.dict(os.environ, {"PATH": f"{mock_gh_dir}:{os.environ.get('PATH', '')}", "MOCK_GH_ARGS_LOG": str(args_log)}):
                self.assertEqual(
                    len(mod.check_release(
                        version=TEST_VERSION, repository_id=TEST_REPO_ID, expected_commit=TEST_COMMIT,
                        expected_tag="latest", get_json=present.get, get_bytes=tarballs.get,
                    )),
                    5,
                )
            invocations = [json.loads(line) for line in args_log.read_text().splitlines()]
            self.assertEqual(len(invocations), 5)
            for inv in invocations:
                self.assertEqual(inv[:2], ["attestation", "verify"])
                self.assertIn("--deny-self-hosted-runners", inv)
                self.assertIn("--repo", inv); self.assertIn("RaoFoundation/subtensor", inv)
                self.assertIn("--source-ref", inv); self.assertIn("refs/heads/main", inv)
                self.assertIn("--format", inv); self.assertIn("json", inv)

        # L4: invalid npm target configuration fails with distinct TargetConfigError ("invalid npm target configuration:", exit 2).
        with tempfile.TemporaryDirectory() as cfg_tmp:
            bad_pkg = Path(cfg_tmp) / "package.json"
            bad_pkg.write_text(json.dumps({"name": "@bittensor/sdk", "version": TEST_VERSION, "napi": {"targets": ["x86_64-pc-windows-msvc"]}}))
            res_cfg = subprocess.run(
                [sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--package-json", str(bad_pkg)],
                capture_output=True, text=True,
            )
            self.assertEqual(res_cfg.returncode, 2)
            self.assertIn("invalid npm target configuration:", res_cfg.stderr)

        # M11 + M13: release_archive.fetch_bytes makes a REAL HTTP request and strictly aborts
        # slow-trickling response bodies at `deadline` (no 0.5s floor overshoot).
        trickle_hits = {"requests": 0, "bytes_sent": 0}
        class _TrickleHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                trickle_hits["requests"] += 1
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Length", "40")
                self.end_headers()
                try:
                    for _ in range(40):
                        self.wfile.write(b"x")
                        self.wfile.flush()
                        trickle_hits["bytes_sent"] += 1
                        time.sleep(0.05)
                except OSError:
                    pass
            def log_message(self, format, *args):  # noqa: A002
                return
        trickle_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _TrickleHandler)
        threading.Thread(target=trickle_srv.serve_forever, daemon=True).start()
        self.addCleanup(lambda: (trickle_srv.shutdown(), trickle_srv.server_close()))
        self.assertLess(release_archive._remaining_seconds(time.time() + 0.05, 30.0), 0.2)
        t_start = time.monotonic()
        with self.assertRaisesRegex(release_archive.ApiError, "deadline reached"):
            release_archive.fetch_bytes(
                f"http://127.0.0.1:{trickle_srv.server_address[1]}/slow.tgz",
                timeout=10,
                deadline=time.time() + 0.25,
            )
        self.assertEqual(trickle_hits["requests"], 1)
        self.assertGreater(trickle_hits["bytes_sent"], 0)
        self.assertLess(time.monotonic() - t_start, 1.0)

        # L15 + L17 + M16: real `gh attestation verify` CLI interoperability against offline synthetic
        # invalid-issuer AND malformed/unparseable Sigstore bundles (ensures gh CLI rejections
        # classify as policy rejection None, NOT transient RegistryError).
        # Offline constraint (L17): positive real-`gh` verification requires a valid Fulcio cert chain
        # + Rekor transparency log entry (or custom Sigstore trusted_root.jsonl with matching TUF/CT
        # signatures); positive cryptographic-claim checks are covered above via `write_mock_gh_verify`.
        if shutil.which("gh"):
            with tempfile.TemporaryDirectory() as gh_tmp:
                art = Path(gh_tmp) / "art.tgz"; art.write_bytes(b"real-gh-interop-test")
                art_sha512 = hashlib.sha512(b"real-gh-interop-test").hexdigest()
                stmt_b64 = base64.b64encode(json.dumps({
                    "_type": "https://in-toto.io/Statement/v1",
                    "predicateType": "https://slsa.dev/provenance/v1",
                    "subject": [{"name": "art.tgz", "digest": {"sha512": art_sha512}}],
                    "predicate": {},
                }).encode()).decode("ascii")
                for oid, val in ((NameOID.COMMON_NAME, "no-org-ca"), (NameOID.ORGANIZATION_NAME, "UntrustedOrg")):
                    k = ec.generate_private_key(ec.SECP256R1())
                    now = datetime.datetime.now(datetime.timezone.utc)
                    nm = x509.Name([x509.NameAttribute(oid, val)])
                    c_der = (
                        x509.CertificateBuilder().subject_name(nm).issuer_name(nm).public_key(k.public_key())
                        .serial_number(x509.random_serial_number())
                        .not_valid_before(now - datetime.timedelta(minutes=5))
                        .not_valid_after(now + datetime.timedelta(hours=1))
                        .sign(k, hashes.SHA256()).public_bytes(serialization.Encoding.DER)
                    )
                    synth_bundle = {
                        "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
                        "verificationMaterial": {"certificate": {"rawBytes": base64.b64encode(c_der).decode("ascii")}, "tlogEntries": []},
                        "dsseEnvelope": {"payload": stmt_b64, "payloadType": "application/vnd.in-toto+json", "signatures": [{"sig": base64.b64encode(b"bad").decode("ascii")}]},
                    }
                    self.assertIsNone(
                        mod.verify_bundle_with_gh(art, synth_bundle, repository="RaoFoundation/subtensor", expected_ref="refs/heads/main", expected_commits=None, timeout=15),
                        msg=f"real gh rejection for issuer {val} must classify as None (not RegistryError)",
                    )
                # M16: unparseable/malformed Sigstore bundle must classify as policy rejection None (not RegistryError).
                self.assertIsNone(
                    mod.verify_bundle_with_gh(art, {"mediaType": "invalid", "notAValidBundle": True}, repository="RaoFoundation/subtensor", expected_ref="refs/heads/main", expected_commits=None, timeout=15),
                    msg="unparseable Sigstore bundle must classify as None (not RegistryError)",
                )

        # L17: strict CLI arg-count and unknown-flag rejection across check-ts-release.py and ts-dist-lib.cjs helpers.
        for bad_py_cli in (
            ["--semver", "valid", "1.0.0", "extra"],
            ["--semver", "compare", "1.0.0"],
            ["--inspect-package", str(REPO_ROOT / "sdk/bittensor-ts/package.json"), "--bogus"],
            ["--validate-publish-args", "extra"],
            ["--validate-optional-deps", "extra"],
        ):
            self.assertEqual(subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), *bad_py_cli], capture_output=True).returncode, 2, msg=f"expected rc=2 for {bad_py_cli}")
        for bad_js_cli in (["targets", "--bogus"], ["verify-manifest"]):
            self.assertEqual(subprocess.run(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), *bad_js_cli], capture_output=True).returncode, 2, msg=f"expected rc=2 for {bad_js_cli}")

        # L1: _run_dist_lib propagates PYTHON_BIN=sys.executable to ts-dist-lib.cjs.
        with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=0, stdout="{}", stderr="")) as sp_run:
            mod._run_dist_lib("targets")
            self.assertEqual(sp_run.call_args.kwargs["env"]["PYTHON_BIN"], sys.executable)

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
        with self.assertRaises(release_archive.ApiError):
            release_archive.fetch_json(f"{redir.origin}/pypi/bittensor/1.0.0/json")
        no_node_env = dict(os.environ, PATH="/nonexistent")
        self.assertEqual(subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--registry", redir.origin], env=no_node_env, capture_output=True, text=True).returncode, 2)
        with tempfile.TemporaryDirectory() as tdir:
            mfile = Path(tdir) / "manifest.json"; mfile.write_text("{}")
            res_nonode = subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--preflight-manifest", str(mfile), "--registry", redir.origin], env=no_node_env, capture_output=True, text=True)
            self.assertEqual(res_nonode.returncode, 2); self.assertIn("ts-dist-lib.cjs failed to run", res_nonode.stderr)
        res_dl = subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--registry", redir.origin, "--deadline", "1"], capture_output=True, text=True)
        self.assertEqual(res_dl.returncode, 2); self.assertIn("deadline reached", res_dl.stderr)

    def test_napi_loader_template_and_browser_helpers(self) -> None:
        # L10 + L12 + L15 + L29: test on host platform ABI using real @napi-rs/cli writeJsBinding (in CI),
        # verifying version check runs BEFORE require('@bittensor/sdk-<abi>') initializes its module!
        abi = host_platform_abi()
        if abi is None:
            self.skipTest(f"Unsupported host platform: {platform.system()}/{platform.machine()}")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_nm, plat_nm = root / "node_modules" / "@bittensor" / "sdk", root / "node_modules" / "@bittensor" / f"sdk-{abi}"
            init_marker = root / "addon-initialized"
            sdk_nm.mkdir(parents=True); plat_nm.mkdir(parents=True)
            (sdk_nm / "package.json").write_text(json.dumps({"name": "@bittensor/sdk", "version": TEST_VERSION, "exports": {"./native": "./native.cjs"}}))
            (sdk_nm / "native.cjs").write_text(make_napi_cli_loader_fixture(TEST_VERSION))
            (plat_nm / "package.json").write_text(json.dumps({"name": f"@bittensor/sdk-{abi}", "version": TEST_VERSION, "main": "index.js"}))
            (plat_nm / "index.js").write_text(f"require('node:fs').writeFileSync({json.dumps(str(init_marker))}, 'INIT'); module.exports = {{ bindingVersion: () => '1.0.0' }}\n")
            subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const fs = require('node:fs')
const {{ hardenNativeLoader }} = require({json.dumps(str(SCRIPTS_DIR / "ts-dist-lib.cjs"))})
const {{ assertVersionMismatchGuard }} = require({json.dumps(str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"))})
hardenNativeLoader({json.dumps(str(sdk_nm / "native.cjs"))}, {json.dumps(TEST_VERSION)}, {json.dumps(TEST_VERSION)})
const env = {{ ...process.env }}; delete env.NAPI_RS_ENFORCE_VERSION_CHECK
assertVersionMismatchGuard({json.dumps(str(root))}, {json.dumps(str(plat_nm))}, {json.dumps(TEST_VERSION)}, env)
assert.equal(fs.existsSync({json.dumps(str(init_marker))}), false, 'mismatched platform package must NOT be initialized before version check')
"""], check=True)
            # With matching version restored, loading succeeds and executes the addon.
            subprocess.run(["node", "-e", "const n = require('@bittensor/sdk/native'); if (n.bindingVersion() !== '1.0.0') process.exit(1)"], cwd=root, check=True)
            self.assertTrue(init_marker.exists())

        # M6 + M8 + L1 + L13: verify generate-esm.cjs emits dist/wasm-url.mjs for split-bundle sub-path URL resolution,
        # keeps Node WASM fallback bundler-opaque, and policy-native.ts checks WASM before native.
        gen_esm = (REPO_ROOT / "sdk" / "bittensor-ts" / "scripts" / "generate-esm.cjs").read_text()
        self.assertIn("['node', 'fs/promises'].join(':')", gen_esm)
        self.assertNotIn("'node:fs/promises'", gen_esm)
        self.assertIn("dist', 'wasm-url.mjs'", gen_esm)
        self.assertIn("import('./wasm-url.mjs')", gen_esm)
        self.assertIn("process.versions?.node && typeof globalThis.window === 'undefined'", gen_esm)
        self.assertIn("browser-split-subpath", (SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs").read_text())
        self.assertIn("/app/nested/route/package.html?skipLive=1", (REPO_ROOT / "sdk/bittensor-ts/scripts/browser-smoke.cjs").read_text())
        # M12 + M-6: policy-native.ts uses AsyncLocalStorage browser scope for browser-exported
        # helpers while keeping ordinary unscoped Node SDK policy isolated on loadNativeBinding()
        # before the addon-free getPolicyWasm() fallback.
        policy_native_src = (REPO_ROOT / "sdk" / "bittensor-ts" / "src" / "policy-native.ts").read_text()
        policy_eval_body = policy_native_src.split("export function policyEvaluate", 1)[1]
        self.assertIn("browserPolicyScope?.getStore() === true", policy_eval_body)
        after_scope = policy_eval_body.split("loadNativeBinding()", 1)[1]
        self.assertIn("getPolicyWasm()", after_scope)
        browser_ts_src = (REPO_ROOT / "sdk" / "bittensor-ts" / "src" / "browser.ts").read_text()
        browser_eval_body = browser_ts_src.split("export function policyEvaluate", 1)[1]
        self.assertLess(browser_eval_body.index("getPolicyWasm()"), browser_eval_body.index("defaultPolicyEvaluate("))
        sdk_pkg = json.loads((REPO_ROOT / "sdk/bittensor-ts/package.json").read_text())
        # H1: `./browser` export MUST remain ESM-only (no `default` or `require`, matching basic.test.cjs & sdk-fixes-509.test.cjs).
        self.assertEqual(sdk_pkg["exports"]["./browser"]["import"], "./dist/browser.mjs")
        self.assertNotIn("default", sdk_pkg["exports"]["./browser"])
        self.assertNotIn("require", sdk_pkg["exports"]["./browser"])
        # L8 + L22: shared browser-smoke-lib.cjs bundle/HTML helpers & propagated stubExternalDeps.
        smoke_tar_src = (SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs").read_text()
        browser_smoke_src = (REPO_ROOT / "sdk/bittensor-ts/scripts/browser-smoke.cjs").read_text()
        self.assertIn("buildBrowserEsmBundle", browser_smoke_src)
        self.assertIn("writeModuleHtml", browser_smoke_src)
        self.assertIn("buildBrowserEsmBundle", smoke_tar_src)
        self.assertIn("writeModuleHtml", smoke_tar_src)
        self.assertIn("runAddonFreeBrowserImportTest(distDir, mainEntry, manifest, args['stub-external-deps'])", smoke_tar_src)

        napi_cli_js = REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules" / "@napi-rs" / "cli" / "dist" / "cli.js"
        if napi_cli_js.is_file():
            cli_src = napi_cli_js.read_text(encoding="utf-8", errors="ignore")
            for needle in ("NAPI_RS_ENFORCE_VERSION_CHECK", "bindingPackageVersion !==", "error.cause = loadErrors.reduce"):
                self.assertIn(needle, cli_src)
        elif os.environ.get("CI") == "true" or os.environ.get("GITHUB_ACTIONS") == "true":
            self.fail("CI must install @napi-rs/cli before running test_ts_release_scripts.py")

        smoke_lib = REPO_ROOT / "sdk" / "bittensor-ts" / "scripts" / "browser-smoke-lib.cjs"
        self.assertIn("/nested/route/index.html", (SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs").read_text())
        self.assertIn("/nested/route/package.html?skipLive=1", (REPO_ROOT / "sdk/bittensor-ts/scripts/browser-smoke.cjs").read_text())
        self.assertNotIn("compactLength", smoke_lib.read_text())
        # L28: wasmInstantiateBodyLines emits valid JS delegating to instantiateWasmBindings (single definition).
        self.assertEqual(smoke_lib.read_text().count("WebAssembly.instantiate("), 1)
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "mod.mjs").write_text("export const x = 1\n")
            subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const {{ serveStatic, cdp, wasmInstantiateBodyLines }} = require({json.dumps(str(smoke_lib))})
const lines = wasmInstantiateBodyLines('wasmBindings', 'await response.arrayBuffer()')
assert.equal(lines.length, 1)
assert.ok(lines[0].includes('instantiateWasmBindings'))
new Function('return async function(wasmBindings, response) {{\\n' + lines.join('\\n') + '\\n}}')
;(async () => {{
  const {{ server, url }} = await serveStatic({json.dumps(tmp)})
  try {{
    const res = await fetch(new URL('/mod.mjs', url))
    assert.equal(res.status, 200)
    assert.equal(res.headers.get('content-type'), 'text/javascript; charset=utf-8')
  }} finally {{ await new Promise((r) => server.close(r)) }}
  // H2: run fake-WebSocket cdp() tests unconditionally (even on Node 20 without global WebSocket!).
  const origWs = globalThis.WebSocket
  const hasOrigWs = 'WebSocket' in globalThis
  const restoreWs = () => {{ if (hasOrigWs) globalThis.WebSocket = origWs; else delete globalThis.WebSocket }}
  globalThis.WebSocket = class FakeWs extends EventTarget {{ close() {{}} }}
  try {{
    const client = cdp('ws://127.0.0.1:1/test', {{ connectTimeoutMs: 25 }})
    await assert.rejects(() => client.ready, /timed out connecting/)
  }} finally {{ restoreWs() }}
  // H2 sub-test 1: malformed JSON frame fails pending AND subsequent commands immediately.
  let fakeSock = null
  globalThis.WebSocket = class OpenFakeWs extends EventTarget {{
    constructor() {{ super(); fakeSock = this; queueMicrotask(() => this.dispatchEvent(new Event('open'))) }}
    send() {{}}
    close() {{}}
  }}
  try {{
    const client = cdp('ws://127.0.0.1:1/test', {{ connectTimeoutMs: 500 }})
    await client.ready
    const inflight = client.send('Runtime.evaluate', {{ expression: '1' }})
    const ev = new Event('message'); ev.data = '{{not-valid-json'
    fakeSock.dispatchEvent(ev)
    await assert.rejects(() => inflight, /Malformed Chromium DevTools JSON frame/)
    await assert.rejects(() => client.send('Runtime.evaluate', {{ expression: '2' }}), /Malformed Chromium DevTools JSON frame/)
  }} finally {{ restoreWs() }}
  // H2 sub-test 2: clean client.close() rejects pending commands with Chromium DevTools client closed.
  globalThis.WebSocket = class OpenFakeWs2 extends EventTarget {{
    constructor() {{ super(); queueMicrotask(() => this.dispatchEvent(new Event('open'))) }}
    send() {{}}
    close() {{}}
  }}
  try {{
    const client = cdp('ws://127.0.0.1:1/test', {{ connectTimeoutMs: 500 }})
    await client.ready
    const pending = client.send('Runtime.evaluate', {{ expression: '1' }})
    client.close()
    await assert.rejects(() => pending, /Chromium DevTools client closed/)
  }} finally {{ restoreWs() }}
}})().catch((e) => {{ console.error(e); process.exit(1) }})
"""], check=True)

    def test_browser_exports_parity_and_cjs_index_exportstar_ast(self) -> None:
        # M-8: verify deterministic published native loader template + byte-exact verification.
        subprocess.run(["node", "-e", native_loader_guard_snippet()], check=True)

        # L20 + L26: single TypeScript compiler AST collector (no duplicated regex parser).
        ts_mod = REPO_ROOT / "sdk" / "bittensor-ts" / "node_modules" / "typescript"
        if not ts_mod.exists():
            if os.environ.get("CI") == "true" or os.environ.get("GITHUB_ACTIONS") == "true":
                self.fail("CI must install typescript before running test_ts_release_scripts.py")
            self.skipTest("sdk/bittensor-ts/node_modules/typescript not installed locally")
        browser_ts = REPO_ROOT / "sdk" / "bittensor-ts" / "src" / "browser.ts"
        smoke_lib = REPO_ROOT / "sdk" / "bittensor-ts" / "scripts" / "browser-smoke-lib.cjs"
        ast_out = subprocess.check_output(["node", "-e", f"""
const ts = require({json.dumps(str(ts_mod))})
const {{ collectModuleExports }} = require({json.dumps(str(smoke_lib))})
console.log(JSON.stringify([...collectModuleExports({json.dumps(str(browser_ts))}, ts)]))
"""], text=True)
        exports = set(json.loads(ast_out))
        entry_code = subprocess.check_output(["node", "-e", f"console.log(require({json.dumps(str(SCRIPTS_DIR / 'smoke-test-ts-tarballs.cjs'))}).buildBrowserSmokeEntry('@bittensor/sdk', '00'))"], text=True)
        referenced = set(re.findall(r"\bsdk\.([A-Za-z_$][A-Za-z0-9_$]*)", entry_code))
        self.assertTrue(referenced)
        self.assertEqual(sorted(referenced - exports), [])
        self.assertIn("decodeOptionalOpaqueMetadata", referenced)
        # L5 + L12: TypeChecker resolves `export *` (directory index, never leaking `default`),
        # excludes erased wildcard `export type * from '...'`, `export * as ns`, `export type * as`,
        # `export type { ClassVal }`, renamed & destructured exports.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "sub").mkdir()
            (root / "sub" / "index.ts").write_text("export const fromIndex = 42\nexport default function subDef() {}\nexport interface OnlyIface { a: number }\n")
            (root / "type-wild.ts").write_text("export class ErasedWildVal {}\nexport type ErasedWildType = number\n")
            (root / "mod.ts").write_text("export class ModClass {}\nexport type ModAlias = string\nexport function modFn() { return 1 }\n")
            (root / "entry.ts").write_text(
                "export * from './sub'\n"
                "export type * from './type-wild'\n"
                "export * as modNs from './mod'\n"
                "export type * as typeOnlyNs from './mod'\n"
                "export type { ModClass } from './mod'\n"
                "export { modFn as renamedFn, type ModAlias } from './mod'\n"
                "export const { x: destrX } = { x: 1 }\n"
            )
            tc_out = subprocess.check_output(["node", "-e", f"""
const ts = require({json.dumps(str(ts_mod))})
const {{ collectModuleExports }} = require({json.dumps(str(smoke_lib))})
console.log(JSON.stringify([...collectModuleExports({json.dumps(str(root / 'entry.ts'))}, ts)].sort()))
"""], text=True)
            self.assertEqual(json.loads(tc_out), ["destrX", "fromIndex", "modNs", "renamedFn"])

            # M3 + M12 + M14 + L1: transpile real policy-wasm.ts + policy-native.ts + policy.ts + browser.ts
            # and verify (a) Node SDK policy stays isolated on ./native even after initBrowser(),
            # (b) browser.policyEvaluate prefers browser WASM and falls back to ./native for partial mocks,
            # (c) addon-free Node falls back to browser WASM or throws with cause once when unset, and
            # (d) transient initBrowser() rejection clears wasmPromise so retry succeeds without reconfiguring.
            subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const fs = require('node:fs')
const Module = require('node:module')
const path = require('node:path')
const ts = require({json.dumps(str(ts_mod))})
const outDir = {json.dumps(str(root / 'policy-compiled'))}
fs.mkdirSync(outDir, {{ recursive: true }})
const realOutDir = fs.realpathSync(outDir)
for (const name of ['policy-wasm.ts', 'policy-native.ts', 'policy.ts', 'browser.ts']) {{
  const src = fs.readFileSync(path.join({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/src'))}, name), 'utf8')
  const js = ts.transpileModule(src, {{ compilerOptions: {{ module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }} }}).outputText
  fs.writeFileSync(path.join(realOutDir, name.replace(/\\.ts$/, '.js')), js)
}}
const origLoad = Module._load
const mkStub = () => new Proxy(function Stub() {{ return mkStub() }}, {{ get: (_t, k) => (k === '__esModule' ? true : k === Symbol.toPrimitive ? () => '' : mkStub()) }})
let nativeCalls = 0
let nativeAvailable = true
Module._load = function (request, parent, isMain) {{
  if (parent && parent.filename.startsWith(realOutDir)) {{
    if (request === '#bittensor-policy') return origLoad.call(this, path.join(realOutDir, 'policy-native.js'), parent, isMain)
    if (request === './native') {{
      nativeCalls += 1
      if (!nativeAvailable) {{
        const err = new Error('mock missing native addon')
        err.code = 'MODULE_NOT_FOUND'
        throw err
      }}
      return {{ policyEvaluate: () => 'from-native' }}
    }}
    if (!request.startsWith('node:') && !['./policy-wasm', './policy-native', './policy'].includes(request)) {{
      return mkStub()
    }}
  }}
  return origLoad.call(this, request, parent, isMain)
}}
try {{
  const policyNative = require(path.join(realOutDir, 'policy-native.js'))
  const browserMod = require(path.join(realOutDir, 'browser.js'))
  // M12: initBrowser() routes browser.policyEvaluate through WASM while keeping Node SDK policyNative on ./native!
  browserMod.configureBrowserWasm(async () => ({{ default: async () => {{}}, policyEvaluate: (op, inp) => `from-wasm:${{op}}:${{inp}}` }}))
  Promise.resolve(browserMod.initBrowser()).then(async () => {{
    assert.equal(browserMod.policyEvaluate('eval', '{{}}'), 'from-wasm:eval:{{}}')
    assert.equal(policyNative.policyEvaluate('eval', '{{}}'), 'from-native')
    assert.equal(nativeCalls, 1)
    browserMod.configureBrowserWasm(async () => ({{ default: async () => {{}} }}))
    await browserMod.initBrowser()
    assert.equal(browserMod.policyEvaluate('eval', '{{}}'), 'from-native')
    // M14: transient initBrowser() rejection clears cached promise so a retry succeeds without reconfiguring!
    let attempts = 0
    browserMod.configureBrowserWasm(async () => {{
      attempts += 1
      if (attempts === 1) throw new Error('transient fetch failure')
      return {{ default: async () => {{}}, policyEvaluate: () => 'from-retry' }}
    }})
    await assert.rejects(() => browserMod.initBrowser(), /transient fetch failure/)
    await browserMod.initBrowser()
    assert.equal(attempts, 2)
    assert.equal(browserMod.policyEvaluate('eval', '{{}}'), 'from-retry')
    // Fresh addon-free load: falls back to WASM when configured, or throws with original cause once when unset.
    delete require.cache[path.join(realOutDir, 'policy-native.js')]
    nativeAvailable = false
    nativeCalls = 0
    const policyNativeMissing = require(path.join(realOutDir, 'policy-native.js'))
    assert.equal(policyNativeMissing.policyEvaluate('eval', '{{}}'), 'from-retry')
    browserMod.configureBrowserWasm(async () => ({{ default: async () => {{}} }}))
    let caught = null
    try {{ policyNativeMissing.policyEvaluate('eval', '{{}}') }} catch (e) {{ caught = e }}
    assert.ok(caught && /await initBrowser\\(\\)/.test(caught.message), 'expected initBrowser guidance')
    assert.equal(caught.cause && caught.cause.message, 'mock missing native addon')
    assert.throws(() => policyNativeMissing.policyEvaluate('eval', '{{}}'), /await initBrowser\\(\\)/)
    assert.equal(nativeCalls, 1, 'failed require(./native) must be cached and not retried')
    Module._load = origLoad
  }}).catch((e) => {{ Module._load = origLoad; console.error(e); process.exit(1) }})
}} catch (e) {{ Module._load = origLoad; throw e }}
"""], check=True)

            # CI-1: verify src/browser.ts public wrapper exports match browserWrapperExpected with zero diff!
            subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const fs = require('node:fs')
const ts = require({json.dumps(str(ts_mod))})
const parity = require({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/scripts/check-native-parity.cjs'))})
const src = ts.createSourceFile({json.dumps(str(browser_ts))}, fs.readFileSync({json.dumps(str(browser_ts))}, 'utf8'), ts.ScriptTarget.Latest, true)
const browserPublic = parity.exportedSurface(src, {{ publicOnly: true }})
const diffs = parity.compareSurface('src/browser.ts public browser wrapper', browserPublic, parity.browserWrapperExpected, 'wrapper', 'browser wrapper allowlist')
assert.deepEqual(diffs, [], 'browser wrapper allowlist drifted: ' + diffs.join('; '))
"""], env=dict(os.environ, NODE_PATH=str(ts_mod.parent)), check=True)

            # L13: check-native-parity.cjs Rust parser ignores comments, string literals, and #[cfg(test)] modules.
            subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const parity = require({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/scripts/check-native-parity.cjs'))})
const sample = `
// pub fn commented_out() {{}}
/* pub fn block_commented() {{ /* nested */ }} */
const STR: &str = "pub fn inside_string() {{}}";
#[napi(
  js_name = "realFn" // ] fake closing bracket in comment
)]
pub async fn real_fn() {{}}
#[cfg(test)]
mod tests {{
  #[napi]
  pub fn test_only_fn() {{}}
}}
`
const cleaned = parity.stripRustCommentsAndStrings(sample)
assert.ok(!cleaned.includes('commented_out'))
assert.ok(!cleaned.includes('block_commented'))
assert.ok(!cleaned.includes('inside_string'))
const surface = {{ values: new Set(), classes: new Map() }}
parity.parseRustBindingSource(sample, 'napi', surface)
assert.deepEqual([...surface.values], ['realFn'])
assert.ok(!surface.values.has('testOnlyFn'))
"""], env=dict(os.environ, NODE_PATH=str(ts_mod.parent)), check=True)

    def test_verify_ts_native_turn_lock_fallback_and_candidate_selection(self) -> None:
        # L8 (all 6 PQ entrypoints), M16 (Mach-O LC_RPATH), L18 (no SIGPIPE), L19 (elf expect_pq), L14/M17 (release_archive helpers).
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); mock_bin = root / "bin"; mock_bin.mkdir(); (root / "ts-native-out").mkdir()
            rel_en, rel_dis = "ts-native-out/bittensor_sdk.darwin-arm64.js", "ts-native-out/bittensor_sdk.darwin-x64.js"
            rel_en_stub = "ts-native-out/bittensor_sdk.stub-pq.js"
            rel_en_partial = "ts-native-out/bittensor_sdk.partial-pq.js"
            (root / rel_en).write_text(
                "module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => true,"
                " migrateProof: async (s) => { if (s.length !== 32) throw new Error('[BITTENSOR_CORE:CRYPTO] mini secret must be 32 bytes'); return Buffer.alloc(1) },"
                " proveMnemonicMigration: async (_m, _pq, _k, g) => { if (g.length !== 32) throw new Error('[BITTENSOR_CORE:CRYPTO] address must be 32 bytes'); return Buffer.alloc(1) },"
                " proveLedgerMigration: async (s) => { if (s.length !== 64) throw new Error('[BITTENSOR_CORE:CRYPTO] BIP39 seed must be 64 bytes'); return Buffer.alloc(1) },"
                " proveEvmMigration: async (s) => { if (s.length !== 64) throw new Error('[BITTENSOR_CORE:CRYPTO] BIP39 seed must be 64 bytes'); return Buffer.alloc(1) },"
                " proveLedgerMnemonicMigration: async (_m, _p, a) => { if (a.length !== 32) throw new Error('[BITTENSOR_CORE:CRYPTO] address must be 32 bytes'); return Buffer.alloc(1) },"
                " proveEvmMnemonicMigration: async (_m, _p, a) => { if (a.length !== 20) throw new Error('[BITTENSOR_CORE:CRYPTO] H160 address must be 20 bytes'); return Buffer.alloc(1) } }\n"
            )
            (root / rel_en_partial).write_text(
                "const base = require('./bittensor_sdk.darwin-arm64.js');\n"
                "module.exports = { ...base, proveEvmMnemonicMigration: async () => { throw new Error('[BITTENSOR_CORE:CRYPTO] PQ migration proving is unavailable on this platform') } }\n"
            )
            (root / rel_en_stub).write_text("const stub = () => async () => { throw new Error('[BITTENSOR_CORE:CRYPTO] PQ migration proving is unavailable on this platform') }; module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => true, migrateProof: stub(), proveMnemonicMigration: stub(), proveLedgerMigration: stub(), proveEvmMigration: stub(), proveLedgerMnemonicMigration: stub(), proveEvmMnemonicMigration: stub() }\n")
            (root / rel_dis).write_text("const r = (n) => async () => { throw new Error('[BITTENSOR_CORE:CRYPTO] ' + n) }; module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => false, migrateProof: r('m'), proveMnemonicMigration: r('mn'), proveLedgerMigration: r('l'), proveEvmMigration: r('e'), proveLedgerMnemonicMigration: r('lm'), proveEvmMnemonicMigration: r('em') }\n")
            cargo_id = "/Users/runner/work/subtensor/target/aarch64-apple-darwin/release/deps/libbittensor_ts_native.dylib"
            for name, body in {
                "file": '#!/bin/sh\necho "$1: ${MOCK_FILE_TYPE:-Mach-O 64-bit dynamically linked shared library ${MOCK_ARCH:-arm64}}"\n',
                "lipo": '#!/bin/sh\n[ "$1" = "-archs" ] && echo "${MOCK_ARCH:-arm64}" || echo "Non-fat file: $2 is architecture: ${MOCK_ARCH:-arm64}"\n',
                # L13 + M16: emit 50,000 filler lines in `otool -l` + optional LC_RPATH load command!
                "otool": f'#!{sys.executable}\nimport os, sys\na, f = sys.argv[1], sys.argv[2]\nif a == "-D": print(f"{{f}}:\\n{cargo_id}")\nelif a == "-L": print(f"{{f}}:\\n\\t{cargo_id} (compatibility)\\n\\t/usr/lib/libSystem.B.dylib (compatibility)\\n\\t{{os.environ.get(\'MOCK_EXTRA_DYLIB\', \'/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation\')}} (compatibility)")\nelse:\n    rpath = "cmd LC_RPATH\\n  path /tmp/build-host (offset 12)\\n" if os.environ.get("MOCK_LC_RPATH") else ""\n    print(f"{{rpath}}cmd LC_BUILD_VERSION\\n  minos {{os.environ.get(\'MOCK_MINOS\', \'11.0\')}}\\n" + "  filler 0\\n" * 50000)\n',
                # L18: emit 50000 lines after _napi_register_module_v1 to trigger SIGPIPE if piped directly to grep -q.
                "nm": f'#!{sys.executable}\nprint("0000000000001000 T _napi_register_module_v1")\nprint("0000000000002000 T _filler\\n" * 50000)\n',
                "ldd": '#!/bin/sh\necho "libc.so.6 => /lib64/libc.so.6"\n',
                "readelf": '#!/bin/sh\nif [ "$1" = "-h" ]; then\n  printf "ELF Header:\\n  Machine:                           %s\\n" "${MOCK_ELF_MACHINE:-Advanced Micro Devices X86-64}"\n  exit 0\nfi\nprintf " 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\\n 0x0000000000000001 (NEEDED) Shared library: [libstdc++.so.6]\\n"\n[ -z "${MOCK_RPATH_TAG:-}" ] || printf " 0x000000000000001d (%s) Library runpath: [/tmp/build-host]\\n" "$MOCK_RPATH_TAG"\n',
                "objdump": '#!/bin/sh\nprintf "00000000 DF *UND* 0 GLIBC_2.17 memcpy\\n00000000 DF *UND* 0 ${MOCK_CXX_SYM:-GLIBCXX_3.4.19} _Zfoo\\n"\n[ -n "${MOCK_NO_NAPI_SYM:-}" ] || printf "0000000000001000 g    DF .text\\t0000000000000020  Base        napi_register_module_v1\\n"\n',
                "rustup": '#!/bin/sh\necho "RUSTUP:$*"\n',
            }.items():
                p = mock_bin / name; p.write_text(body); p.chmod(0o755)
            env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}")
            pq_h = str(REPO_ROOT / "sdk/bittensor-ts/scripts/check-pq-prover-disabled.cjs")
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "true"], cwd=root, env=env, check=True, capture_output=True)
            # L1 + L8: enabled-PQ build whose ANY of the 6 PQ entrypoints hits disabled stub MUST fail!
            for bad_pq in (rel_en_stub, rel_en_partial):
                res_stub = subprocess.run(["node", pq_h, str(root / bad_pq), "true"], capture_output=True, text=True)
                self.assertNotEqual(res_stub.returncode, 0, msg=f"expected fail for {bad_pq}")
            # M16: Mach-O verification rejects embedded LC_RPATH load commands.
            res_lcrpath = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_LC_RPATH="1"), capture_output=True, text=True)
            self.assertNotEqual(res_lcrpath.returncode, 0); self.assertIn("LC_RPATH", res_lcrpath.stdout + res_lcrpath.stderr)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_MINOS="11.0.0"), check=True, capture_output=True)
            for bad_minos in ("11.0.1", "not-a-ver"):
                res_hi = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_MINOS=bad_minos), capture_output=True, text=True)
                self.assertNotEqual(res_hi.returncode, 0)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_dis, "x86_64", "11.0", "false", pq_h, "true"], cwd=root, env=dict(env, MOCK_ARCH="x86_64"), check=True, capture_output=True)
            for bad in ("@rpath/libfoo.dylib", "@loader_path/libfoo.dylib", "/tmp/evil.dylib"):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_EXTRA_DYLIB=bad), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0); self.assertIn("outside macOS system allowlist", res.stdout + res.stderr)
            # L19 + L-3: ELF mode verifies ELF format, readelf -h Machine, napi_register_module_v1, and expect_pq.
            elf_env = dict(env, MOCK_FILE_TYPE="ELF 64-bit LSB shared object, x86-64")
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_en, "Advanced Micro Devices X86-64", "2.17", "3.4.19", "1.3.7", "true", pq_h, "true"], cwd=root, env=elf_env, check=True, capture_output=True)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_dis, "Advanced Micro Devices X86-64", "2.17", "3.4.19", "1.3.7", "false", pq_h, "true"], cwd=root, env=elf_env, check=True, capture_output=True)
            for label, extra_env, needle in (
                ("non-ELF file", {"MOCK_FILE_TYPE": "ASCII text"}, "is not an ELF binary"),
                ("wrong ELF Machine", {"MOCK_ELF_MACHINE": "AArch64"}, "unexpected ELF Machine"),
                ("missing napi_register_module_v1", {"MOCK_NO_NAPI_SYM": "1"}, "does not export napi_register_module_v1"),
                ("high GLIBCXX", {"MOCK_CXX_SYM": "GLIBCXX_3.4.30"}, "exceeding floor"),
                ("GLIBC_PRIVATE", {"MOCK_CXX_SYM": "GLIBC_PRIVATE"}, "GLIBC_PRIVATE"),
                ("DT_RPATH", {"MOCK_RPATH_TAG": "RPATH"}, "DT_RPATH/DT_RUNPATH"),
                ("DT_RUNPATH", {"MOCK_RPATH_TAG": "RUNPATH"}, "DT_RPATH/DT_RUNPATH"),
            ):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_en, "Advanced Micro Devices X86-64", "2.17", "3.4.19", "1.3.7", "true", pq_h, "false"], cwd=root, env=dict(elf_env, **extra_env), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0, msg=f"expected ELF fail for {label}")
                self.assertIn(needle, res.stdout + res.stderr, msg=f"missing needle for {label}")
            # L3: install-rust-toolchain.sh parses bare & quoted TOML via tomllib/tomli and fails closed if absent (no regex fallback).
            tc_file = root / "rust-toolchain.toml"
            tc_file.write_text("[toolchain]\nchannel = '1.88.0' # pinned\n")
            tc_out = subprocess.check_output([str(SCRIPTS_DIR / "install-rust-toolchain.sh"), "--override-only", "--toolchain-file", str(tc_file)], env=env, text=True)
            self.assertIn("RUSTUP:override set 1.88.0", tc_out)
            tc_quoted = root / "rust-toolchain-quoted.toml"
            tc_quoted.write_text('["toolchain"]\n"channel" = "1.88.0" # quoted\n')
            tc_qout = subprocess.check_output([str(SCRIPTS_DIR / "install-rust-toolchain.sh"), "--override-only", "--toolchain-file", str(tc_quoted)], env=env, text=True)
            self.assertIn("RUSTUP:override set 1.88.0", tc_qout)
            no_tomllib_bin = root / "no-tomllib-bin"; no_tomllib_bin.mkdir()
            (no_tomllib_bin / "python3").write_text(f"""#!{sys.executable}
import builtins, sys
orig = builtins.__import__
def block(name, *a, **kw):
    if name in ("tomllib", "tomli"): raise ModuleNotFoundError("blocked " + name)
    return orig(name, *a, **kw)
builtins.__import__ = block
if len(sys.argv) >= 2 and sys.argv[1] == "-":
    code, sys.argv = sys.stdin.read(), sys.argv[1:]
    exec(compile(code, "<stdin>", "exec"), {{"__name__": "__main__"}})
elif len(sys.argv) >= 3 and sys.argv[1] == "-c":
    code, sys.argv = sys.argv[2], ["-c", *sys.argv[3:]]
    exec(compile(code, "<string>", "exec"), {{"__name__": "__main__"}})
else:
    sys.exit("unexpected python3 args: " + str(sys.argv))
""")
            (no_tomllib_bin / "python3").chmod(0o755)
            res_notoml = subprocess.run(
                [str(SCRIPTS_DIR / "install-rust-toolchain.sh"), "--override-only", "--toolchain-file", str(tc_file)],
                env=dict(env, PATH=f"{no_tomllib_bin}:{env['PATH']}"), capture_output=True, text=True,
            )
            self.assertNotEqual(res_notoml.returncode, 0)

            # M3 + M7: strict PEP 600 / manylinux2014 / macosx wheel tag classifier rejects spoofed tags
            # AND glibc floors above wheel build policy (x86_64 <= 2.17, aarch64 <= 2.28).
            self.assertEqual(release_archive.core_platform("bittensor_core-1.0.0-cp310-abi3-manylinux_2_17_x86_64.manylinux2014_x86_64.whl", "1.0.0"), "linux-x86_64")
            self.assertEqual(release_archive.core_platform("bittensor_core-1.0.0-cp310-abi3-manylinux_2_28_aarch64.whl", "1.0.0"), "linux-aarch64")
            self.assertEqual(release_archive.core_platform("bittensor_core-1.0.0-cp310-abi3-macosx_11_0_arm64.whl", "1.0.0"), "macos-arm64")
            self.assertEqual(release_archive.core_platform("bittensor_core-1.0.0-cp310-abi3-macosx_11_0_x86_64.whl", "1.0.0"), "macos-x86_64")
            for spoof_whl in (
                "bittensor_core-1.0.0-cp310-abi3-notmanylinux_x86_64.whl",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_2_17_x86_64.evil_x86_64.whl",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_2_17_aarch64.manylinux2014_x86_64.whl",
                "bittensor_core-1.0.0-cp310-abi3-macosx_11_0_arm64.evil.whl",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_2_28_x86_64.whl",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_2_35_x86_64.whl",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_2_35_aarch64.whl",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_3_0_aarch64.whl",
            ):
                self.assertIsNone(release_archive.core_platform(spoof_whl, "1.0.0"), msg=f"must reject spoofed/excess-glibc wheel {spoof_whl}")

            # H1 + L4 + L19: select-stable-dist.py --verify-build & --pin enforce exact SDK + core sdist + all 4 platform wheels.
            py_dist = root / "py-dist"; py_dist.mkdir()
            (py_dist / ".gitignore").write_text("*\n")
            py_expected = [
                "bittensor-1.0.0-py3-none-any.whl",
                "bittensor-1.0.0.tar.gz",
                "bittensor_core-1.0.0.tar.gz",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_2_17_x86_64.manylinux2014_x86_64.whl",
                "bittensor_core-1.0.0-cp310-abi3-manylinux_2_28_aarch64.whl",
                "bittensor_core-1.0.0-cp310-abi3-macosx_11_0_x86_64.whl",
                "bittensor_core-1.0.0-cp310-abi3-macosx_11_0_arm64.whl",
            ]
            for fn in py_expected:
                (py_dist / fn).write_bytes(f"bytes:{fn}".encode())
            subprocess.run([sys.executable, str(SCRIPTS_DIR / "select-stable-dist.py"), "--verify-build", "1.0.0", "1.0.0", str(py_dist)], check=True, capture_output=True)
            # Missing any of the 4 bittensor_core platform wheels MUST fail both --verify-build and --pin --sdk-version/--core-version!
            py_incomplete = root / "py-incomplete"; shutil.copytree(py_dist, py_incomplete)
            (py_incomplete / "bittensor_core-1.0.0-cp310-abi3-macosx_11_0_arm64.whl").unlink()
            res_inc_vb = subprocess.run([sys.executable, str(SCRIPTS_DIR / "select-stable-dist.py"), "--verify-build", "1.0.0", "1.0.0", str(py_incomplete)], capture_output=True, text=True)
            self.assertNotEqual(res_inc_vb.returncode, 0); self.assertIn("macos-arm64", res_inc_vb.stderr)
            res_inc_pin = subprocess.run([sys.executable, str(SCRIPTS_DIR / "select-stable-dist.py"), "--pin", str(py_incomplete), "--sdk-version", "1.0.0", "--core-version", "1.0.0"], capture_output=True, text=True)
            self.assertNotEqual(res_inc_pin.returncode, 0); self.assertIn("macos-arm64", res_inc_pin.stderr)
            sums_sha = subprocess.check_output([sys.executable, str(SCRIPTS_DIR / "select-stable-dist.py"), "--pin", str(py_dist), "--sdk-version", "1.0.0", "--core-version", "1.0.0"], text=True).strip()
            self.assertRegex(sums_sha, r"^[0-9a-f]{64}$")
            self.assertFalse((py_dist / ".gitignore").exists())
            self.assertTrue((py_dist / "SHA256SUMS").is_file())
            # Simulate actions/upload-artifact v4 (copies only non-hidden files).
            py_dl = root / "py-dl"; py_dl.mkdir()
            for item in py_dist.iterdir():
                if not item.name.startswith("."):
                    shutil.copy2(item, py_dl / item.name)
            subprocess.run([sys.executable, str(SCRIPTS_DIR / "select-stable-dist.py"), "--verify", str(py_dl), sums_sha], check=True, capture_output=True)
            self.assertFalse((py_dl / "SHA256SUMS").exists())
            # Dropping a wheel, tampering bytes, or adding an unexpected file MUST fail --verify!
            for mut_kind in ("drop", "tamper", "extra"):
                bad_dl = root / f"py-bad-{mut_kind}"; bad_dl.mkdir()
                for item in py_dist.iterdir():
                    shutil.copy2(item, bad_dl / item.name)
                if mut_kind == "drop": (bad_dl / "bittensor-1.0.0-py3-none-any.whl").unlink()
                elif mut_kind == "tamper": (bad_dl / "bittensor-1.0.0.tar.gz").write_bytes(b"tampered")
                else: (bad_dl / "extra.whl").write_bytes(b"extra")
                self.assertNotEqual(subprocess.run([sys.executable, str(SCRIPTS_DIR / "select-stable-dist.py"), "--verify", str(bad_dl), sums_sha], capture_output=True).returncode, 0)

        # Workflow structural invariants (H3, M1, M2, M4, M8, M10-M13, L10, L18-L20, L23).
        wf_dir = REPO_ROOT / ".github" / "workflows"
        wf_jobs = {f: yaml.safe_load((wf_dir / f).read_text())["jobs"] for f in ("release-train.yml", "build-ts-native.yml", "publish-ts-stable.yml", "publish-python-stable.yml", "watch-mainnet-release.yml")}
        for f, jobs in wf_jobs.items():
            for jname, job in jobs.items():
                conc = job.get("concurrency")
                grp = conc.get("group") if isinstance(conc, dict) else conc
                self.assertNotEqual(grp, "stable-ts-npm", f"{f}:{jname} must not use single-slot stable-ts-npm concurrency group")
        for wf_name in ("build-ts-native.yml", "build-core-wheels.yml"):
            self.assertNotIn("quay.io/pypa/manylinux", (wf_dir / wf_name).read_text())
        self.assertIn("run-in-manylinux.sh\" --print-image", (wf_dir / "build-core-wheels.yml").read_text())
        self.assertIn("--verify-manifest-attestation", (wf_dir / "release-train.yml").read_text())
        # H3 + H4 + H5 + L18 + L23 + L25: shared build-python-sdk-dist action preserves & runs
        # prepare-sdk-dist.py from tooling-ref ($RUNNER_TEMP), isolates untrusted builds from OIDC
        # environments, attest-dist-file attests SHA256SUMS/manifest.json, and publish-python-on-enactment
        # holds actions:read with JOB_DEADLINE + dedicated dispatch-python-watcher-fallback.
        py_build_action = (REPO_ROOT / ".github/actions/build-python-sdk-dist/action.yml").read_text()
        self.assertIn(".github/scripts/prepare-sdk-dist.py", py_build_action)
        self.assertIn('python3 "$RUNNER_TEMP/prepare-sdk-dist.py"', py_build_action)
        self.assertNotIn("python3 .github/scripts/prepare-sdk-dist.py", py_build_action)
        self.assertIn("select-stable-dist.py\" --verify-build", py_build_action)
        self.assertIn("select-stable-dist.py\" --pin dist", py_build_action)
        # L25: dead check-python-release.py copy removed from build-ts-dist/action.yml; stale docstring & double validate fixed.
        self.assertNotIn("check-python-release.py", (REPO_ROOT / ".github/actions/build-ts-dist/action.yml").read_text())
        self.assertIn("release_archive.py", (REPO_ROOT / ".github/actions/build-ts-native-leg/action.yml").read_text())
        self.assertEqual((SCRIPTS_DIR / "publish-ts-npm.cjs").read_text().count("validatePublishArgs("), 1)
        # L17 + L18: shared composite actions fetch-train-runtime & attest-dist-file.
        attest_action = (REPO_ROOT / ".github/actions/attest-dist-file/action.yml").read_text()
        self.assertIn("actions/attest-build-provenance", attest_action)
        fetch_rt_action = (REPO_ROOT / ".github/actions/fetch-train-runtime/action.yml").read_text()
        self.assertIn("check-train-runtime.sh", fetch_rt_action)
        for wf_name, build_jid, pub_jid in (
            ("release-train.yml", "build-sdk-rc", "publish-sdk-rc"),
            ("watch-mainnet-release.yml", "build-python-sdk", "publish-sdk"),
            ("publish-python-stable.yml", "build-sdk", "publish"),
        ):
            b_job = wf_jobs[wf_name][build_jid]
            p_job = wf_jobs[wf_name][pub_jid]
            self.assertNotIn("environment", b_job)
            self.assertNotEqual((b_job.get("permissions") or {}).get("id-token"), "write")
            self.assertIn(build_jid, p_job["needs"])
            b_yaml = yaml.dump(b_job)
            p_runs = "\n".join(s.get("run", "") for s in p_job["steps"])
            for forbidden in ("uv build", "prepare-sdk-dist.py", "check-sdk-core-floor.sh"):
                self.assertNotIn(forbidden, p_runs, f"{wf_name}:{pub_jid} must not run {forbidden}")
            self.assertTrue("select-stable-dist.py" in b_yaml or "build-python-sdk-dist" in b_yaml)
            self.assertIn("select-stable-dist.py --verify dist", p_runs)
        # M9: build-sdk-rc uses prepare-sdk-dist.py instead of raw sed.
        rc_py_runs = "\n".join(s.get("run", "") for s in wf_jobs["release-train.yml"]["build-sdk-rc"]["steps"])
        self.assertIn("prepare-sdk-dist.py", rc_py_runs)
        self.assertNotIn("sed -i", rc_py_runs)
        # H3 + H5 + M6 + L18 + L25: release-train.yml & publish-python-stable.yml use attest-dist-file,
        # publish-python-on-enactment drops actions:write and bounds wait_for_run_job/wait-pypi-release.sh by JOB_DEADLINE.
        self.assertIn("attest-python-stable", wf_jobs["release-train.yml"])
        self.assertIn("./.github/actions/attest-dist-file", yaml.dump(wf_jobs["release-train.yml"]["attest-python-stable"]))
        self.assertIn("./.github/actions/attest-dist-file", yaml.dump(wf_jobs["release-train.yml"]["attest-ts-stable"]))
        self.assertIn("./.github/actions/attest-dist-file", yaml.dump(wf_jobs["publish-python-stable.yml"]["attest-sdk"]))
        pub_py_enact = wf_jobs["release-train.yml"]["publish-python-on-enactment"]
        self.assertEqual(pub_py_enact["permissions"].get("attestations"), "read")
        self.assertEqual(pub_py_enact["permissions"].get("actions"), "read")
        self.assertIn("live", pub_py_enact["outputs"])
        self.assertIn("skipped_build", pub_py_enact["outputs"])
        pub_py_steps = {s.get("id") or s.get("name"): s for s in pub_py_enact["steps"]}
        self.assertEqual(pub_py_steps["wait"]["env"]["WAIT_MINUTES"], "320")
        pub_py_runs = "\n".join(s.get("run", "") for s in pub_py_enact["steps"])
        self.assertIn("--deadline \"$JOB_DEADLINE\"", pub_py_steps["state"]["run"])
        self.assertIn("wait_for_run_job \"$TS_TRAIN_PYTHON_ATTEST_JOB\" \"$PY_TRAIN_UPSTREAM_PREFIXES\" \"$poll_deadline\"", pub_py_runs)
        self.assertIn("skipped_build=true", pub_py_steps["build_check"]["run"])
        self.assertIn("--verify-file-attestation dist/SHA256SUMS", pub_py_runs)
        self.assertIn("select-stable-dist.py --verify dist", pub_py_runs)
        self.assertIn("wait-pypi-release.sh", pub_py_runs)
        # H-1: publish-python-on-enactment outputs.uploaded is set ONLY after verify_pypi succeeds,
        # and announce-python explicitly gates on skipped_build != 'true' + announce-python-stable concurrency.
        self.assertEqual(pub_py_enact["outputs"]["uploaded"], "${{ steps.verify_pypi.outputs.uploaded == 'true' }}")
        self.assertIn("verify_pypi", pub_py_steps)
        self.assertIn("JOB_DEADLINE", yaml.dump(pub_py_steps["verify_pypi"]))
        self.assertIn("uploaded=true", pub_py_steps["verify_pypi"]["run"])
        ann_py = wf_jobs["release-train.yml"]["announce-python"]
        self.assertIn("needs.publish-python-on-enactment.outputs.skipped_build != 'true'", ann_py["if"])
        self.assertEqual(ann_py["concurrency"]["group"], "announce-python-stable")
        self.assertNotIn("workflow run", pub_py_runs)
        self.assertNotIn("--workflow-run", pub_py_runs)
        # M9: single coalesced dispatch-watcher-fallback replaces separate Python/TS fallback jobs.
        self.assertNotIn("dispatch-python-watcher-fallback", wf_jobs["release-train.yml"])
        self.assertNotIn("dispatch-ts-watcher-fallback", wf_jobs["release-train.yml"])
        fb_dispatch_job = wf_jobs["release-train.yml"]["dispatch-watcher-fallback"]
        self.assertEqual(fb_dispatch_job["needs"], ["build", "publish-python-on-enactment", "publish-ts-on-enactment"])
        self.assertEqual(fb_dispatch_job["permissions"], {"contents": "read", "actions": "write"})
        self.assertNotIn("environment", fb_dispatch_job)
        self.assertIn("needs.publish-python-on-enactment.result == 'cancelled'", fb_dispatch_job["if"])
        self.assertIn("needs.publish-ts-on-enactment.result == 'cancelled'", fb_dispatch_job["if"])
        fb_runs = "\n".join(s.get("run", "") for s in fb_dispatch_job["steps"])
        self.assertIn("-f retry_target=all -f force_ts_retry=true -f target_sha=\"$GITHUB_SHA\" -f target_spec=\"$SPEC\"", fb_runs)
        self.assertIn("-f retry_target=python -f target_sha=\"$GITHUB_SHA\" -f target_spec=\"$SPEC\"", fb_runs)
        self.assertIn("-f retry_target=ts -f force_ts_retry=true -f target_sha=\"$GITHUB_SHA\" -f target_spec=\"$SPEC\"", fb_runs)
        self.assertIn("-f finalize_only=true", fb_runs)
        self.assertIn("--workflow-run watch-mainnet-release.yml", fb_runs)
        self.assertNotIn("--gh-retry workflow run", fb_runs)
        self.assertIn("attest-sdk", wf_jobs["publish-python-stable.yml"])
        pub_py_stable = wf_jobs["publish-python-stable.yml"]["publish"]
        self.assertIn("attest-sdk", pub_py_stable["needs"])
        self.assertEqual(pub_py_stable["permissions"].get("attestations"), "read")
        pub_py_stable_runs = "\n".join(s.get("run", "") for s in pub_py_stable["steps"])
        self.assertIn("--verify-file-attestation dist/SHA256SUMS", pub_py_stable_runs)
        self.assertIn("wait-pypi-release.sh", pub_py_stable_runs)
        watch_py_steps = [s.get("name", "") for s in wf_jobs["watch-mainnet-release.yml"]["publish-sdk"]["steps"]]
        self.assertIn("wait-pypi-release.sh", "\n".join(s.get("run", "") for s in wf_jobs["watch-mainnet-release.yml"]["publish-sdk"]["steps"]))
        # M18: watch-mainnet-release publish-sdk re-verifies exact enacted runtime right before uv publish.
        self.assertIn("Recheck that mainnet still runs this runtime", watch_py_steps)
        self.assertLess(watch_py_steps.index("Generate PEP 740 attestations"), watch_py_steps.index("Recheck that mainnet still runs this runtime"))
        self.assertLess(watch_py_steps.index("Recheck that mainnet still runs this runtime"), watch_py_steps.index("Publish to PyPI"))
        for wf_name, bjid in (("release-train.yml", "build-sdk-stable"), ("watch-mainnet-release.yml", "build-python-sdk"), ("publish-python-stable.yml", "build-sdk")):
            self.assertIn("./.github/actions/build-python-sdk-dist", yaml.dump(wf_jobs[wf_name][bjid]))
        # H1 + H5 + M2 + M12 + M13 + L6 + L9 + L10 + L16 + L17 + L23: release-train RC pre-publish testnet runtime recheck,
        # consumer smoke test on relabeled RC tarballs (L6), shared fetch-train-runtime (L17) & check-testnet-exact-runtime.sh (L16),
        # coalesced least-privilege single-shot fallback dispatch (H5, M9), and JOB_DEADLINE across all publishers.
        self.assertNotIn("exact_runtime_match", wf_jobs["release-train.yml"]["check-testnet"].get("outputs") or {})
        self.assertNotIn("download-artifact", yaml.dump(wf_jobs["release-train.yml"]["check-testnet"]))
        rc_rt_job = wf_jobs["release-train.yml"]["check-testnet-rc-runtime"]
        self.assertIn("exact_runtime_match", rc_rt_job["outputs"])
        self.assertIn("needs.stable-ts-plan.outputs.rc_needed == 'true'", rc_rt_job["if"])
        self.assertIn("check-testnet-exact-runtime.sh", "\n".join(s.get("run", "") for s in rc_rt_job["steps"]))
        relabel_job = wf_jobs["release-train.yml"]["relabel-ts-rc"]
        self.assertIn("needs.check-testnet-rc-runtime.outputs.exact_runtime_match == 'true'", relabel_job["if"])
        relabel_runs = "\n".join(s.get("run", "") for s in relabel_job["steps"])
        self.assertIn("smoke-test-ts-tarballs.cjs", relabel_runs)
        # M-2 + L-4: relabel-ts-rc pins manifest_sha256 BEFORE smoke-test-ts-tarballs.cjs via release_archive.py!
        self.assertIn("release_archive.py digest-file sha256 rc-ts-dist/manifest.json", relabel_runs)
        self.assertLess(relabel_runs.index("manifest_sha256=$("), relabel_runs.index("smoke-test-ts-tarballs.cjs"))
        # M-3: propose-mainnet uses shared gh-api-retry.sh tag/release helpers (no 2>/dev/null tag/release calls).
        propose_runs = "\n".join(s.get("run", "") for s in wf_jobs["release-train.yml"]["propose-mainnet"]["steps"])
        self.assertIn("gh_resolve_lightweight_tag", propose_runs)
        self.assertIn("gh_verify_lightweight_tag", propose_runs)
        self.assertIn("gh_api_optional", propose_runs)
        self.assertNotIn('gh api "$tag_ref" 2>/dev/null', propose_runs)
        self.assertNotIn('releases/tags/$tag" 2>/dev/null', propose_runs)
        self.assertIn("rc_check_error", wf_jobs["release-train.yml"]["stable-ts-plan"]["outputs"])
        self.assertIn("rc_version", wf_jobs["release-train.yml"]["stable-ts-plan"]["outputs"])
        self.assertIn("report-ts-rc-error", wf_jobs["release-train.yml"])
        self.assertEqual(wf_jobs["release-train.yml"]["report-ts-rc-error"]["needs"], ["stable-ts-plan"])
        pub_ts_rc = wf_jobs["release-train.yml"]["publish-ts-rc"]
        self.assertEqual(pub_ts_rc["concurrency"].get("queue"), "max")
        self.assertIn("build", pub_ts_rc["needs"])
        pub_ts_rc_runs = "\n".join(s.get("run", "") for s in pub_ts_rc["steps"])
        self.assertIn("./.github/actions/fetch-train-runtime", yaml.dump(pub_ts_rc))
        self.assertIn("check-testnet-exact-runtime.sh", pub_ts_rc_runs)
        self.assertIn("JOB_DEADLINE", yaml.dump(pub_ts_rc))
        pub_ts_enact = wf_jobs["release-train.yml"]["publish-ts-on-enactment"]
        self.assertEqual(pub_ts_enact["permissions"].get("actions"), "read")
        enact_steps = {s.get("id") or s.get("name"): s for s in pub_ts_enact["steps"]}
        self.assertEqual(enact_steps["wait"]["env"]["WAIT_MINUTES"], "310")
        self.assertIn("JOB_DEADLINE - 18 * 60", enact_steps["build_check"]["run"])
        self.assertIn("--deadline \"$JOB_DEADLINE\"", enact_steps["state"]["run"])
        self.assertIn("timeout \"$rem\"", enact_steps["state"]["run"])
        self.assertIn("timeout \"$rem\" .github/scripts/gh-api-retry.sh --ensure-python-modules cryptography", enact_steps["state"]["run"])
        self.assertIn("wait_for_run_job", enact_steps["build_check"]["run"])
        self.assertEqual(enact_steps["attest"]["env"].get("GH_API_DEADLINE"), "${{ steps.budget.outputs.job_deadline }}")
        self.assertIn("--check-ts-complete", enact_steps["state"]["run"])
        self.assertIn("JOB_DEADLINE", yaml.dump(enact_steps["Acquire npm publish turn"]))
        self.assertIn("JOB_DEADLINE", yaml.dump(wf_jobs["publish-ts-stable.yml"]["publish"]))
        self.assertIn("--rc-version", "\n".join(s.get("run", "") for s in wf_jobs["release-train.yml"]["stable-ts-plan"]["steps"]))
        self.assertIn("--rc-version", pub_ts_rc_runs)
        # H1 + M1 + M4 + M5 + M6 + M8 + M10 + M11 + M13 + L2 + L3 + L16 + L19: watch-mainnet-release uses
        # bounded downloads (no raw unzip -o or unbounded release download), gh_resolve_lightweight_tag /
        # gh_verify_lightweight_tag (L2), target_commitish validation on all releases including prereleases (M6),
        # pre-download --check-release-assets size caps (L16), and post_turn --expected-manifest (M4).
        watch_raw = (wf_dir / "watch-mainnet-release.yml").read_text()
        self.assertNotIn("unzip -o", watch_raw)
        self.assertNotIn("/zip\" > artifact.zip", watch_raw)
        self.assertGreaterEqual(watch_raw.count("--download-bounded"), 2)
        self.assertIn("release_archive.py extract-zip artifact.zip wasm --allow-dirs", watch_raw)
        self.assertIn("verify-release-artifact.py --check-release-assets", watch_raw)
        self.assertIn("verify-release-artifact.py --release-dir", watch_raw)
        self.assertIn("gh_download_bounded", watch_raw)
        self.assertNotIn("gh_retry release download", watch_raw)
        self.assertIn("gh_resolve_lightweight_tag", watch_raw)
        self.assertIn("gh_verify_lightweight_tag", watch_raw)
        self.assertLess(watch_raw.index("release target $target_sha does not match tag $release_sha"), watch_raw.index('if [ "$is_draft" = false ] && [ "$is_prerelease" = false ]'))
        self.assertIn("--expected-manifest ts-dist/manifest.json", watch_raw)
        # L-2: ts-attest-cache key includes ts-watcher-fallback-state.sh and gh-api-retry.sh.
        expected_cache_prefix = "ts-npm-verify-v2-${{ hashFiles('.github/scripts/check-ts-release.py', '.github/scripts/release_archive.py', '.github/scripts/ts-targets.json', '.github/scripts/ts-watcher-fallback-state.sh', '.github/scripts/gh-api-retry.sh') }}-"
        self.assertGreaterEqual(watch_raw.count(expected_cache_prefix), 3)
        # L-14: announce-python in watch-mainnet-release.yml & retry_announce in publish-python-stable.yml
        # use announce-python-stable instead of sharing stable-python-pypi with uploads.
        self.assertEqual(wf_jobs["watch-mainnet-release.yml"]["announce-python"]["concurrency"]["group"], "announce-python-stable")
        self.assertIn("announce-python-stable", wf_jobs["publish-python-stable.yml"]["publish"]["concurrency"]["group"])
        # L-13: publish-python-stable.yml & announce-release.sh use paginated commit-status lookup.
        pub_py_stable_raw = (wf_dir / "publish-python-stable.yml").read_text()
        self.assertNotIn("/commits/${sha}/status", pub_py_stable_raw)
        self.assertNotIn("/commits/${RELEASE_SHA}/status", pub_py_stable_raw)
        self.assertGreaterEqual(pub_py_stable_raw.count("--commit-status-state"), 2)
        self.assertIn("gh_commit_status_state", (SCRIPTS_DIR / "announce-release.sh").read_text())
        self.assertEqual(wf_jobs["watch-mainnet-release.yml"]["check-python-notes"]["if"], "needs.check.outputs.python_trigger != 'none'")
        self.assertIn("needs.check.outputs.promote_release == 'true'", wf_jobs["watch-mainnet-release.yml"]["release"]["if"])
        self.assertIn("python_trigger == 'on_finalize'", wf_jobs["watch-mainnet-release.yml"]["build-core"]["if"])
        self.assertIn("ts_mode == 'build'", wf_jobs["watch-mainnet-release.yml"]["build-ts-native"]["if"])
        self.assertIn("ts_mode == 'reuse'", wf_jobs["watch-mainnet-release.yml"]["publish-ts"]["if"])
        check_runs = "\n".join(s.get("run", "") for s in wf_jobs["watch-mainnet-release.yml"]["check"]["steps"])
        rel_runs = "\n".join(s.get("run", "") for s in wf_jobs["watch-mainnet-release.yml"]["release"]["steps"])
        pub_ts_runs = "\n".join(s.get("run", "") for s in wf_jobs["watch-mainnet-release.yml"]["publish-ts"]["steps"])
        self.assertIn("emit_check_outputs()", check_runs)
        self.assertIn("if ! ensure_python_modules cryptography; then", check_runs)
        self.assertIn("watch-mainnet-plan.sh --scope", check_runs)
        self.assertIn("watch-mainnet-plan.sh --decide", check_runs)
        self.assertIn("PYTHON_AUTO_FALLBACK=", check_runs)
        # L-15c: watch-mainnet-release.yml evaluates Python + TS fallback in ONE ts-watcher-fallback-state.sh call.
        self.assertEqual(check_runs.count("ts-watcher-fallback-state.sh"), 1)
        self.assertIn('--target "$fb_targets_csv"', check_runs)
        self.assertIn("ts-attest-cache/attestations", check_runs)
        self.assertIn("ts-attest-cache/fallback/fallback-runs.json", check_runs)
        self.assertIn("--discover-ts-artifacts", check_runs)
        self.assertIn("gh_api_optional", check_runs)
        self.assertIn("gh_api_optional", rel_runs)
        self.assertNotIn('release_needed="$promote_release"', check_runs)
        save_cache_step = next(s for s in wf_jobs["watch-mainnet-release.yml"]["check"]["steps"] if s.get("name") == "Save npm attestation verification cache")
        self.assertIn("always() && !cancelled()", save_cache_step["if"])
        self.assertIn("TS_FALLBACK_CACHE_FILE=", check_runs)
        self.assertIn("check_ts_complete", check_runs)
        self.assertIn("--attestation-cache-dir", check_runs)
        self.assertNotIn("--attestation-cache-dir", pub_ts_runs)
        self.assertIn("JOB_DEADLINE", yaml.dump(wf_jobs["watch-mainnet-release.yml"]["publish-ts"]))
        # H1 + M3: execute standalone watch-mainnet-plan.sh directly (zero duplicated logic!), including
        # pre-promotion retry_target=ts (must preserve python on_finalize!), stale targeted TS dispatch
        # (must NOT promote release!), and a two-run concurrent losing-finalizer sequence.
        def run_plan(**env_vars: str) -> dict[str, str]:
            out = subprocess.check_output(
                [str(SCRIPTS_DIR / "watch-mainnet-plan.sh"), "--decide"],
                env=dict(os.environ, ENABLE_NPM_PUBLISH="true", **env_vars), text=True,
            )
            return dict(line.split("=", 1) for line in out.strip().splitlines())
        # 1. Pre-promotion dispatch with retry_target=python promotes & preserves TS on_finalize fallback.
        p1 = run_plan(EVENT_NAME="workflow_dispatch", FINALIZE_ONLY="false", RETRY_TARGET="python", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true")
        self.assertEqual((p1["promote_release"], p1["python_trigger"], p1["ts_trigger"], p1["verify_finalized_assets"]), ("true", "now", "on_finalize", "false"))
        # 2. Pre-promotion dispatch with retry_target=ts promotes & preserves Python on_finalize fallback (H1!).
        p2 = run_plan(EVENT_NAME="workflow_dispatch", FINALIZE_ONLY="false", RETRY_TARGET="ts", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true")
        self.assertEqual((p2["promote_release"], p2["python_in_scope"], p2["python_trigger"], p2["ts_trigger"]), ("true", "true", "on_finalize", "now"))
        # 3. Stale targeted TS-only dispatch while release_needed=true MUST preserve observed release_needed=true
        #    while keeping promote_release=false (M10: never overwrite observed state or consume promotion!).
        p3 = run_plan(EVENT_NAME="workflow_dispatch", FINALIZE_ONLY="false", RETRY_TARGET="ts", TARGET_MISMATCH="true", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true")
        self.assertEqual((p3["release_needed"], p3["promote_release"], p3["python_trigger"], p3["ts_trigger"], p3["ts_mode"]), ("true", "false", "none", "none", "skip"))
        # 4. Concurrent losing-finalizer two-run sequence:
        #    Run A (schedule) wins promotion -> runs python on_finalize + ts on_finalize.
        #    Run B (retry_target=ts) loses promotion (release.outputs.finalized=false) -> skips python on_finalize, still runs ts=now!
        #    Run C (next schedule after promotion) sees release_needed=false -> skips finalized asset download.
        pA = run_plan(EVENT_NAME="schedule", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true", TRAIN_PUBLISHES_PYTHON="false", TRAIN_PUBLISHES_TS="true")
        self.assertEqual((pA["promote_release"], pA["python_trigger"], pA["ts_trigger"]), ("true", "on_finalize", "none"))
        pB = run_plan(EVENT_NAME="workflow_dispatch", RETRY_TARGET="ts", FORCE_TS_RETRY="true", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true", TRAIN_PUBLISHES_PYTHON="false", TRAIN_PUBLISHES_TS="true")
        self.assertEqual((pB["promote_release"], pB["python_trigger"], pB["ts_trigger"]), ("true", "on_finalize", "now"))
        pC = run_plan(EVENT_NAME="schedule", RELEASE_NEEDED="false", PYTHON_NEEDED="false", TS_NEEDED="false")
        self.assertEqual((pC["promote_release"], pC["python_trigger"], pC["ts_trigger"], pC["verify_finalized_assets"]), ("false", "none", "none", "false"))
        # 5. Pre-promotion finalize_only=true behaves like scheduled promotion; post-promotion retry_target=ts excludes Python & verifies assets.
        p5 = run_plan(EVENT_NAME="workflow_dispatch", FINALIZE_ONLY="true", RETRY_TARGET="all", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true")
        self.assertEqual((p5["python_trigger"], p5["ts_trigger"], p5["verify_finalized_assets"]), ("on_finalize", "on_finalize", "false"))
        p6 = run_plan(EVENT_NAME="workflow_dispatch", FINALIZE_ONLY="false", RETRY_TARGET="ts", RELEASE_NEEDED="false", PYTHON_NEEDED="false", TS_NEEDED="true")
        self.assertEqual((p6["python_in_scope"], p6["python_trigger"], p6["ts_trigger"], p6["verify_finalized_assets"]), ("false", "none", "now", "true"))
        # M5 + M6: scheduled post-finalization Python fallback sets python_trigger=now, and stale targeted Python dispatch sets promote_release=false & python_trigger=none!
        p_py_fb = run_plan(EVENT_NAME="schedule", RELEASE_NEEDED="false", PYTHON_NEEDED="true", PYTHON_AUTO_FALLBACK="true", TRAIN_PUBLISHES_PYTHON="false")
        self.assertEqual((p_py_fb["promote_release"], p_py_fb["python_trigger"], p_py_fb["verify_finalized_assets"]), ("false", "now", "true"))
        p_py_stale = run_plan(EVENT_NAME="workflow_dispatch", FINALIZE_ONLY="false", RETRY_TARGET="python", TARGET_MISMATCH="true", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true")
        self.assertEqual((p_py_stale["release_needed"], p_py_stale["promote_release"], p_py_stale["python_trigger"], p_py_stale["ts_trigger"]), ("true", "false", "none", "none"))
        # M-1: stale coalesced retry_target=all dispatch with TARGET_MISMATCH=true MUST also set promote_release=false!
        p_all_stale = run_plan(EVENT_NAME="workflow_dispatch", FINALIZE_ONLY="false", RETRY_TARGET="all", TARGET_MISMATCH="true", RELEASE_NEEDED="true", PYTHON_NEEDED="true", TS_NEEDED="true")
        self.assertEqual((p_all_stale["release_needed"], p_all_stale["promote_release"], p_all_stale["python_trigger"], p_all_stale["ts_trigger"], p_all_stale["ts_mode"]), ("true", "false", "none", "none", "skip"))
        # L9: explicitly evaluate watch-mainnet-release.yml losing-finalizer `if:` semantics (`release.outputs.finalized == 'false'`):
        # on_finalize triggers must skip when finalized=false, while `now` triggers still run when release succeeded!
        def eval_watch_if(expr: str, ctx: dict[str, str]) -> bool:
            py_expr = expr.replace("always()", "True").replace("!cancelled()", "True")
            py_expr = py_expr.replace("&&", " and ").replace("||", " or ")
            for k, v in ctx.items():
                py_expr = py_expr.replace(k, repr(v))
            return bool(eval(py_expr, {"__builtins__": {}}, {}))  # noqa: S307
        losing_ctx = {
            "vars.ENABLE_NPM_PUBLISH": "true",
            "needs.check.result": "success",
            "needs.check-python-notes.result": "success",
            "needs.release.result": "success",
            "needs.release.outputs.finalized": "false",
            "needs.check.outputs.release_needed": "true",
            "needs.check.outputs.python_trigger": pB["python_trigger"],
            "needs.check.outputs.ts_trigger": pB["ts_trigger"],
            "needs.check.outputs.ts_mode": "build",
            "needs.build-ts-sdk.result": "skipped",
        }
        self.assertFalse(eval_watch_if(wf_jobs["watch-mainnet-release.yml"]["build-core"]["if"], losing_ctx))
        self.assertTrue(eval_watch_if(wf_jobs["watch-mainnet-release.yml"]["build-ts-native"]["if"], losing_ctx))
        losing_reuse_ctx = dict(losing_ctx, **{"needs.check.outputs.ts_mode": "reuse"})
        self.assertTrue(eval_watch_if(wf_jobs["watch-mainnet-release.yml"]["publish-ts"]["if"], losing_reuse_ctx))
        losing_on_fin_ctx = dict(losing_reuse_ctx, **{"needs.check.outputs.ts_trigger": "on_finalize"})
        self.assertFalse(eval_watch_if(wf_jobs["watch-mainnet-release.yml"]["publish-ts"]["if"], losing_on_fin_ctx))
        self.assertEqual(
            next(s for s in wf_jobs["watch-mainnet-release.yml"]["publish-ts"]["steps"] if s.get("name") == "Publish to npm")["env"].get("SKIP_PRECHECK"),
            "true",
        )
        # M3: publish-ts acquires turn BEFORE selecting artifact and rechecks completion post-turn.
        pub_ts_steps = [s.get("name", "") for s in wf_jobs["watch-mainnet-release.yml"]["publish-ts"]["steps"]]
        self.assertLess(pub_ts_steps.index("Acquire npm publish turn"), pub_ts_steps.index("Recheck npm completion after acquiring turn"))
        self.assertLess(pub_ts_steps.index("Recheck npm completion after acquiring turn"), pub_ts_steps.index("Download and verify matching attested release-train distribution"))
        # M9 + L15: watch-mainnet-release declares target_sha/target_spec and consolidated dispatch-ts-watcher-fallback passes them.
        watch_inputs = yaml.safe_load(watch_raw)[True]["workflow_dispatch"]["inputs"]
        self.assertIn("target_sha", watch_inputs); self.assertIn("target_spec", watch_inputs)
        rt_raw = (wf_dir / "release-train.yml").read_text()
        self.assertEqual(rt_raw.count("-f retry_target=ts -f force_ts_retry=true -f target_sha=\"$GITHUB_SHA\" -f target_spec=\"$SPEC\""), 1)
        # L7 + L23: check-release-notes.py spec replaces ALL ad-hoc spec_version greps in release-train.yml.
        self.assertEqual(subprocess.check_output(["python3", str(SCRIPTS_DIR / "check-release-notes.py"), "spec", "--file", str(REPO_ROOT / "runtime/src/lib.rs")], text=True).strip().isdigit(), True)
        self.assertIn("check-release-notes.py spec", rt_raw); self.assertIn("check-release-notes.py spec", watch_raw)
        self.assertNotIn("grep -Eo 'spec_version:", rt_raw)
        # L1 + L15: shared ensure_python_modules helper & full release-tooling tests in runtime-checks.yml.
        rc_wf = (wf_dir / "runtime-checks.yml").read_text()
        self.assertIn("gh-api-retry.sh --ensure-python-modules cryptography yaml", rc_wf)
        self.assertNotIn("apt-get install -y --no-install-recommends python3-cryptography", rc_wf)
        self.assertIn("test-await-mainnet-enactment.sh", rc_wf)
        self.assertIn("test_prepare_sdk_dist.py", rc_wf)
        for wf_name in ("release-train.yml", "publish-ts-stable.yml", "watch-mainnet-release.yml"):
            self.assertIn("gh-api-retry.sh --ensure-python-modules cryptography", (wf_dir / wf_name).read_text())
        subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--ensure-python-modules", "json"], check=True, capture_output=True)
        self.assertNotEqual(subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--ensure-python-modules", "nonexistent_mod_xyz"], capture_output=True).returncode, 0)
        # L25: run-in-manylinux.sh --print-image resolves catalog image cleanly.
        self.assertIn("manylinux2014_x86_64@sha256:", subprocess.check_output([str(SCRIPTS_DIR / "run-in-manylinux.sh"), "--print-image", "linux-x64-gnu"], text=True))

        # M5 + M7 + M13 + M17 + L14 + L21: build-core-wheels.yml sets contents:read + persist-credentials:false;
        # release_archive.py is tracked in check-core-wheels.yml & sdk-build-key.py; sdk-build-key.py uses load_toml_text.
        wheel_wf = (wf_dir / "check-core-wheels.yml").read_text()
        wheel_doc = yaml.safe_load(wheel_wf)
        core_wf = (wf_dir / "build-core-wheels.yml").read_text()
        core_doc = yaml.safe_load(core_wf)
        self.assertEqual(core_doc.get("permissions"), {"contents": "read"})
        for jname, job in core_doc["jobs"].items():
            for st in job["steps"]:
                if str(st.get("uses", "")).startswith("actions/checkout@"):
                    self.assertIs((st.get("with") or {}).get("persist-credentials"), False, f"build-core-wheels.yml:{jname} checkout missing persist-credentials: false")
        e2e_wf = (wf_dir / "bittensor-ts-e2e.yml").read_text()
        sdk_key_mod = load_script_module("sdk_build_key", "sdk-build-key.py")
        self.assertNotIn("import tomllib", (SCRIPTS_DIR / "sdk-build-key.py").read_text())
        self.assertNotIn(".github/scripts/ts-targets.json", sdk_key_mod.BUILDS["wheel"].inputs)
        self.assertNotIn(".github/scripts/run-in-manylinux.sh", sdk_key_mod.BUILDS["wheel"].inputs)
        self.assertIn(".github/scripts/release_archive.py", sdk_key_mod.BUILDS["wheel"].inputs)
        self.assertIn(".github/scripts/release_archive.py", sdk_key_mod.BUILDS["ts-package"].inputs)
        self.assertIn(".github/scripts/release_archive.py", sdk_key_mod.BUILDS["ts-wasm"].inputs)
        self.assertIn(".github/scripts/install-rust-toolchain.sh", sdk_key_mod.BUILDS["wheel"].inputs)
        self.assertIn(".github/scripts/install-rust-toolchain.sh", sdk_key_mod.BUILDS["ts-package"].inputs)
        self.assertIn(".github/scripts/install-rust-toolchain.sh", sdk_key_mod.BUILDS["ts-wasm"].inputs)
        self.assertEqual(wheel_doc[True]["pull_request"]["paths"], wheel_doc[True]["push"]["paths"])
        self.assertIn(".github/scripts/run-in-manylinux.sh", wheel_doc[True]["pull_request"]["paths"])
        self.assertIn(".github/scripts/release_archive.py", wheel_doc[True]["pull_request"]["paths"])
        self.assertIn('select(.os[0] == "linux")', wheel_wf)
        self.assertIn("steps.tools.outputs.image_hash", core_wf)
        self.assertIn(".*@sha256:([0-9a-f]{16})[0-9a-f]{48}$", core_wf)
        self.assertIn(".github/scripts/install-rust-toolchain.sh", core_wf)
        self.assertIn("browser-smoke-lib.cjs').findChrome()", e2e_wf)
        # L17 + L24: release-train.yml uses fetch-train-runtime across all 9 sites; build-core-wheels.yml deduplicates marker steps via YAML anchors & copies release_archive.py;
        # release Python scripts carry no duplicated sys.path boilerplate.
        self.assertEqual(rt_raw.count("./.github/actions/fetch-train-runtime"), 9)
        self.assertNotIn("check-train-runtime.sh", rt_raw)
        self.assertIn("&lookup-built-marker", core_wf)
        self.assertEqual(core_wf.count("*lookup-built-marker"), 2)
        self.assertIn("&record-built-marker", core_wf)
        self.assertEqual(core_wf.count("*record-built-marker"), 2)
        self.assertIn("&save-built-marker", core_wf)
        self.assertEqual(core_wf.count("*save-built-marker"), 2)
        self.assertGreaterEqual(core_wf.count("release_archive.py"), 4)
        for py_name in ("check-python-release.py", "check-ts-release.py", "prepare-sdk-dist.py", "release-python-versions.py", "release_notes.py"):
            self.assertNotIn("sys.path.insert", (SCRIPTS_DIR / py_name).read_text(), f"{py_name} must not repeat sys.path boilerplate (L24)")
        self.assertIn("from release_archive import", (SCRIPTS_DIR / "check-python-release.py").read_text())
        self.assertNotIn("spec_from_file_location", (SCRIPTS_DIR / "check-python-release.py").read_text())
        self.assertNotIn("spec_from_file_location", (SCRIPTS_DIR / "verify-release-artifact.py").read_text())
        self.assertNotIn("spec_from_file_location", (SCRIPTS_DIR / "select-stable-dist.py").read_text())
        self.assertNotIn("spec_from_file_location", (SCRIPTS_DIR / "check-ts-release.py").read_text())
        # M8 + L10: ws bumped to 8.23.4; policy-native.ts lazy-loads ./native and falls back to getPolicyWasm.
        sdk_pkg = json.loads((REPO_ROOT / "sdk/bittensor-ts/package.json").read_text())
        sdk_lock = json.loads((REPO_ROOT / "sdk/bittensor-ts/package-lock.json").read_text())
        self.assertEqual(sdk_pkg["dependencies"]["ws"], "8.23.4")
        self.assertEqual(sdk_pkg["overrides"]["ws"], "8.23.4")
        self.assertEqual(sdk_lock["packages"]["node_modules/ws"]["version"], "8.23.4")
        policy_native_src = (REPO_ROOT / "sdk/bittensor-ts/src/policy-native.ts").read_text()
        self.assertNotIn("import nativeBinding from './native'", policy_native_src)
        self.assertIn("getPolicyWasm", policy_native_src)
        self.assertIn("runAddonFreeBrowserImportTest", (SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs").read_text())

        build_sh = (SCRIPTS_DIR / "build-and-smoke-ts-dist.sh").read_text()
        self.assertIn('[ -x .github/scripts/install-tool.sh ] && tool_installer=".github/scripts/install-tool.sh"', build_sh)
        self.assertIn('browser_lib="${scripts_dir}/browser-smoke-lib.cjs"', build_sh)
        # L4 + L14: full parity between gh-api-retry.sh job/step constants, workflows, and ts-targets.json.
        gh_retry_src = (SCRIPTS_DIR / "gh-api-retry.sh").read_text()
        all_rt = {j.get("name", "") for j in (*wf_jobs["release-train.yml"].values(), *wf_jobs["build-ts-native.yml"].values())}
        build_check_run = next(s["run"] for s in wf_jobs["release-train.yml"]["publish-ts-on-enactment"]["steps"] if s.get("id") == "build_check")
        self.assertIn("$TS_TRAIN_ATTEST_JOB", build_check_run)
        self.assertIn("$TS_TRAIN_UPSTREAM_PREFIXES", build_check_run)
        watch_names = {j.get("name", "") for j in wf_jobs["watch-mainnet-release.yml"].values()}
        pub_stable_names = {j.get("name", "") for j in wf_jobs["publish-ts-stable.yml"].values()}
        const_vals = dict(re.findall(r'^((?:TS|PY)_[A-Z0-9_]+)="([^"]+)"', gh_retry_src, re.M))
        for k in ("TS_TRAIN_PLAN_JOB", "TS_TRAIN_NATIVE_JOB", "TS_TRAIN_BUILD_JOB", "TS_TRAIN_ATTEST_JOB", "TS_TRAIN_PUBLISH_JOB", "TS_TRAIN_PYTHON_BUILD_JOB", "TS_TRAIN_PYTHON_ATTEST_JOB", "TS_TRAIN_PYTHON_PUBLISH_JOB", "TS_TRAIN_DOCS_DEPLOY_JOB", "TS_RC_PUBLISH_JOB"):
            self.assertIn(const_vals[k], all_rt, f"{k}={const_vals[k]!r} missing from release-train.yml")
        self.assertIn(const_vals["TS_STABLE_PUBLISH_JOB"], pub_stable_names)
        for k in ("TS_WATCH_CHECK_JOB", "TS_WATCH_RELEASE_JOB_PREFIX", "TS_WATCH_NATIVE_JOB_PREFIX", "TS_WATCH_BUILD_JOB_PREFIX", "TS_WATCH_PUBLISH_JOB_PREFIX", "PY_WATCH_NOTES_JOB_PREFIX", "PY_WATCH_CORE_JOB_PREFIX", "PY_WATCH_BUILD_JOB_PREFIX", "PY_WATCH_PUBLISH_JOB_PREFIX"):
            self.assertTrue(any(n.startswith(const_vals[k]) for n in watch_names), f"{k}={const_vals[k]!r} missing from watch-mainnet-release.yml")
        # L22: TS_TRAIN_UPSTREAM_PREFIXES constructed directly from shared job-name constants.
        self.assertIn('TS_TRAIN_UPSTREAM_PREFIXES="^(${TS_TRAIN_PLAN_JOB}|${TS_TRAIN_NATIVE_JOB}|${TS_TRAIN_BUILD_JOB})', gh_retry_src)
        # L19: 3-way target inventory parity across ts-targets.json, build-ts-native.yml, and sdk/bittensor-ts/package.json!
        self.assertEqual(sdk_pkg["napi"]["targets"], [t["triple"] for t in TARGETS])
        # L14: build-ts-native.yml uses YAML anchor for 4x checkout, action.yml computes cargo_features once,
        # and README documents `npm test` (not `npm run check`) for Intel macOS without PQ prover.
        catalog = json.loads((SCRIPTS_DIR / "ts-targets.json").read_text())
        self.assertEqual(catalog["macosDeploymentTarget"], "11.0")
        leg_action = (REPO_ROOT / ".github/actions/build-ts-native-leg/action.yml").read_text()
        self.assertIn(".macosDeploymentTarget", leg_action)
        self.assertNotIn('MACOSX_DEPLOYMENT_TARGET: "11.0"', leg_action)
        self.assertIn("cargo_features=", leg_action)
        self.assertEqual(leg_action.count("--no-default-features"), 1)
        self.assertEqual(leg_action.count('read -r -a feat_args <<<"$CARGO_FEATURES"'), 2)
        native_wf_raw = (wf_dir / "build-ts-native.yml").read_text()
        self.assertIn("&checkout-scripts", native_wf_raw)
        self.assertGreaterEqual(native_wf_raw.count("*checkout-scripts"), 3)
        # L-15d: scope Intel macOS README regression strictly to the Intel macOS (darwin-x64) build bullet.
        readme_src = (REPO_ROOT / "sdk/bittensor-ts/README.md").read_text()
        build_locally_sec = readme_src.split("## Build locally", 1)[1]
        intel_lines = [line for line in build_locally_sec.splitlines() if "darwin-x64" in line and "Intel macOS" in line]
        self.assertEqual(len(intel_lines), 1, "expected a dedicated Intel macOS (darwin-x64) build instruction line")
        self.assertIn("npm test", intel_lines[0])
        self.assertIn("--no-default-features --features ledger", intel_lines[0])
        self.assertIsNone(re.search(r"&& npm run check(?![:\w-])", intel_lines[0]))
        native_wf = yaml.safe_load(native_wf_raw)
        native_outputs = native_wf[True]["workflow_call"]["outputs"]
        for t in TARGETS:
            self.assertIn(t["digestKey"], native_outputs)
            matching_jobs = [j for j in native_wf["jobs"].values() if any(s.get("with", {}).get("platform-abi") == t["platformArchABI"] for s in j["steps"])]
            self.assertEqual(len(matching_jobs), 1, f"expected 1 job for {t['platformArchABI']}")
            self.assertEqual(matching_jobs[0]["runs-on"], t["runner"])

        # M5 + M14: await-chain-runtime.sh verifies exact spec_version + blake2b(wasm) hash
        # and strictly validates RPC head/spec/hash payloads (malformed payloads return exit 2, NOT exit 1).
        with tempfile.TemporaryDirectory() as tmp:
            wasm_a = Path(tmp) / "a.wasm"; wasm_a.write_bytes(b"runtime-bytes-a")
            wasm_b = Path(tmp) / "b.wasm"; wasm_b.write_bytes(b"runtime-bytes-b")
            hash_a = "0x" + hashlib.blake2b(b"runtime-bytes-a", digest_size=32).hexdigest()
            valid_head = "0x" + "1" * 64
            rpc_state = {"head": valid_head, "spec": 509, "hash": hash_a}
            class RpcHandler(http.server.BaseHTTPRequestHandler):
                def do_POST(self):  # noqa: N802
                    req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                    m = req["method"]
                    res = rpc_state["head"] if m == "chain_getFinalizedHead" else ({"specVersion": rpc_state["spec"]} if m == "state_getRuntimeVersion" else rpc_state["hash"])
                    body = json.dumps({"jsonrpc": "2.0", "id": 1, "result": res}).encode()
                    self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
                def log_message(self, format, *args):  # noqa: A002
                    return
            rpc_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), RpcHandler)
            threading.Thread(target=rpc_srv.serve_forever, daemon=True).start()
            self.addCleanup(lambda: (rpc_srv.shutdown(), rpc_srv.server_close()))
            rpc_url = f"http://127.0.0.1:{rpc_srv.server_address[1]}"
            r_env = dict(os.environ, WAIT_SECONDS="0", POLL_SECONDS="0")
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "await-chain-runtime.sh"), rpc_url, "509", str(wasm_a)], env=r_env, capture_output=True).returncode, 0)
            # M4: positively observed mismatch returns exit 1; RPC error / malformed RPC payload returns exit 2!
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "await-chain-runtime.sh"), rpc_url, "509", str(wasm_b)], env=r_env, capture_output=True).returncode, 1)
            rpc_state["spec"] = 510
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "await-chain-runtime.sh"), rpc_url, "509", str(wasm_a)], env=r_env, capture_output=True).returncode, 1)
            for bad_field, bad_val in (("head", "0xhead"), ("spec", 509.5), ("spec", -1), ("hash", "0xbad")):
                rpc_state.update(head=valid_head, spec=509, hash=hash_a)
                rpc_state[bad_field] = bad_val
                self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "await-chain-runtime.sh"), rpc_url, "509", str(wasm_a)], env=r_env, capture_output=True).returncode, 2, msg=f"malformed {bad_field}={bad_val!r} must fail as exit 2")
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "await-chain-runtime.sh"), "http://127.0.0.1:1", "509", str(wasm_a)], env=r_env, capture_output=True).returncode, 2)
            # M12: substrate_wasm_code_hash fails with exit 2 (never prints 0x / exits 0) on unreadable file.
            res_hash_err = subprocess.run(["bash", "-c", f'source {json.dumps(str(SCRIPTS_DIR / "substrate-runtime-lib.sh"))}; substrate_wasm_code_hash /nonexistent/file.wasm'], capture_output=True, text=True)
            self.assertEqual(res_hash_err.returncode, 2); self.assertEqual(res_hash_err.stdout.strip(), "")
            # L2: await-chain-runtime.sh refuses post-deadline success when RPC overshoots WAIT_SECONDS!
            class SlowRpcHandler(http.server.BaseHTTPRequestHandler):
                def do_POST(self):  # noqa: N802
                    req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                    time.sleep(1.5)
                    m = req["method"]
                    res = valid_head if m == "chain_getFinalizedHead" else ({"specVersion": 509} if m == "state_getRuntimeVersion" else hash_a)
                    body = json.dumps({"jsonrpc": "2.0", "id": 1, "result": res}).encode()
                    try:
                        self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
                    except OSError:
                        pass
                def log_message(self, format, *args):  # noqa: A002
                    return
            slow_rpc = http.server.ThreadingHTTPServer(("127.0.0.1", 0), SlowRpcHandler)
            threading.Thread(target=slow_rpc.serve_forever, daemon=True).start()
            self.addCleanup(lambda: (slow_rpc.shutdown(), slow_rpc.server_close()))
            res_overshoot = subprocess.run(
                [str(SCRIPTS_DIR / "await-chain-runtime.sh"), f"http://127.0.0.1:{slow_rpc.server_address[1]}", "509", str(wasm_a)],
                env=dict(os.environ, WAIT_SECONDS="1", POLL_SECONDS="0"), capture_output=True, text=True,
            )
            self.assertEqual(res_overshoot.returncode, 2)
            # L16: check-testnet-exact-runtime.sh converts await-chain-runtime.sh exit 0/1/2 cleanly.
            ct_out = Path(tmp) / "ct-out"
            rpc_state.update(head=valid_head, spec=509, hash=hash_a)
            subprocess.run([str(SCRIPTS_DIR / "check-testnet-exact-runtime.sh"), "509", str(wasm_a), "exact_match", "skip", rpc_url], env=dict(r_env, GITHUB_OUTPUT=str(ct_out)), check=True, capture_output=True)
            self.assertEqual(ct_out.read_text().strip(), "exact_match=true")
            ct_out.write_text("")
            subprocess.run([str(SCRIPTS_DIR / "check-testnet-exact-runtime.sh"), "509", str(wasm_b), "exact_match", "skip", rpc_url], env=dict(r_env, GITHUB_OUTPUT=str(ct_out)), check=True, capture_output=True)
            self.assertEqual(ct_out.read_text().strip(), "exact_match=false")
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "check-testnet-exact-runtime.sh"), "509", str(wasm_a), "exact_match", "skip", "http://127.0.0.1:1"], env=r_env, capture_output=True).returncode, 2)
            # H5: wait-pypi-release.sh enforces JOB_DEADLINE immediately!
            res_pypi_dl = subprocess.run([str(SCRIPTS_DIR / "wait-pypi-release.sh")], env=dict(os.environ, SDK_VERSION="1.0.0", CORE_VERSION="1.0.0", GITHUB_REPOSITORY="RaoFoundation/subtensor", JOB_DEADLINE="1"), capture_output=True, text=True)
            self.assertNotEqual(res_pypi_dl.returncode, 0); self.assertIn("Job deadline reached", res_pypi_dl.stderr)

        # M1 + M6: verify-release-artifact.py verifies proxy_proxy_blob.hex hex format & Blake2-256 callHash
        # across both archive zips and --release-dir (including release-train and publish-deployed-runtime formats).
        with tempfile.TemporaryDirectory() as tmp:
            rdir = Path(tmp) / "rel"; rdir.mkdir()
            wasm_raw = b"finalized-mainnet-wasm"
            w_sha = hashlib.sha256(wasm_raw).hexdigest()
            w_code = "0x" + hashlib.blake2b(wasm_raw, digest_size=32).hexdigest()
            call_bytes = b"\x01\x02\x03\x04"
            call_hex = "0x" + call_bytes.hex()
            call_hash = "0x" + hashlib.blake2b(call_bytes, digest_size=32).hexdigest()
            (rdir / "subtensor.wasm").write_bytes(wasm_raw)
            (rdir / "subtensor-digest.json").write_text(json.dumps({"sha256": f"0x{w_sha}"}))
            (rdir / "proxy_proxy_blob.hex").write_text(call_hex + "\n")
            (rdir / "pending-release.json").write_text(json.dumps({"expected_spec_version": 509, "commit": TEST_COMMIT, "proposal": {"callHash": call_hash}}))
            (rdir / "upgrade-manifest.json").write_text(json.dumps({"spec_version": 509, "commit": TEST_COMMIT, "wasm_sha256": f"0x{w_sha}", "call_hash": call_hash}))
            subprocess.run(["python3", str(SCRIPTS_DIR / "verify-release-artifact.py"), "--release-dir", str(rdir), "--spec", "509", "--commit", TEST_COMMIT, "--code-hash", w_code], check=True, capture_output=True)
            # Archive mode (verify_archive) passes with valid call blob and rejects tampered/non-hex call blob!
            rel_zip = Path(tmp) / "rel.zip"
            with zipfile.ZipFile(rel_zip, "w") as zf:
                for fn in ("subtensor.wasm", "subtensor-digest.json", "proxy_proxy_blob.hex", "pending-release.json", "upgrade-manifest.json"):
                    zf.write(rdir / fn, fn)
            subprocess.run(["python3", str(SCRIPTS_DIR / "verify-release-artifact.py"), str(rel_zip), "--spec", "509", "--commit", TEST_COMMIT, "--code-hash", w_code], check=True, capture_output=True)
            for bad_blob, needle in (("not-hex!", "even-length hex"), ("0xdeadbeef", "proxy_proxy_blob.hex call hash")):
                bad_zip = Path(tmp) / f"bad-{needle[:4]}.zip"
                with zipfile.ZipFile(bad_zip, "w") as zf:
                    for fn in ("subtensor.wasm", "subtensor-digest.json", "pending-release.json", "upgrade-manifest.json"):
                        zf.write(rdir / fn, fn)
                    zf.writestr("proxy_proxy_blob.hex", bad_blob)
                res_bb = subprocess.run(["python3", str(SCRIPTS_DIR / "verify-release-artifact.py"), str(bad_zip), "--spec", "509", "--commit", TEST_COMMIT, "--code-hash", w_code], capture_output=True, text=True)
                self.assertNotEqual(res_bb.returncode, 0); self.assertIn(needle, res_bb.stderr)
                (rdir / "proxy_proxy_blob.hex").write_text(bad_blob)
                res_rd = subprocess.run(["python3", str(SCRIPTS_DIR / "verify-release-artifact.py"), "--release-dir", str(rdir), "--spec", "509", "--commit", TEST_COMMIT, "--code-hash", w_code], capture_output=True, text=True)
                self.assertNotEqual(res_rd.returncode, 0); self.assertIn(needle, res_rd.stderr)
            (rdir / "proxy_proxy_blob.hex").unlink()
            (rdir / "upgrade-manifest.json").unlink()
            # publish-deployed-runtime.yml format (deployment.json without pending-release.json) also passes!
            (rdir / "pending-release.json").unlink()
            (rdir / "deployment.json").write_text(json.dumps({"spec_version": 509, "commit": TEST_COMMIT, "code_hash": w_code}))
            subprocess.run(["python3", str(SCRIPTS_DIR / "verify-release-artifact.py"), "--release-dir", str(rdir), "--spec", "509", "--commit", TEST_COMMIT, "--code-hash", w_code], check=True, capture_output=True)
            # Same spec with different on-chain code hash MUST fail; L16 error text says 40-character!
            bad_code = "0x" + hashlib.blake2b(b"different-wasm", digest_size=32).hexdigest()
            self.assertNotEqual(subprocess.run(["python3", str(SCRIPTS_DIR / "verify-release-artifact.py"), "--release-dir", str(rdir), "--spec", "509", "--commit", TEST_COMMIT, "--code-hash", bad_code], capture_output=True).returncode, 0)
            bad_sha_res = subprocess.run(["python3", str(SCRIPTS_DIR / "verify-release-artifact.py"), "--release-dir", str(rdir), "--spec", "509", "--commit", "notasha", "--code-hash", w_code], capture_output=True, text=True)
            self.assertNotEqual(bad_sha_res.returncode, 0); self.assertIn("40-character", bad_sha_res.stderr)

        # L6 + L11: gh-api-retry.sh never retries HTTP 404, emits only final attempt's stderr,
        # and enforces absolute GH_API_DEADLINE across slow retries!
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); mock_bin = root / "bin"; mock_bin.mkdir(); count_file = root / "calls"
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
c=$(cat "{count_file}" 2>/dev/null || echo 0); c=$((c + 1)); echo "$c" > "{count_file}"
if [ "${{MOCK_SEQ:-404}}" = "404" ]; then echo "gh: HTTP 404 Not Found" >&2; exit 1; fi
if [ "${{MOCK_SEQ:-404}}" = "slow" ]; then sleep 4; echo "gh: HTTP 503 slow" >&2; exit 1; fi
if [ "$c" -eq 1 ]; then echo "gh: HTTP 500 first" >&2; exit 1
elif [ "$c" -eq 2 ]; then echo "gh: HTTP 429 second" >&2; exit 1
else echo "gh: HTTP 503 final" >&2; exit 1; fi
""")
            (mock_bin / "gh").chmod(0o755)
            g_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GH_API_RETRY_DELAY="0")
            r404 = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "repos/a/b"], env=dict(g_env, MOCK_SEQ="404"), capture_output=True, text=True)
            self.assertNotEqual(r404.returncode, 0); self.assertEqual(count_file.read_text().strip(), "1"); self.assertIn("HTTP 404", r404.stderr)
            count_file.unlink()
            r503 = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "repos/a/b"], env=dict(g_env, MOCK_SEQ="503"), capture_output=True, text=True)
            self.assertNotEqual(r503.returncode, 0); self.assertEqual(count_file.read_text().strip(), "3")
            self.assertIn("HTTP 503 final", r503.stderr); self.assertNotIn("HTTP 500 first", r503.stderr); self.assertNotIn("HTTP 429 second", r503.stderr)
            count_file.unlink()
            # L11: use >= 2s wall-clock margin so fractional second boundaries never expire before attempt 1 starts.
            t0 = time.monotonic()
            rslow = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "repos/a/b"], env=dict(g_env, MOCK_SEQ="slow", GH_API_RETRY_DELAY="5", GH_API_DEADLINE=str(int(time.time()) + 2)), capture_output=True, text=True)
            self.assertEqual(rslow.returncode, 124)
            self.assertEqual(count_file.read_text().strip(), "1")
            self.assertLess(time.monotonic() - t0, 4.0)
            # L7 + M7: per-attempt timeout while overall GH_API_DEADLINE still has headroom returns 125 (NOT 124!)
            # and asserts the actual timeout message (not a coincidental non-timeout failure).
            count_file.unlink()
            rattempt_to = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "repos/a/b"], env=dict(g_env, MOCK_SEQ="slow", GH_API_TIMEOUT="1", GH_API_RETRY_ATTEMPTS="1", GH_API_DEADLINE=str(int(time.time()) + 30)), capture_output=True, text=True)
            self.assertEqual(rattempt_to.returncode, 125)
            self.assertEqual(count_file.read_text().strip(), "1")
            self.assertIn("per-attempt timeout", rattempt_to.stderr)
            # M12: --workflow-run is single-shot (never retries non-idempotent workflow dispatch on 5xx).
            count_file.unlink()
            rwf = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--workflow-run", "watch-mainnet-release.yml"], env=dict(g_env, MOCK_SEQ="503", GH_API_RETRY_ATTEMPTS="3"), capture_output=True, text=True)
            self.assertNotEqual(rwf.returncode, 0)
            self.assertEqual(count_file.read_text().strip(), "1")
            # L3: --api-optional distinguishes HTTP 404 (exit 10) from 5xx errors (non-10 non-zero).
            count_file.unlink()
            ropt_404 = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--api-optional", "repos/a/b"], env=dict(g_env, MOCK_SEQ="404"), capture_output=True, text=True)
            self.assertEqual(ropt_404.returncode, 10)
            count_file.unlink()
            ropt_503 = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--api-optional", "repos/a/b"], env=dict(g_env, MOCK_SEQ="503"), capture_output=True, text=True)
            self.assertNotIn(ropt_503.returncode, (0, 10))

        # M3 + L8 + L12: publish-and-verify-ts.sh skips uploading if npm is already complete post-turn,
        # honors SKIP_PRECHECK=true, and passes --expected-manifest + --deadline during upload/post-publish verification.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); p_scripts = root / "scripts"; p_scripts.mkdir(); call_log = root / "pub.log"
            shutil.copy2(SCRIPTS_DIR / "publish-and-verify-ts.sh", p_scripts / "publish-and-verify-ts.sh")
            shutil.copy2(SCRIPTS_DIR / "gh-api-retry.sh", p_scripts / "gh-api-retry.sh")
            (p_scripts / "check-ts-release.py").write_text(f"""#!/usr/bin/env python3
import os, sys
if len(sys.argv) > 1 and sys.argv[1] == "--semver": sys.exit(int(os.environ.get("MOCK_SEMVER_RC", "1")))
with open({json.dumps(str(call_log))}, "a") as fh: fh.write("check " + " ".join(sys.argv[1:]) + "\\n")
if "--wait-attempts" in sys.argv: sys.exit(0)
sys.exit(int(os.environ.get("MOCK_PRE_RC", "0")))
""")
            (p_scripts / "publish-ts-npm.cjs").write_text(f"""#!/usr/bin/env node
require('node:fs').appendFileSync({json.dumps(str(call_log))}, 'publish ' + process.argv.slice(2).join(' ') + '\\n')
""")
            p_env = dict(os.environ, GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_REPOSITORY_ID=TEST_REPO_ID, DIST_DIR=str(root / "dist"), TS_VERSION=TEST_VERSION, MANIFEST_SHA256="1" * 64, SOURCE_COMMIT=TEST_COMMIT, NPM_ENV="mainnet", NPM_TAG="latest", ALLOW_SUPERSEDED="true", JOB_DEADLINE=str(int(time.time()) + 600))
            # M11: non-1 exit code from --semver prerelease MUST fail loudly instead of defaulting to stable!
            res_bad_sv = subprocess.run([str(p_scripts / "publish-and-verify-ts.sh")], env=dict(p_env, MOCK_SEMVER_RC="2"), capture_output=True, text=True)
            self.assertEqual(res_bad_sv.returncode, 2); self.assertIn("check-ts-release.py --semver prerelease failed", res_bad_sv.stderr)
            subprocess.run([str(p_scripts / "publish-and-verify-ts.sh")], env=dict(p_env, MOCK_PRE_RC="0"), check=True, capture_output=True)
            log0 = call_log.read_text()
            # M4: post-turn precheck binds to --expected-manifest & --verified-manifest-sha256!
            self.assertIn("--allow-superseded", log0); self.assertIn("--expected-manifest", log0); self.assertIn("--verified-manifest-sha256", log0); self.assertNotIn("publish ", log0)
            call_log.write_text("")
            subprocess.run([str(p_scripts / "publish-and-verify-ts.sh")], env=dict(p_env, MOCK_PRE_RC="1"), check=True, capture_output=True)
            log1 = call_log.read_text()
            self.assertIn("publish ", log1); self.assertIn("--deadline", log1); self.assertIn("--expected-manifest", log1); self.assertIn(f"--repository-id {TEST_REPO_ID}", log1)
            # L8: SKIP_PRECHECK=true goes directly to publish + post-publish verification without duplicate precheck.
            call_log.write_text("")
            subprocess.run([str(p_scripts / "publish-and-verify-ts.sh")], env=dict(p_env, SKIP_PRECHECK="true", MOCK_PRE_RC="0"), check=True, capture_output=True)
            lines_skip = call_log.read_text().splitlines()
            self.assertTrue(lines_skip[0].startswith("publish "))
            self.assertEqual(len([l for l in lines_skip if l.startswith("check ")]), 1)
            self.assertIn("--expected-manifest", lines_skip[1])

        # H1 + M4 + M7: wait-ts-publish-turn.sh queries active statuses directly (avoiding the 1,000-result
        # completed-cron cap), fails closed on saturation, blocks on versioned watcher job `(v602)`, respects settle window & HTTP 503.
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"; mock_bin.mkdir(); turn_log = Path(tmp) / "turn.log"
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
ep="${{!#}}"; echo "$ep" >> "{turn_log}"; empty='[{{"total_count":0,"workflow_runs":[]}}]'
[ "${{MOCK_GH_FAIL:-false}}" != "true" ] || {{ echo "HTTP 503" >&2; exit 1; }}
if [ "${{MOCK_SATURATED:-false}}" = "true" ] && [[ "$ep" == *status=in_progress* ]]; then
  echo '[{{"total_count":1000,"workflow_runs":[]}}]'; exit 0
fi
case "$ep" in
  *release-train.yml/runs*status=in_progress*) echo "${{MOCK_TRAIN_INPROG:-$empty}}" ;;
  *release-train.yml/runs*status=waiting*) echo "${{MOCK_TRAIN_WAITING:-$empty}}" ;;
  *release-train.yml/runs*status=*) echo "$empty" ;;
  *publish-ts-stable.yml/runs*status=in_progress*) echo '[{{"total_count":1,"workflow_runs":[{{"id":99,"head_branch":"main","status":"in_progress"}}]}}]' ;;
  *publish-ts-stable.yml/runs*status=*) echo "$empty" ;;
  *watch-mainnet-release.yml/runs*status=in_progress*) echo "${{MOCK_WATCH_INPROG:-$empty}}" ;;
  *watch-mainnet-release.yml/runs*status=*) echo "$empty" ;;
  *actions/runs/99/jobs*) echo '[{{"total_count":1,"jobs":[{{"id":990,"name":"Publish stable TypeScript packages to npm","status":"in_progress","steps":[{{"name":"Acquire npm publish turn","status":"in_progress","started_at":"2026-12-24T01:00:10Z"}},{{"name":"Publish to npm","status":"queued"}}]}}]}}]' ;;
  *actions/runs/50/jobs*) ts=$([ "${{MOCK_EARLIER_TURN:-false}}" = "true" ] && echo '"2026-12-24T01:00:05Z"' || ([ "${{MOCK_COMPLETED_LATER_TURN:-false}}" = "true" ] && echo '"2026-12-24T01:00:59Z"' || echo 'null')); tst=$([ "${{MOCK_COMPLETED_LATER_TURN:-false}}" = "true" ] && echo '"completed"' || echo '"in_progress"'); echo '[{{"total_count":1,"jobs":[{{"id":500,"name":"Publish stable TypeScript once mainnet runs this upgrade","status":"in_progress","steps":[{{"name":"Acquire npm publish turn","status":'"$tst"',"started_at":'"$ts"'}},{{"name":"Publish to npm","status":"queued"}}]}}]}}]' ;;
  *actions/runs/60/jobs*) echo '[{{"total_count":1,"jobs":[{{"id":600,"name":"Publish TypeScript packages to npm (v602)","status":"in_progress","steps":[{{"name":"Acquire npm publish turn","status":"completed","started_at":"2026-12-24T01:00:01Z"}},{{"name":"Publish to npm","status":"in_progress"}}]}}]}}]' ;;
  *actions/runs/70/jobs*) echo '[{{"total_count":3,"jobs":[{{"id":701,"name":"j1","status":"completed"}},{{"id":702,"name":"j2","status":"completed"}}]}}]' ;;
  *) echo "UNEXPECTED:$ep" >&2; exit 99 ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            b_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="99", TS_PUBLISH_JOB_NAME="Publish stable TypeScript packages to npm", TS_PUBLISH_TURN_TIMEOUT_SECONDS="5", TS_PUBLISH_TURN_POLL_SECONDS="5", TS_PUBLISH_TURN_SETTLE_SECONDS="0", GH_API_RETRY_DELAY="0")
            subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=b_env, check=True, capture_output=True)
            # M2: gh_list_active_workflow_runs queries statuses in reverse-transition order including action_required.
            rt_status_order = [re.search(r"status=([a-z_]+)", l).group(1) for l in turn_log.read_text().splitlines() if "release-train.yml/runs" in l and "status=" in l]
            self.assertEqual(rt_status_order[:6], ["requested", "pending", "waiting", "queued", "action_required", "in_progress"])
            # H1: saturated active-status response fails closed!
            res_sat = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_SATURATED="true"), capture_output=True, text=True)
            self.assertNotEqual(res_sat.returncode, 0); self.assertIn("saturated", res_sat.stderr)
            # M1: _gh_dedup_runs_ndjson preserves jq non-zero exit code on corrupt NDJSON (never swallowed by rm -f).
            bad_ndjson = Path(tmp) / "bad.ndjson"; bad_ndjson.write_text("{not-json\n")
            res_dedup = subprocess.run(["bash", "-c", f'source {json.dumps(str(SCRIPTS_DIR / "gh-api-retry.sh"))}; _gh_dedup_runs_ndjson {json.dumps(str(bad_ndjson))}'], capture_output=True, text=True)
            self.assertNotEqual(res_dedup.returncode, 0)
            self.assertFalse(bad_ndjson.exists())
            # M1 + M2 + M5: _gh_fetch_reconciled_collection requires a SINGLE internally consistent
            # pagination pass (never unioning stale attempt-1 items across constant-count replacement!),
            # recovers cleanly when retry returns a complete snapshot, and fails closed (exit 2) otherwise.
            drift_bin = Path(tmp) / "drift-bin"; drift_bin.mkdir(); drift_cnt = Path(tmp) / "drift-cnt"
            (drift_bin / "gh").write_text(f"""#!/usr/bin/env bash
ep="${{!#}}"
if [[ "$ep" == *status=in_progress* ]]; then
  c=$(cat "{drift_cnt}" 2>/dev/null || echo 0); c=$((c + 1)); echo "$c" > "{drift_cnt}"
  if [ "${{MOCK_DRIFT_MODE:-recover}}" = "persistent" ]; then
    echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
  elif [ "${{MOCK_DRIFT_MODE:-recover}}" = "const_replace" ]; then
    if [ "$c" -eq 1 ]; then
      echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
    else
      echo '[{{"total_count":3,"workflow_runs":[{{"id":11,"head_branch":"main","status":"in_progress"}},{{"id":12,"head_branch":"main","status":"in_progress"}}]}}]'
    fi
  elif [ "${{MOCK_DRIFT_MODE:-recover}}" = "page_tc_mismatch" ]; then
    echo '[{{"total_count":2,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}}]}},{{"total_count":3,"workflow_runs":[{{"id":11,"head_branch":"main","status":"in_progress"}},{{"id":12,"head_branch":"main","status":"in_progress"}}]}}]'
  elif [ "${{MOCK_DRIFT_MODE:-recover}}" = "shrink_mid_page" ]; then
    if [ "$c" -eq 1 ]; then
      echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
    else
      echo '[{{"total_count":2,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
    fi
  elif [ "${{MOCK_DRIFT_MODE:-recover}}" = "dup_then_complete" ]; then
    if [ "$c" -eq 1 ]; then
      echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
    else
      echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}},{{"id":12,"head_branch":"main","status":"in_progress"}}]}}]'
    fi
  elif [ "${{MOCK_DRIFT_MODE:-recover}}" = "shrink_stale_reject" ]; then
    if [ "$c" -eq 1 ]; then
      echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
    else
      echo '[{{"total_count":2,"workflow_runs":[{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
    fi
  elif [ "$c" -eq 1 ]; then
    echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"in_progress"}},{{"id":11,"head_branch":"main","status":"in_progress"}}]}}]'
  else
    echo '[{{"total_count":3,"workflow_runs":[{{"id":10,"head_branch":"main","status":"completed"}},{{"id":11,"head_branch":"main","status":"in_progress"}},{{"id":12,"head_branch":"main","status":"in_progress"}}]}}]'
  fi
else
  echo '[{{"total_count":0,"workflow_runs":[]}}]'
fi
""")
            (drift_bin / "gh").chmod(0o755)
            drift_env = dict(b_env, PATH=f"{drift_bin}:{os.environ.get('PATH', '')}")
            drift_out = json.loads(subprocess.check_output(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-active-runs", "release-train.yml", "main"],
                env=drift_env, text=True,
            ))
            self.assertEqual([r["id"] for r in drift_out], [10, 11, 12])
            self.assertEqual(next(r["status"] for r in drift_out if r["id"] == 10), "completed")
            self.assertEqual(drift_cnt.read_text().strip(), "2")
            # M1: constant-count item replacement (`[10,11]` -> `[11,12]` with total_count=3) MUST fail closed (exit 2), never union!
            drift_cnt.unlink()
            res_const_rep = subprocess.run(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-active-runs", "release-train.yml", "main"],
                env=dict(drift_env, MOCK_DRIFT_MODE="const_replace"), capture_output=True, text=True,
            )
            self.assertEqual(res_const_rep.returncode, 2); self.assertIn("pagination reconciliation", res_const_rep.stderr)
            self.assertEqual(drift_cnt.read_text().strip(), "3")
            # M1: mid-pass total_count mismatch across pages MUST fail closed (exit 2)!
            drift_cnt.unlink()
            res_tc_mismatch = subprocess.run(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-active-runs", "release-train.yml", "main"],
                env=dict(drift_env, MOCK_DRIFT_MODE="page_tc_mismatch"), capture_output=True, text=True,
            )
            self.assertEqual(res_tc_mismatch.returncode, 2)
            # M5: cross-page duplicates `[10, 10, 11]` (3 rows, 2 distinct vs total_count=3) retries for a complete single pass!
            drift_cnt.unlink()
            dup_out = json.loads(subprocess.check_output(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-active-runs", "release-train.yml", "main"],
                env=dict(drift_env, MOCK_DRIFT_MODE="dup_then_complete"), text=True,
            ))
            self.assertEqual([r["id"] for r in dup_out], [10, 11, 12])
            self.assertEqual(drift_cnt.read_text().strip(), "2")
            # M5: persistent identical short pages MUST fail closed (exit 2) instead of silently accepting omission!
            drift_cnt.unlink()
            res_persist = subprocess.run(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-active-runs", "release-train.yml", "main"],
                env=dict(drift_env, MOCK_DRIFT_MODE="persistent"), capture_output=True, text=True,
            )
            self.assertEqual(res_persist.returncode, 2); self.assertIn("pagination reconciliation", res_persist.stderr)
            self.assertEqual(drift_cnt.read_text().strip(), "3")
            # H5: if a run finishes mid-pagination (attempt 1 total_count=3, attempt 2 total_count=2 with [10,11]),
            # fresh consistent pass succeeds with [10,11]!
            drift_cnt.unlink()
            shrink_out = json.loads(subprocess.check_output(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-active-runs", "release-train.yml", "main"],
                env=dict(drift_env, MOCK_DRIFT_MODE="shrink_mid_page"), text=True,
            ))
            self.assertEqual([r["id"] for r in shrink_out], [10, 11])
            self.assertEqual(drift_cnt.read_text().strip(), "2")
            drift_cnt.unlink()
            res_shrink_stale = subprocess.run(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-active-runs", "release-train.yml", "main"],
                env=dict(drift_env, MOCK_DRIFT_MODE="shrink_stale_reject"), capture_output=True, text=True,
            )
            self.assertEqual(res_shrink_stale.returncode, 2)
            # H3 + H5 + L11: wait_for_run_job uses gh_list_run_jobs_reconciled and fails closed at poll_deadline on pagination drift
            # (with >= 2s wall-clock margin so fractional second boundaries never expire before attempt 1 runs).
            res_wait_drift = subprocess.run(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--wait-for-run-job", "Missing Job", "", str(int(time.time()) + 2)],
                env=dict(b_env, GITHUB_RUN_ID="70", GH_API_RETRY_DELAY="0"), capture_output=True, text=True,
            )
            self.assertNotEqual(res_wait_drift.returncode, 0); self.assertIn("remained incomplete", res_wait_drift.stderr)
            # M9: gh_list_run_jobs_reconciled fails closed when total_count exceeds distinct job IDs.
            res_jobs_inc = subprocess.run(
                [str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-run-jobs", "70"],
                env=b_env, capture_output=True, text=True,
            )
            self.assertEqual(res_jobs_inc.returncode, 2); self.assertIn("remained incomplete", res_jobs_inc.stderr)
            # M1 + M2 + M7 + L7: wait-ts-publish-turn.sh recovers from transient 503 AND per-attempt timeout (125) on next poll!
            flaky_bin = Path(tmp) / "flaky-bin"; flaky_bin.mkdir(); flaky_cnt = Path(tmp) / "flaky-cnt"
            (flaky_bin / "gh").write_text(f"""#!/usr/bin/env bash
ep="${{!#}}"
case "$ep" in
  *actions/runs/99/jobs*) echo '[{{"total_count":1,"jobs":[{{"id":990,"name":"Publish stable TypeScript packages to npm","status":"in_progress","steps":[{{"name":"Acquire npm publish turn","status":"in_progress","started_at":"2026-12-24T01:00:10Z"}},{{"name":"Publish to npm","status":"queued"}}]}}]}}]' ;;
  *release-train.yml/runs*status=in_progress*)
    c=$(cat "{flaky_cnt}" 2>/dev/null || echo 0); c=$((c + 1)); echo "$c" > "{flaky_cnt}"
    if [ "${{MOCK_NON_ARRAY:-false}}" = "true" ]; then echo '{{"not":"an-array"}}'; exit 0; fi
    if [ "${{MOCK_TIMEOUT_ONCE:-false}}" = "true" ] && [ "$c" -eq 1 ]; then sleep 2; exit 0; fi
    if [ "${{MOCK_TIMEOUT_ONCE:-false}}" != "true" ] && [ "$c" -le 3 ]; then echo "HTTP 503" >&2; exit 1; fi
    echo '[{{"total_count":0,"workflow_runs":[]}}]'
    ;;
  *) echo '[{{"total_count":0,"workflow_runs":[]}}]' ;;
esac
""")
            (flaky_bin / "gh").chmod(0o755)
            flaky_env = dict(b_env, PATH=f"{flaky_bin}:{os.environ.get('PATH', '')}", TS_PUBLISH_TURN_TIMEOUT_SECONDS="10", TS_PUBLISH_TURN_POLL_SECONDS="0", TS_PUBLISH_TURN_MAX_API_ERRORS="3")
            subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=flaky_env, check=True, capture_output=True)
            self.assertEqual(flaky_cnt.read_text().strip(), "4")
            flaky_cnt.unlink()
            res_to_rec = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(flaky_env, MOCK_TIMEOUT_ONCE="true", GH_API_TIMEOUT="1", GH_API_RETRY_ATTEMPTS="1"), check=True, capture_output=True, text=True)
            self.assertEqual(flaky_cnt.read_text().strip(), "2")
            self.assertIn("per-attempt timeout", res_to_rec.stderr)
            res_nonarr = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(flaky_env, MOCK_NON_ARRAY="true", TS_PUBLISH_TURN_MAX_API_ERRORS="1"), capture_output=True, text=True)
            self.assertNotEqual(res_nonarr.returncode, 0)
            # Watcher job WITH `(v602)` suffix MUST block!
            res_watch = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_WATCH_INPROG='[{"total_count":1,"workflow_runs":[{"id":60,"head_branch":"main","status":"in_progress"}]}]'), capture_output=True, text=True)
            self.assertNotEqual(res_watch.returncode, 0); self.assertIn("watch-mainnet-release.yml (60#600)", res_watch.stderr)
            # Waiting run with active earlier turn blocks.
            res_wait = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_TRAIN_WAITING='[{"total_count":1,"workflow_runs":[{"id":50,"head_branch":"main","status":"waiting"}]}]', MOCK_EARLIER_TURN="true"), capture_output=True, text=True)
            self.assertNotEqual(res_wait.returncode, 0); self.assertIn("release-train.yml (50#500)", res_wait.stderr)
            # M5: a run whose Acquire step already completed (even with a LATER started_at than ours!) while Publish to npm is queued MUST block!
            res_post_turn = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_TRAIN_INPROG='[{"total_count":1,"workflow_runs":[{"id":50,"head_branch":"main","status":"in_progress"}]}]', MOCK_COMPLETED_LATER_TURN="true"), capture_output=True, text=True)
            self.assertNotEqual(res_post_turn.returncode, 0); self.assertIn("release-train.yml (50#500)", res_post_turn.stderr)
            # M13: wait-ts-publish-turn.sh enforces JOB_DEADLINE reserve budget.
            res_jdl = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, JOB_DEADLINE=str(int(time.time()) + 10), TS_PUBLISH_TURN_RESERVE_SECONDS="60"), capture_output=True, text=True)
            self.assertNotEqual(res_jdl.returncode, 0); self.assertIn("Insufficient job budget", res_jdl.stderr)
            res_settle = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, TS_PUBLISH_TURN_TIMEOUT_SECONDS="5", TS_PUBLISH_TURN_SETTLE_SECONDS="20"), capture_output=True, text=True)
            self.assertNotEqual(res_settle.returncode, 0); self.assertIn("settle window", res_settle.stderr)
            self.assertNotEqual(subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_GH_FAIL="true"), capture_output=True).returncode, 0)

        # H1 + M3 + L2: ts-watcher-fallback-state.sh queries active statuses directly, recursively
        # bisects >1,000-run completed windows with frozen upper bound, treats active `Cut GitHub release`
        # as active (M3), and fails closed on 1s saturation!
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"; mock_bin.mkdir(); req_log = Path(tmp) / "fb-requests.log"
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
ep="${{!#}}"; echo "$ep" >> "{req_log}"
empty='[{{"total_count":0,"workflow_runs":[]}}]'; [ "${{MOCK_FB_FAIL:-false}}" != "true" ] || {{ echo "HTTP 503" >&2; exit 1; }}
case "$ep" in
  *watch-mainnet-release.yml/runs*status=in_progress*) echo "${{MOCK_ACT_INPROG:-$empty}}" ;;
  *watch-mainnet-release.yml/runs*status=waiting*) echo "${{MOCK_ACT_WAITING:-$empty}}" ;;
  *watch-mainnet-release.yml/runs*status=requested*) echo "${{MOCK_ACT_REQ:-$empty}}" ;;
  *watch-mainnet-release.yml/runs*status=*) echo "$empty" ;;
  *watch-mainnet-release.yml/runs*created=*)
    if [ "${{MOCK_BISECT:-false}}" = "true" ]; then
      # First full-span per_page=1 probe returns saturated total_count=1500 so bisection triggers;
      # subsequent narrowed half probes/fetches return non-saturated halves sharing boundary run 205!
      if [ ! -f "{tmp}/bisect-hit" ]; then
        touch "{tmp}/bisect-hit"
        echo '{{"total_count":1500,"workflow_runs":[]}}'
      else
        echo '[{{"total_count":1,"workflow_runs":[{{"id":205,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-11-29T03:00:00Z","updated_at":"2026-11-29T03:05:00Z"}}]}}]'
      fi
    elif [ "${{MOCK_DEEP_BISECT:-false}}" = "true" ]; then
      # M2: saturate narrow window containing target second across 2024-01-01..2026-12-24 (depth ~27 > old cap 24!).
      span="${{ep#*created=}}"
      s_iso="${{span%..*}}"; e_iso="${{span#*..}}"
      if [[ "$s_iso" > "2025-06-15T12:00:00Z" ]] || [[ "$e_iso" < "2025-06-15T12:00:00Z" ]]; then
        echo '{{"total_count":0,"workflow_runs":[]}}'
      elif [ "$s_iso" = "$e_iso" ]; then
        echo '[{{"total_count":1,"workflow_runs":[{{"id":205,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2025-06-15T12:00:00Z","updated_at":"2025-06-15T12:05:00Z"}}]}}]'
      else
        echo '{{"total_count":1500,"workflow_runs":[]}}'
      fi
    elif [ "${{MOCK_HUGE_FILE:-}}" != "" ]; then
      cat "$MOCK_HUGE_FILE"
    elif [ "${{MOCK_1S_SAT:-false}}" = "true" ]; then
      echo '{{"total_count":1000,"workflow_runs":[]}}'
    else
      echo "${{MOCK_HIST_RUNS:-$empty}}"
    fi
    ;;
  *runs/201/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2011,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2012,"name":"Publish TypeScript packages to npm (v509)","status":"completed","conclusion":"skipped"}}]}}]' ;;
  *runs/202/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2021,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2022,"name":"Publish TypeScript packages to npm (v509)","status":"waiting","conclusion":null}}]}}]' ;;
  *runs/203/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2031,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2032,"name":"Publish TypeScript packages to npm (v508)","status":"completed","conclusion":"failure"}}]}}]' ;;
  *runs/204/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2041,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2042,"name":"Build bittensor-ts native addons (v509) / Linux linux-arm64-gnu","status":"in_progress","conclusion":null}}]}}]' ;;
  *runs/205/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2051,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2052,"name":"Build bittensor-ts native addons (v509) / macOS darwin-x64","status":"completed","conclusion":"failure"}}]}}]' ;;
  *runs/206/jobs*) echo '[{{"total_count":0,"jobs":[]}}]' ;;
  *runs/207/jobs*) echo '[{{"total_count":3,"jobs":[{{"id":2071,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2072,"name":"Publish TypeScript packages to npm (v509)","status":"completed","conclusion":"failure"}},{{"id":2073,"name":"Publish Python packages to PyPI","status":"waiting","conclusion":null}}]}}]' ;;
  *runs/208/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2081,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2082,"name":"Cut GitHub release v509","status":"in_progress","conclusion":null}}]}}]' ;;
  *runs/209/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2091,"name":"Compare chain spec_version with main","status":"completed"}},{{"id":2092,"name":"Publish TypeScript packages to npm (v507)","status":"completed","conclusion":"failure"}}]}}]' ;;
  *runs/210/jobs*) echo '[{{"total_count":1,"jobs":[{{"id":2101,"name":"Compare chain spec_version with main","status":"completed","conclusion":"success"}}]}}]' ;;
  *runs/211/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2111,"name":"Compare chain spec_version with main","status":"completed","conclusion":"success"}},{{"id":2112,"name":"Publish Python packages to PyPI (v509)","status":"completed","conclusion":"failure"}}]}}]' ;;
  *runs/21*/jobs*) echo '[{{"total_count":2,"jobs":[{{"id":2191,"name":"Compare chain spec_version with main","status":"completed","conclusion":"success"}},{{"id":2192,"name":"Publish TypeScript packages to npm (v501)","status":"completed","conclusion":"failure"}}]}}]' ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            fb_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="300", GH_API_RETRY_DELAY="0")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_ACT_WAITING='[{"total_count":1,"workflow_runs":[{"id":201,"head_branch":"main","status":"waiting"}]}]'), text=True).strip(), "ts_auto_fallback=true")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_ACT_WAITING='[{"total_count":1,"workflow_runs":[{"id":202,"head_branch":"main","status":"waiting"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_ACT_WAITING='[{"total_count":1,"workflow_runs":[{"id":207,"head_branch":"main","status":"waiting"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_ACT_INPROG='[{"total_count":1,"workflow_runs":[{"id":204,"head_branch":"main","status":"in_progress"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            # M3: active `Cut GitHub release v509` AND active peer run whose `check` succeeded before downstream
            # jobs materialized (`scheduling`, run 210) both conservatively prevent duplicate concurrent fallback!
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_ACT_INPROG='[{"total_count":1,"workflow_runs":[{"id":208,"head_branch":"main","status":"in_progress"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_ACT_INPROG='[{"total_count":1,"workflow_runs":[{"id":210,"head_branch":"main","status":"in_progress"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            # M5: --target python blocks on Python failure (211) and ignores unrelated TS failure (205).
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "--target", "python", "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS='[{"total_count":1,"workflow_runs":[{"id":211,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-12-24T02:01:00Z","updated_at":"2026-12-24T02:05:00Z"}]}]'), text=True).strip(), "python_auto_fallback=false")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "--target", "python", "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS='[{"total_count":1,"workflow_runs":[{"id":205,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-12-24T02:01:00Z","updated_at":"2026-12-24T02:05:00Z"}]}]'), text=True).strip(), "python_auto_fallback=true")
            # H1 + L2 + M2: 25-day-old release with >1,000 cron runs probes per_page=1, bisects saturated created= window, and finds failure 205!
            req_log.write_text("")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-11-29T02:00:00Z"], env=dict(fb_env, MOCK_BISECT="true"), text=True).strip(), "ts_auto_fallback=false")
            bisect_reqs = [l for l in req_log.read_text().splitlines() if "created=" in l]
            self.assertGreaterEqual(len(bisect_reqs), 3)
            self.assertIn("per_page=1&created=2026-11-27T02:00:00Z..", bisect_reqs[0])
            # M2: >2-year bisection depth (>24, ~27 levels) succeeds cleanly down to 1s granularity (with empty half skipped via per_page=1!).
            self.assertEqual(subprocess.check_output(
                [str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509"],
                env=dict(fb_env, MOCK_DEEP_BISECT="true", TS_FALLBACK_START_ISO="2024-01-01T00:00:00Z", TS_FALLBACK_UPPER_BOUND_ISO="2026-12-24T02:00:00Z"),
                text=True,
            ).strip(), "ts_auto_fallback=false")
            # H2: >256 KiB workflow-runs JSON payload streams via temp files into jq without ARG_MAX / MAX_ARG_STRLEN errors!
            huge_json = Path(tmp) / "huge-runs.json"
            pad = "x" * 400
            huge_runs = [{"id": 1000 + i, "head_branch": "main", "status": "completed", "conclusion": "success", "created_at": "2026-12-24T01:00:00Z", "updated_at": "2026-12-24T01:05:00Z", "name": pad} for i in range(600)]
            huge_json.write_text(json.dumps([{"total_count": len(huge_runs), "workflow_runs": huge_runs}]))
            self.assertGreater(huge_json.stat().st_size, 256 * 1024)
            self.assertEqual(subprocess.check_output(
                [str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"],
                env=dict(fb_env, MOCK_HUGE_FILE=str(huge_json)), text=True,
            ).strip(), "ts_auto_fallback=true")
            # H1: permanently saturated window fails closed (non-zero exit)!
            res_1s = subprocess.run([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_1S_SAT="true"), capture_output=True, text=True)
            self.assertNotEqual(res_1s.returncode, 0); self.assertIn("saturated", res_1s.stderr)
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS='[{"total_count":1,"workflow_runs":[{"id":203,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-12-24T01:55:00Z","updated_at":"2026-12-24T02:05:00Z"}]}]'), text=True).strip(), "ts_auto_fallback=true")
            # M7: failed runs are scanned newest-first (short-circuiting on 205 without querying 203!),
            # bounded by TS_FALLBACK_MAX_JOB_QUERIES, and cached across passes via TS_FALLBACK_CACHE_FILE.
            req_log.write_text("")
            two_failed = json.dumps([{"total_count": 2, "workflow_runs": [
                {"id": 203, "head_branch": "main", "status": "completed", "conclusion": "failure", "created_at": "2026-12-24T01:50:00Z", "updated_at": "2026-12-24T01:55:00Z"},
                {"id": 205, "head_branch": "main", "status": "completed", "conclusion": "failure", "created_at": "2026-12-24T02:01:00Z", "updated_at": "2026-12-24T02:05:00Z"},
            ]}])
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS=two_failed), text=True).strip(), "ts_auto_fallback=false")
            job_reqs = [l for l in req_log.read_text().splitlines() if "/jobs" in l]
            self.assertEqual(len(job_reqs), 1); self.assertIn("runs/205/jobs", job_reqs[0])
            two_unrelated = json.dumps([{"total_count": 2, "workflow_runs": [
                {"id": 203, "head_branch": "main", "status": "completed", "conclusion": "failure", "created_at": "2026-12-24T01:50:00Z", "updated_at": "2026-12-24T01:55:00Z"},
                {"id": 209, "head_branch": "main", "status": "completed", "conclusion": "failure", "created_at": "2026-12-24T02:01:00Z", "updated_at": "2026-12-24T02:05:00Z"},
            ]}])
            # M8: even when query budget is exhausted mid-scan, partial progress is persisted in TS_FALLBACK_CACHE_FILE
            # so the next pass finishes with only the remaining uncached run!
            fb_partial_cache = Path(tmp) / "fb-partial-cache.json"
            res_budget = subprocess.run([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS=two_unrelated, TS_FALLBACK_MAX_JOB_QUERIES="1", TS_FALLBACK_CACHE_FILE=str(fb_partial_cache)), capture_output=True, text=True)
            self.assertNotEqual(res_budget.returncode, 0); self.assertIn("Exceeded max job-list queries", res_budget.stderr)
            self.assertTrue(fb_partial_cache.is_file())
            partial_data = json.loads(fb_partial_cache.read_text())
            self.assertEqual(len([k for k in partial_data if k != "__clean_windows"]), 1)
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS=two_unrelated, TS_FALLBACK_MAX_JOB_QUERIES="1", TS_FALLBACK_CACHE_FILE=str(fb_partial_cache)), text=True).strip(), "ts_auto_fallback=true")
            # M4: even when failed-run history (6 runs) exceeds cache_max_entries (2) by 3x, compact __clean_windows
            # advances monotonically without cycling (completing in 3 passes of 2 queries)!
            six_unrelated = json.dumps([{"total_count": 6, "workflow_runs": [
                {"id": 212 + i, "head_branch": "main", "status": "completed", "conclusion": "failure",
                 "created_at": f"2026-12-23T01:0{i}:00Z", "updated_at": f"2026-12-23T01:0{i}:30Z"}
                for i in range(6)
            ]}])
            fb_cycle_cache = Path(tmp) / "fb-cycle-cache.json"
            cycle_env = dict(fb_env, MOCK_HIST_RUNS=six_unrelated, TS_FALLBACK_MAX_JOB_QUERIES="2", TS_FALLBACK_CACHE_MAX_ENTRIES="2", TS_FALLBACK_CACHE_FILE=str(fb_cycle_cache))
            for pass_idx in range(2):
                r_p = subprocess.run([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=cycle_env, capture_output=True, text=True)
                self.assertNotEqual(r_p.returncode, 0, msg=f"pass {pass_idx + 1} should hit query cap")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=cycle_env, text=True).strip(), "ts_auto_fallback=true")
            req_log.write_text("")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=cycle_env, text=True).strip(), "ts_auto_fallback=true")
            self.assertEqual(len([l for l in req_log.read_text().splitlines() if "/jobs" in l]), 0)
            fb_cache_file = Path(tmp) / "fb-cache.json"
            req_log.write_text("")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS=two_unrelated, TS_FALLBACK_CACHE_FILE=str(fb_cache_file)), text=True).strip(), "ts_auto_fallback=true")
            self.assertEqual(len([l for l in req_log.read_text().splitlines() if "/jobs" in l]), 2)
            req_log.write_text("")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_HIST_RUNS=two_unrelated, TS_FALLBACK_CACHE_FILE=str(fb_cache_file)), text=True).strip(), "ts_auto_fallback=true")
            self.assertEqual(len([l for l in req_log.read_text().splitlines() if "/jobs" in l]), 0)
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_ACT_REQ='[{"total_count":1,"workflow_runs":[{"id":206,"head_branch":"main","status":"requested"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertNotEqual(subprocess.run([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509"], env=dict(fb_env, MOCK_FB_FAIL="true"), capture_output=True).returncode, 0)

        # L1 (lazy streaming rejects gzip bomb before decompression), L4 + L16 + L25 (release_archive.py stream-cap,
        # artifact size pre-check, verify_train_manifest_attestation repo ID), and select-ts-dist-artifact.sh error classification.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); bad_zip = root / "bad.zip"
            with zipfile.ZipFile(bad_zip, "w") as zf:
                zf.writestr("../escape.txt", b"x")
            self.assertNotEqual(subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "extract-zip", str(bad_zip), str(root / "out")], capture_output=True).returncode, 0)
            # H1: validate_flat_zip(..., allow_dirs=True) MUST validate directory entries (rejecting symlink dirs,
            # traversal, absolute paths, backslashes, nested dirs, and non-zero-size dirs) while allowing clean flat dirs!
            ok_dir_zip = root / "ok-dir.zip"
            with zipfile.ZipFile(ok_dir_zip, "w") as zf:
                zf.writestr("sub/", b"")
                zf.writestr("file.txt", b"ok")
            subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "extract-zip", str(ok_dir_zip), str(root / "ok-dir-out"), "--allow-dirs"], check=True, capture_output=True)
            self.assertEqual((root / "ok-dir-out" / "file.txt").read_bytes(), b"ok")
            for idx, (zname, zmode, zbody) in enumerate((
                ("../evil/", 0o040755, b""),
                ("/abs/", 0o040755, b""),
                ("a/b/", 0o040755, b""),
                ("foo\\bar/", 0o040755, b""),
                ("symdir/", stat.S_IFLNK | 0o777, b""),
                ("payloaddir/", 0o040755, b"sneaky"),
            )):
                bz = root / f"baddir-{idx}.zip"
                with zipfile.ZipFile(bz, "w") as zf:
                    zi = zipfile.ZipInfo(zname)
                    zi.external_attr = zmode << 16
                    zf.writestr(zi, zbody)
                with zipfile.ZipFile(bz) as zf:
                    with self.assertRaises(ValueError, msg=f"H1: must reject dir entry {zname!r} mode={oct(zmode)}"):
                        release_archive.validate_flat_zip(zf, allow_dirs=True)
            # H2: inspect_npm_tarball & verifyTarball MUST exclude directory entries from regular file `entries`,
            # rejecting a directory masquerading as a required file (e.g. package/LICENSE or package/dist/index.js).
            dir_masq_tgz = root / "dir-masq.tgz"
            with tarfile.open(dir_masq_tgz, "w:gz") as tf:
                d_info = tarfile.TarInfo(name="package/LICENSE")
                d_info.type = tarfile.DIRTYPE
                tf.addfile(d_info)
                p_bytes = json.dumps({"name": "@bittensor/sdk", "version": TEST_VERSION}).encode()
                p_info = tarfile.TarInfo(name="package/package.json"); p_info.size = len(p_bytes)
                tf.addfile(p_info, io.BytesIO(p_bytes))
            insp_dir = release_archive.inspect_npm_tarball(dir_masq_tgz)
            self.assertNotIn("package/LICENSE", insp_dir["entries"])
            self.assertIn("package/package.json", insp_dir["entries"])
            # M17 + M18 + L14 + L15: shared release_archive.py helpers for toolchain matching, dotted versions, spec parsing & SDK normalization.
            self.assertEqual(release_archive.compare_dotted_versions("11.0.0", "11.0"), 0)
            self.assertEqual(release_archive.compare_dotted_versions("11.0.1", "11.0"), 1)
            self.assertEqual(release_archive.normalize_stable_sdk_version("1.2.3.dev0"), "1.2.3")
            self.assertEqual(release_archive.parse_runtime_spec_version("    spec_version: 509,\n"), 509)
            self.assertEqual(release_archive.match_installed_rust_toolchain("1.88.0", "1.88.0-x86_64-unknown-linux-gnu (default)\n"), "1.88.0-x86_64-unknown-linux-gnu")
            # L16: stream-cap writes up to limit and rejects + deletes partial output on overflow!
            cap_ok = root / "cap-ok.bin"; cap_bad = root / "cap-bad.bin"
            subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "stream-cap", str(cap_ok), "10"], input=b"0123456789", check=True)
            self.assertEqual(cap_ok.read_bytes(), b"0123456789")
            res_cap = subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "stream-cap", str(cap_bad), "10"], input=b"0123456789X", capture_output=True)
            self.assertNotEqual(res_cap.returncode, 0); self.assertFalse(cap_bad.exists())
            # L1 + L11: real 300 MiB gzip bomb (tiny on disk) rejected deterministically via lazy tf.next()
            # reading < 256 KiB from the underlying stream (no wall-clock threshold flakiness!).
            bomb = root / "bomb.tgz"
            with tarfile.open(bomb, "w:gz", compresslevel=1) as tf:
                info = tarfile.TarInfo(name="package/bomb.bin"); info.size = 300 * 1024 * 1024
                class _ZeroStream(io.RawIOBase):
                    def __init__(self, n: int): self.rem = n
                    def read(self, sz: int = -1) -> bytes:
                        n = self.rem if sz < 0 else min(sz, self.rem); self.rem -= n; return b"\x00" * n
                tf.addfile(info, _ZeroStream(info.size))
            class _CountingReader(io.RawIOBase):
                def __init__(self, fh): self.fh = fh; self.bytes_read = 0
                def readable(self) -> bool: return True
                def readinto(self, b):
                    data = self.fh.read(len(b))
                    self.bytes_read += len(data)
                    b[: len(data)] = data
                    return len(data)
            with bomb.open("rb") as raw_fh:
                cr = _CountingReader(raw_fh)
                with tarfile.open(fileobj=cr, mode="r|gz") as tf:
                    with self.assertRaisesRegex(ValueError, "size limit"):
                        list(release_archive._iter_validated_tar(tf, bomb.name))
                self.assertLess(cr.bytes_read, 256 * 1024, f"bomb read {cr.bytes_read} bytes; should abort on header")
            for sub in (["inspect-npm-tar", str(bomb)], ["read-tar", str(bomb), "package/bomb.bin"], ["extract-tar", str(bomb), str(root / "bomb-out")]):
                res_bomb = subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), *sub], capture_output=True, text=True, timeout=10)
                self.assertNotEqual(res_bomb.returncode, 0); self.assertIn("size limit", res_bomb.stderr)

            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION); good_dist = root / "good-dist"
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(good_dist), "--license", str(license_path), "--source-commit", TEST_COMMIT], check=True, capture_output=True)
            good_zip = root / "good.zip"
            with zipfile.ZipFile(good_zip, "w") as zf:
                for f in sorted(good_dist.iterdir()):
                    zf.write(f, f.name)
            # L16 + L17: --strict-ts-dist accepts exact 6-file layout, rejects extra/missing files,
            # and validate_flat_zip enforces entry-count & filename-bytes ceilings.
            subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "extract-zip", str(good_zip), str(root / "strict-ok"), "--strict-ts-dist"], check=True, capture_output=True)
            extra_zip = root / "extra.zip"
            with zipfile.ZipFile(extra_zip, "w") as zf:
                for f in sorted(good_dist.iterdir()):
                    zf.write(f, f.name)
                zf.writestr("extra.txt", b"unexpected")
            res_extra_zip = subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "extract-zip", str(extra_zip), str(root / "strict-bad"), "--strict-ts-dist"], capture_output=True, text=True)
            self.assertNotEqual(res_extra_zip.returncode, 0); self.assertIn("must contain manifest.json plus exactly", res_extra_zip.stderr)
            # L9: >1 MiB manifest.json is rejected by both extract-zip --strict-ts-dist and verify_ts_manifest!
            huge_m_zip = root / "huge-manifest.zip"
            with zipfile.ZipFile(huge_m_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
                for f in sorted(good_dist.iterdir()):
                    if f.name == "manifest.json":
                        zf.writestr("manifest.json", b" " * (release_archive.MAX_MANIFEST_BYTES + 1))
                    else:
                        zf.write(f, f.name)
            res_hm_zip = subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "extract-zip", str(huge_m_zip), str(root / "strict-hm"), "--strict-ts-dist"], capture_output=True, text=True)
            self.assertNotEqual(res_hm_zip.returncode, 0); self.assertIn("exceeds size limit", res_hm_zip.stderr)
            huge_m_dir = root / "huge-m-dir"; shutil.copytree(good_dist, huge_m_dir)
            (huge_m_dir / "manifest.json").write_bytes(b" " * (release_archive.MAX_MANIFEST_BYTES + 1))
            with self.assertRaisesRegex(ValueError, "exceeds size limit"):
                release_archive.verify_ts_manifest(huge_m_dir)
            missing_zip = root / "missing.zip"
            with zipfile.ZipFile(missing_zip, "w") as zf:
                for f in sorted(good_dist.iterdir())[:-1]:
                    zf.write(f, f.name)
            self.assertNotEqual(subprocess.run(["python3", str(SCRIPTS_DIR / "release_archive.py"), "extract-zip", str(missing_zip), str(root / "strict-miss"), "--strict-ts-dist"], capture_output=True).returncode, 0)
            with zipfile.ZipFile(good_zip) as zf:
                with self.assertRaisesRegex(ValueError, "entry count exceeds limit"):
                    release_archive.validate_flat_zip(zf, max_entries=2)
                with self.assertRaisesRegex(ValueError, "filename bytes exceed limit"):
                    release_archive.validate_flat_zip(zf, max_filename_bytes=10)
            sel_scripts = root / "scripts"; shutil.copytree(SCRIPTS_DIR, sel_scripts)
            (sel_scripts / "check-ts-release.py").write_text(f"""#!/usr/bin/env python3
import os, subprocess, sys
if len(sys.argv) > 1 and sys.argv[1] in ("--semver", "--resolve-targets", "--validate-optional-deps", "--validate-publish-args"):
    sys.exit(subprocess.run([sys.executable, {json.dumps(str(SCRIPTS_DIR / "check-ts-release.py"))}, *sys.argv[1:]]).returncode)
sys.stderr.write(os.environ.get("MOCK_CHECK_MSG", ""))
sys.exit(int(os.environ.get("MOCK_CHECK_RC", "0")))
""")
            (sel_scripts / "check-ts-release.py").chmod(0o755)
            mock_bin = root / "sel-bin"; mock_bin.mkdir(); sel_log = root / "sel-gh.log"
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
echo "$*" >> "{sel_log}"
if [ "$1" = "attestation" ]; then
  printf '[{{"verificationResult":{{"signature":{{"certificate":{{"sourceRepositoryIdentifier":"%s"}}}}}}}}]\\n' "${{MOCK_ATTEST_REPO_ID:-{TEST_REPO_ID}}}"
  exit 0
fi
case "${{!#}}" in
  *artifacts/111/zip*) echo corrupt ;;
  *artifacts/222/zip*) cat "{good_zip}" ;;
  *artifacts/333/zip*) echo "SHOULD_NOT_DOWNLOAD_OVERSIZED" >&2; exit 99 ;;
  *artifacts/111) echo '{{"expired":false,"size_in_bytes":1000}}' ;;
  *artifacts/222) echo '{{"expired":false,"size_in_bytes":1000}}' ;;
  *artifacts/333) echo '{{"expired":false,"size_in_bytes":999999999}}' ;;
  *) exit 1 ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            out_file = root / "gh-out"
            sel_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_REPOSITORY_ID=TEST_REPO_ID, TS_ARTIFACT_IDS="333,111,222", TS_VERSION=TEST_VERSION, RELEASE_SHA=TEST_COMMIT, PACKAGE_JSON=str(sdk_dir / "package.json"), OUT_DIR=str(root / "selected"), GITHUB_OUTPUT=str(out_file), GH_API_RETRY_DELAY="0")
            subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=sel_env, check=True, capture_output=True)
            self.assertIn("manifest_sha256=", out_file.read_text())
            # L16: oversized artifact 333 MUST be skipped via metadata check before downloading its /zip!
            self.assertNotIn("artifacts/333/zip", sel_log.read_text())
            # L4 + L25: mismatched sourceRepositoryIdentifier fails manifest attestation verification!
            res_rid = subprocess.run([str(sel_scripts / "gh-api-retry.sh"), "--verify-manifest-attestation", str(good_dist / "manifest.json"), TEST_COMMIT], env=dict(sel_env, MOCK_ATTEST_REPO_ID="999999"), capture_output=True, text=True)
            self.assertNotEqual(res_rid.returncode, 0); self.assertIn("sourceRepositoryIdentifier", res_rid.stderr)
            res_inc = subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=dict(sel_env, TS_ARTIFACT_IDS="111,222", MOCK_CHECK_RC="1", MOCK_CHECK_MSG="dist.integrity mismatch"), capture_output=True, text=True)
            self.assertEqual(res_inc.returncode, 2); self.assertIn("inconclusive", res_inc.stderr)
            res_dl = subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=dict(sel_env, TS_ARTIFACT_IDS="111"), capture_output=True, text=True)
            self.assertEqual(res_dl.returncode, 2)
            res_mm = subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=dict(sel_env, TS_ARTIFACT_IDS="222", MOCK_CHECK_RC="1", MOCK_CHECK_MSG="dist.integrity mismatch"), capture_output=True, text=True)
            self.assertEqual(res_mm.returncode, 1); self.assertIn("dist.integrity mismatch", res_mm.stderr)
            res_t = subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=dict(sel_env, MOCK_CHECK_RC="2"), capture_output=True, text=True)
            self.assertEqual(res_t.returncode, 2); self.assertIn("Transient npm registry", res_t.stderr)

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
            staged_extra = dict(staged, optionalDependencies={**staged["optionalDependencies"], "@bittensor/sdk-extra": pkg["version"]})
            (Path(tmp) / "package.json").write_text(json.dumps(staged_extra))
            res_extra = subprocess.run(["node", guard], cwd=tmp, capture_output=True, text=True)
            self.assertNotEqual(res_extra.returncode, 0); self.assertIn("optionalDependencies mismatch", res_extra.stderr)
            insp = json.loads(subprocess.check_output([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--inspect-package", str(sdk_root / "package.json"), "--allow-private"], text=True))
            self.assertEqual(insp, {"private": False, "version": pkg["version"]})
            for bad_targets, needle in (
                ([*pkg["napi"]["targets"], "x86_64-pc-windows-msvc"], "Unknown napi target triple"),
                ([*pkg["napi"]["targets"], pkg["napi"]["targets"][0]], "Duplicate napi target triple"),
                (pkg["napi"]["targets"][:-1], "missing expected catalog targets"),
            ):
                staged["napi"] = dict(pkg["napi"], targets=bad_targets)
                (Path(tmp) / "package.json").write_text(json.dumps(staged))
                bad = subprocess.run(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "targets", "--package-json", str(Path(tmp) / "package.json")], capture_output=True, text=True)
                self.assertNotEqual(bad.returncode, 0); self.assertIn(needle, bad.stderr)
            staged["napi"] = dict(pkg["napi"], targets=[*pkg["napi"]["targets"], "x86_64-pc-windows-msvc"])
            (Path(tmp) / "package.json").write_text(json.dumps(staged))
            bad = subprocess.run(["node", guard], cwd=tmp, capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0); self.assertIn("Unknown napi target triple", bad.stderr)
            # L3: check-publish-layout.cjs delegates target validation to ts-dist-lib.cjs (consistent
            # canonical-set validation without conflicting ordering rules), while repo package.json matches catalog order.
            self.assertEqual(pkg["napi"]["targets"], [t["triple"] for t in TARGETS])
            staged["napi"] = dict(pkg["napi"], targets=list(reversed(pkg["napi"]["targets"])))
            (Path(tmp) / "package.json").write_text(json.dumps(staged))
            subprocess.run(["node", guard], cwd=tmp, check=True)

    def test_prepare_relabel_real_npm_and_publish_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            # L15: >1.5 MiB native.generated.d.ts must read cleanly without ENOBUFS!
            (native_dir / "native.generated.d.ts").write_text("export function bindingVersion(): string\n" + "// pad\n" * 240_000)
            stable_dist, rc_dist = root / "stable-dist", root / "rc-dist"
            stable_dist.mkdir(); (stable_dist / "unrelated-0.0.1.tgz").write_bytes(b"keep-me")
            # L9: preserve sibling-named tarballs like bittensor-sdk-utils-1.0.0.tgz while cleaning exact stale packages!
            (stable_dist / "bittensor-sdk-utils-1.0.0.tgz").write_bytes(b"keep-sibling")
            (stable_dist / "bittensor-sdk-0.0.1.tgz").write_bytes(b"stale")
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(stable_dist), "--license", str(license_path), "--source-commit", TEST_COMMIT], check=True)
            self.assertTrue((stable_dist / "unrelated-0.0.1.tgz").exists())
            self.assertTrue((stable_dist / "bittensor-sdk-utils-1.0.0.tgz").exists())
            self.assertFalse((stable_dist / "bittensor-sdk-0.0.1.tgz").exists())
            # L1: verify commitStagedFiles performs atomic sibling swap (preserving unrelated files,
            # cleaning stale managed tarballs, and leaving no leftover staging temp directories).
            self.assertEqual([p.name for p in root.iterdir() if p.name.startswith(".stable-dist-")], [])
            # M14: smoke-test-ts-tarballs.cjs routes direct & addon-free installs through tarballPaths when --stub-external-deps is set.
            smoke_src = (SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs").read_text()
            self.assertIn("tarballPaths.get(platformEntry.filename)", smoke_src)
            self.assertIn("tarballPaths.get(mainEntry.filename)", smoke_src)
            # H2: end-to-end verifyManifestAndTarballs rejects a main tarball where a required file
            # (package/dist/index.js or package/LICENSE under --expect-license) is replaced by a directory!
            for dir_member, extra_flags, needle in (
                ("package/dist/index.js", [], "missing required entry package/dist/index.js"),
                ("package/LICENSE", ["--expect-license"], "missing package/LICENSE"),
            ):
                h2_dir = root / f"h2-dir-{Path(dir_member).name}"; shutil.copytree(stable_dist, h2_dir)
                h2_m = json.loads((h2_dir / "manifest.json").read_text())
                h2_tgz = h2_dir / h2_m["packages"][-1]["filename"]
                with tarfile.open(h2_tgz, "r:gz") as rf:
                    h2_members = [(m, rf.extractfile(m).read() if m.isfile() else None) for m in rf.getmembers()]
                with tarfile.open(h2_tgz, "w:gz") as wf:
                    for m, data in h2_members:
                        if m.name == dir_member:
                            dm = tarfile.TarInfo(name=dir_member); dm.type = tarfile.DIRTYPE
                            wf.addfile(dm)
                        else:
                            wf.addfile(m, io.BytesIO(data) if data is not None else None)
                h2_raw = h2_tgz.read_bytes()
                h2_m["packages"][-1]["sha256"] = hashlib.sha256(h2_raw).hexdigest()
                h2_m["packages"][-1]["bytes"] = len(h2_raw)
                (h2_dir / "manifest.json").write_text(json.dumps(h2_m))
                res_h2 = subprocess.run(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "verify-manifest", "--dist-dir", str(h2_dir), *extra_flags], capture_output=True, text=True)
                self.assertNotEqual(res_h2.returncode, 0, msg=f"H2: expected fail when {dir_member} is a directory")
                self.assertIn(needle, res_h2.stderr)
            manifest_bytes = (stable_dist / "manifest.json").read_bytes()
            manifest_sha256, manifest = hashlib.sha256(manifest_bytes).hexdigest(), json.loads(manifest_bytes)
            # L15: verify readTarballFile succeeds on >1.5 MiB member!
            dts_len = int(subprocess.check_output(["node", "-e", f"console.log(require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))}).readTarballFile({json.dumps(str(stable_dist / manifest['packages'][-1]['filename']))}, 'package/native.generated.d.ts').length)"], text=True).strip())
            self.assertGreater(dts_len, 1_500_000)
            # L13 + L17: verifyTarball rejects tarballs exceeding maxTarballBytes AND total > maxDistributionBytes.
            res_sz = subprocess.run(["node", "-e", f"const l = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))}); l.verifyManifestAndTarballs({json.dumps(str(stable_dist))}, {{ maxTarballBytes: 10 }})"], capture_output=True, text=True)
            self.assertNotEqual(res_sz.returncode, 0); self.assertIn("Invalid bytes", res_sz.stderr)
            res_tot = subprocess.run(["node", "-e", f"const l = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))}); l.verifyManifestAndTarballs({json.dumps(str(stable_dist))}, {{ maxDistributionBytes: 10 }})"], capture_output=True, text=True)
            self.assertNotEqual(res_tot.returncode, 0); self.assertIn("exceeds limit", res_tot.stderr)

            with tarfile.open(stable_dist / manifest["packages"][-1]["filename"], "r:gz") as tf:
                loader_src = tf.extractfile("package/native.cjs").read().decode()
                packed_pkg = json.loads(tf.extractfile("package/package.json").read().decode())
                packed_js = tf.extractfile("package/dist/index.js").read().decode()
                self.assertIn("package/dist/wasm-url.mjs", tf.getnames())
                # L14: package/dist/browser.js (imported by dist/browser.mjs) MUST be present in main tarball.
                self.assertIn("package/dist/browser.js", tf.getnames())
            # L11: reversed napi.targets in package.json still resolves and relabels in canonical catalog order!
            rev_pkg_path = root / "rev-package.json"
            rev_pkg = json.loads((sdk_dir / "package.json").read_text())
            rev_pkg["napi"]["targets"] = list(reversed(rev_pkg["napi"]["targets"]))
            rev_pkg_path.write_text(json.dumps(rev_pkg, indent=2) + "\n")
            self.assertEqual([t["name"] for t in release_archive.resolve_ts_targets(rev_pkg_path)], [t["name"] for t in TARGETS])
            rev_rc_dist = root / "rev-rc-dist"
            subprocess.run(["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(stable_dist), "--out-dir", str(rev_rc_dist), "--version", f"{TEST_VERSION}-rc.43", "--package-json", str(rev_pkg_path)], check=True)
            self.assertEqual([p["name"] for p in json.loads((rev_rc_dist / "manifest.json").read_text())["packages"]], [t["name"] for t in TARGETS] + ["@bittensor/sdk"])
            with tarfile.open(stable_dist / manifest["packages"][0]["filename"], "r:gz") as tf:
                plat_pkg = json.loads(tf.extractfile("package/package.json").read().decode())
            self.assertEqual(packed_pkg["bittensorSourceCommit"], TEST_COMMIT)
            self.assertEqual(plat_pkg["bittensorSourceCommit"], TEST_COMMIT)
            self.assertNotIn("NAPI_RS_ENFORCE_VERSION_CHECK", loader_src)
            self.assertIn(f'const EXPECTED_VERSION = "{TEST_VERSION}"', loader_src)
            self.assertIn("if (bindingPackageVersion !== EXPECTED_VERSION)", loader_src)
            self.assertNotIn("sourceMappingURL=", packed_js)
            self.assertNotIn("overrides", packed_pkg)
            self.assertNotIn("scripts", packed_pkg)

            same_alias = root / "stable-alias"; same_alias.symlink_to(stable_dist)
            res_same = subprocess.run(["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(stable_dist), "--out-dir", str(same_alias), "--version", f"{TEST_VERSION}-rc.42"], capture_output=True, text=True)
            self.assertNotEqual(res_same.returncode, 0); self.assertIn("distinct directories", res_same.stderr)
            rc_dist.mkdir(); (rc_dist / "keep.tgz").write_bytes(b"keep")
            subprocess.run(["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(stable_dist), "--out-dir", str(rc_dist), "--version", f"{TEST_VERSION}-rc.42", "--expected-manifest-sha256", manifest_sha256, "--package-json", str(sdk_dir / "package.json")], check=True)
            self.assertTrue((rc_dist / "keep.tgz").exists())
            rc_manifest_sha256 = hashlib.sha256((rc_dist / "manifest.json").read_bytes()).hexdigest()
            rc_manifest = json.loads((rc_dist / "manifest.json").read_text())
            with tarfile.open(rc_dist / rc_manifest["packages"][-1]["filename"], "r:gz") as tf:
                self.assertEqual(json.loads(tf.extractfile("package/package.json").read().decode())["bittensorSourceCommit"], TEST_COMMIT)

            # M2 + M7: cross-validator parity tests (Python release_archive.verify_ts_manifest AND Node ts-dist-lib.cjs)
            # passing `--dist-dir` explicitly and asserting each exact rejection message!
            for m2_case, m2_needle in (
                ("bool-schema", "Invalid manifest.json"),
                ("omit-abi", "version/ABI mismatch"),
                ("dangling-npmrc", "unexpected .npmrc"),
                ("wrong-commit", "sourceCommit"),
            ):
                m2_dir = root / f"m2-{m2_case}"; shutil.copytree(stable_dist, m2_dir)
                m2_manifest = json.loads((m2_dir / "manifest.json").read_text())
                if m2_case == "bool-schema":
                    m2_manifest["schema"] = True
                    (m2_dir / "manifest.json").write_text(json.dumps(m2_manifest))
                elif m2_case == "omit-abi":
                    del m2_manifest["packages"][-1]["platformArchABI"]
                    (m2_dir / "manifest.json").write_text(json.dumps(m2_manifest))
                elif m2_case == "dangling-npmrc":
                    (m2_dir / ".npmrc").symlink_to("/nonexistent/dangling-npmrc-target")
                exp_commit = "0" * 40 if m2_case == "wrong-commit" else TEST_COMMIT
                with self.assertRaisesRegex(ValueError, m2_needle, msg=f"Python verify_ts_manifest must reject {m2_case}"):
                    release_archive.verify_ts_manifest(m2_dir, expected_source_commit=exp_commit)
                res_node_m2 = subprocess.run(
                    ["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "verify-manifest", "--dist-dir", str(m2_dir), "--expected-source-commit", exp_commit],
                    capture_output=True, text=True,
                )
                self.assertNotEqual(res_node_m2.returncode, 0, msg=f"Node verify-manifest must reject {m2_case}")
                self.assertIn(m2_needle, res_node_m2.stderr, msg=f"Node verify-manifest wrong reason for {m2_case}: {res_node_m2.stderr!r}")

            # L5 (top-level `tag`), L8 (dangling sourceMappingURL in non-entrypoint dist/other.js),
            # M8 (tampered bittensorSourceCommit), L17 (unexpected `scripts`), publishConfig, shadow-root, symlink, .npmrc rejections.
            for case, needle in (
                ("shadow-root", "outside package/"), ("symlink-member", "non-regular tar entry"),
                ("inner-npmrc", "Refusing .npmrc"), ("bad-publish-config", 'publishConfig must strictly be {"access":"public"}'),
                ("top-level-tag", 'must not declare top-level "tag"'), ("injected-scripts", "must not contain scripts"),
                ("bad-source-commit", "bittensorSourceCommit"),
                ("symlink-tarball", "non-regular tarball file"), ("dangling-map-other", "dangling sourceMappingURL"),
            ):
                bad_dir = root / f"bad-{case}"; shutil.copytree(stable_dist, bad_dir)
                bm = json.loads((bad_dir / "manifest.json").read_text())
                pkg_idx = -1 if case == "dangling-map-other" else 0
                target_tgz = bad_dir / bm["packages"][pkg_idx]["filename"]
                if case == "symlink-tarball":
                    rc = root / "real-target.tgz"; shutil.copy2(target_tgz, rc); target_tgz.unlink(); target_tgz.symlink_to(rc)
                elif case in ("bad-publish-config", "top-level-tag", "injected-scripts", "bad-source-commit", "dangling-map-other"):
                    with tarfile.open(target_tgz, "r:gz") as rf:
                        members = [(m, rf.extractfile(m).read() if m.isfile() else None) for m in rf.getmembers()]
                    with tarfile.open(target_tgz, "w:gz") as wf:
                        for m, data in members:
                            if m.name == "package/package.json" and case != "dangling-map-other":
                                p = json.loads(data)
                                if case == "bad-publish-config": p["publishConfig"]["tag"] = "hijack"
                                elif case == "top-level-tag": p["tag"] = "hijack"
                                elif case == "bad-source-commit": p["bittensorSourceCommit"] = "0" * 40
                                else: p["scripts"] = {"postinstall": "evil"}
                                data = json.dumps(p).encode(); m.size = len(data)
                            wf.addfile(m, io.BytesIO(data) if data is not None else None)
                        if case == "dangling-map-other":
                            other = b"exports.x = 1\n//# sourceMappingURL=other.js.map\n"
                            oi = tarfile.TarInfo(name="package/dist/other.js"); oi.size = len(other)
                            wf.addfile(oi, io.BytesIO(other))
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
                    raw = target_tgz.read_bytes(); bm["packages"][pkg_idx]["sha256"] = hashlib.sha256(raw).hexdigest(); bm["packages"][pkg_idx]["bytes"] = len(raw)
                    (bad_dir / "manifest.json").write_text(json.dumps(bm))
                res = subprocess.run(["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(bad_dir), "--out-dir", str(root / f"out-{case}"), "--version", f"{TEST_VERSION}-rc.9"], capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0); self.assertIn(needle, res.stderr)

            mod = load_check_ts_release()
            empty_dir = root / "empty-dist"; empty_dir.mkdir()
            (empty_dir / "manifest.json").write_text(json.dumps({"schema": 1, "version": TEST_VERSION, "packages": []}))
            with self.assertRaises(ValueError):
                mod.preflight_manifest(manifest_path=empty_dir / "manifest.json", version=TEST_VERSION, tag="latest", get_json=lambda _u: None)
            # L7: unknown --package raises ValueError instead of silently succeeding.
            with self.assertRaises(ValueError):
                mod.preflight_manifest(manifest_path=stable_dist / "manifest.json", version=TEST_VERSION, tag="latest", only_package="@bittensor/sdk-nonexistent", get_json=lambda _u: None)
            # M5: contradictory packument (lists version while version endpoint returns 404) -> pending when allow_pending=True, RegistryError when False.
            contra_pack = {"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu": {"name": "@bittensor/sdk-linux-x64-gnu", "dist-tags": {"latest": "2.4.6"}, "versions": {TEST_VERSION: {}}}}
            plan_contra = mod.preflight_manifest(manifest_path=stable_dist / "manifest.json", version=TEST_VERSION, tag="latest", allow_pending=True, verified_manifest_sha256=manifest_sha256, get_json=contra_pack.get)
            self.assertIn("@bittensor/sdk-linux-x64-gnu", plan_contra.get("pending", []))
            self.assertNotIn("@bittensor/sdk-linux-x64-gnu", plan_contra["publish"])
            with self.assertRaisesRegex(mod.RegistryError, "contradictory npm metadata"):
                mod.preflight_manifest(manifest_path=stable_dist / "manifest.json", version=TEST_VERSION, tag="latest", allow_pending=False, verified_manifest_sha256=manifest_sha256, get_json=contra_pack.get)

            # L9: preflight_manifest rejects moving `latest` backward from a newer prerelease (2.5.0-rc.1 > 2.4.7).
            pre_latest_pack = {"https://registry.npmjs.org/@bittensor%2Fsdk": {"name": "@bittensor/sdk", "dist-tags": {"latest": "2.5.0-rc.1"}}}
            with self.assertRaisesRegex(mod.IncompleteRelease, "backward from newer version 2.5.0-rc.1"):
                mod.preflight_manifest(manifest_path=stable_dist / "manifest.json", version=TEST_VERSION, tag="latest", verified_manifest_sha256=manifest_sha256, get_json=pre_latest_pack.get)

            # L22: verified_manifest_sha256 verifies manifest & tarball SHA-256 directly in Python (0 Node subprocess spawns!).
            with mock.patch.object(mod, "_run_dist_lib", wraps=mod._run_dist_lib) as spy_dist:
                plan_fast = mod.preflight_manifest(manifest_path=stable_dist / "manifest.json", version=TEST_VERSION, tag="latest", verified_manifest_sha256=manifest_sha256, get_json=lambda _u: None)
                self.assertEqual(len(plan_fast["publish"]), 5)
                self.assertEqual(spy_dist.call_count, 0)
            with self.assertRaises(ValueError):
                mod.preflight_manifest(manifest_path=stable_dist / "manifest.json", version=TEST_VERSION, tag="latest", verified_manifest_sha256="0" * 64, get_json=lambda _u: None)

            mock_bin = root / "mock-gh-bin"; mock_bin.mkdir(); write_mock_gh_verify(mock_bin)
            gh_path = f"{mock_bin}:{os.environ.get('PATH', '')}"
            sris = {e["name"]: sha512_sri_and_hex((stable_dist / e["filename"]).read_bytes()) for e in manifest["packages"]}
            # L12: post-publish check_release with --expected-manifest verifies dist.integrity matches approved local tarballs.
            full_present, full_tgz = build_registry_fixture(mod, TEST_VERSION)
            with self.assertRaisesRegex(mod.IncompleteRelease, "dist.integrity mismatch"):
                mod.check_release(version=TEST_VERSION, expected_tag="latest", expected_manifest=stable_dist / "manifest.json", verified_manifest_sha256=manifest_sha256, get_json=full_present.get, get_bytes=full_tgz.get, verify_bundle=lambda p, b, **_k: b["_testGhResult"])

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
            # L5: verify --python-bin propagates PYTHON_BIN cleanly to ts-dist-lib.cjs helpers!
            py_marker = root / "custom-py-used"
            custom_py = root / "custom-python"
            custom_py.write_text(f"#!/usr/bin/env bash\necho used >> {json.dumps(str(py_marker))}\nexec {json.dumps(sys.executable)} \"$@\"\n")
            custom_py.chmod(0o755)
            subprocess.run(["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION, "--expected-manifest-sha256", manifest_sha256, "--expected-source-commit", TEST_COMMIT, "--expected-commit", TEST_COMMIT, "--repository-id", TEST_REPO_ID, "--registry", reg.origin, "--python-bin", str(custom_py), "--dry-run", "--allow-old-npm"], cwd=poison_cwd, env=real_npm_env, check=True)
            self.assertTrue(py_marker.exists())
            self.assertGreaterEqual(len(py_marker.read_text().splitlines()), 2)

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
            base_cmd = ["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION, "--expected-manifest-sha256", manifest_sha256, "--expected-source-commit", TEST_COMMIT, "--expected-commit", TEST_COMMIT, "--repository-id", TEST_REPO_ID, "--registry", reg.origin, "--npm-bin", str(mock_npm), "--conflict-retry-ms", "10"]
            gh_env = dict(os.environ, PATH=gh_path)

            # L11 (SemVer ranges `1.x`, `x`, `v1.x`), M7 (--deadline), and numeric option validation.
            old_beta = subprocess.run(base_cmd, env=dict(gh_env, MOCK_NPM_VERSION="11.5.1-beta.0"), capture_output=True, text=True)
            self.assertNotEqual(old_beta.returncode, 0); self.assertIn("11.5.1", old_beta.stderr)
            for bad_args, needle in (
                (["--tag", "."], "Invalid or disallowed --tag"),
                (["--tag", ".."], "Invalid or disallowed --tag"),
                (["--tag", "1.2.3rc1"], "Invalid or disallowed --tag"),
                (["--tag", "beta"], "Invalid or disallowed --tag"),
                (["--tag", "v1.4"], "Invalid or disallowed --tag"),
                (["--tag", "1.x"], "Invalid or disallowed --tag"),
                (["--tag", "1.X"], "Invalid or disallowed --tag"),
                (["--tag", "v1.x"], "Invalid or disallowed --tag"),
                (["--tag", "x"], "Invalid or disallowed --tag"),
                (["--tag", "1.2.x"], "Invalid or disallowed --tag"),
                (["--conflict-retries", "abc"], "Invalid --conflict-retries"),
                (["--conflict-retry-ms=-5"], "Invalid --conflict-retry-ms"),
                (["--deadline", "1"], "Job deadline reached"),
            ):
                bad_cli = subprocess.run([*base_cmd, *bad_args], env=gh_env, capture_output=True, text=True)
                self.assertNotEqual(bad_cli.returncode, 0, msg=f"expected fail for {bad_args}"); self.assertIn(needle, bad_cli.stderr)

            # Single consolidated retry loop (_preflight_with_wait) across --match-published-dir & publish-ts-npm.cjs.
            match_polls = {"n": 0, "mode": "clear_on_2"}
            def match_handler(req_path: str):
                parts = req_path.lstrip("/").split("/"); pkg = parts[0].replace("%2F", "/").replace("%2f", "/")
                if req_path.startswith("/-/npm/v1/attestations/"):
                    if match_polls["mode"] == "att_404":
                        return (404, {}, b"{}")
                    doc = state["attestations"].get(req_path)
                    return (200, {"Content-Type": "application/json"}, json.dumps(doc).encode()) if doc else (404, {}, b"{}")
                if pkg != "@bittensor/sdk-linux-x64-gnu":
                    return (404, {}, b"{}")
                if len(parts) == 1:
                    tag_v = "2.4.6" if match_polls["mode"] == "stale_tag" else TEST_VERSION
                    return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "dist-tags": {"latest": tag_v}}).encode())
                match_polls["n"] += 1
                sri = "sha512-" + "Z" * 86 + "==" if match_polls["mode"] == "mismatch" else sris[pkg][0]
                dist_obj = {"integrity": sri, "tarball": f"{match_reg.origin}/{pkg}/-/x.tgz"}
                if match_polls["mode"] in ("mismatch", "stale_tag", "att_404") or (match_polls["mode"] == "clear_on_2" and match_polls["n"] >= 2):
                    dist_obj["attestations"] = {"url": f"{match_reg.origin}/-/npm/v1/attestations/@bittensor%2Fsdk-linux-x64-gnu@{TEST_VERSION}"}
                return (200, {"Content-Type": "application/json"}, json.dumps({"name": pkg, "version": TEST_VERSION, "dist": dist_obj}).encode())
            match_reg = _MockRegistryServer(match_handler); self.addCleanup(match_reg.close)
            m_cmd = ["python3", str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--match-published-dir", str(stable_dist), "--registry", match_reg.origin, "--wait-attempts", "3", "--wait-interval-seconds", "0.01"]
            self.assertEqual(subprocess.run(m_cmd, env=gh_env, capture_output=True).returncode, 0)
            self.assertEqual(match_polls["n"], 2)
            # M2: absent dist.attestations on final attempt of --match-published-dir returns exit 2 (transient), NEVER exit 1!
            match_polls["n"], match_polls["mode"] = 0, "att_absent"
            self.assertEqual(subprocess.run(m_cmd, env=gh_env, capture_output=True).returncode, 2)
            self.assertEqual(match_polls["n"], 3)
            match_polls["n"], match_polls["mode"] = 0, "att_404"
            self.assertEqual(subprocess.run(m_cmd, env=gh_env, capture_output=True).returncode, 2)
            self.assertEqual(match_polls["n"], 3)
            match_polls["n"], match_polls["mode"] = 0, "stale_tag"
            res_tag = subprocess.run(m_cmd, env=gh_env, capture_output=True, text=True)
            self.assertEqual(res_tag.returncode, 1); self.assertIn("npm dist-tag add", res_tag.stderr); self.assertIn("11.x >= 11.21.0 or >= 12.2.0", res_tag.stderr)
            self.assertEqual(match_polls["n"], 3)
            res_pub_tag = subprocess.run(["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION, "--expected-manifest-sha256", manifest_sha256, "--registry", match_reg.origin, "--npm-bin", str(mock_npm), "--conflict-retries", "2", "--conflict-retry-ms", "10"], env=gh_env, capture_output=True, text=True)
            self.assertNotEqual(res_pub_tag.returncode, 0); self.assertIn("npm dist-tag add", res_pub_tag.stderr); self.assertIn("11.x >= 11.21.0 or >= 12.2.0", res_pub_tag.stderr)
            match_polls["n"], match_polls["mode"] = 0, "mismatch"
            self.assertEqual(subprocess.run(m_cmd, env=gh_env, capture_output=True).returncode, 1)
            self.assertEqual(match_polls["n"], 1)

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

    def test_round14_security_and_reliability_regressions(self) -> None:
        """Focused regressions for Round 14 findings (M2, M3, M8, M10, M19, L1, L2, L4, L5, L6, L7, L12, L14, L16, L17)."""
        mod = load_script_module("check_ts_r14", "check-ts-release.py")
        verify_art = load_script_module("verify_art_r14", "verify-release-artifact.py")

        # L14: verify check-ts-release.py compare_semver matches real node-semver at large numeric prerelease boundaries.
        semver_pairs = [
            ("1.0.0-9007199254740990", "1.0.0-9007199254740991"),
            ("1.0.0-9007199254740991", "1.0.0-9007199254740992"),
            ("1.0.0-9007199254740992", "1.0.0-9007199254740993"),
            ("1.0.0-9007199254740993", "1.0.0-9007199254740994"),
            ("1.0.0-9007199254740992.1", "1.0.0-9007199254740993.2"),
            ("1.0.0-99999999999999999999", "1.0.0-100000000000000000000"),
            ("1.0.0-99999999999999999999", "1.0.0-a"),
            ("1.0.0-99999999999999999999", "1.0.0-9"),
        ]
        node_cmps = json.loads(subprocess.check_output(["node", "-e", f"""
const path = require('node:path'), {{ execFileSync }} = require('node:child_process')
const root = execFileSync('npm', ['root', '-g'], {{ encoding: 'utf8' }}).trim()
const semver = require(path.join(root, 'npm/node_modules/semver'))
const pairs = {json.dumps(semver_pairs)}
console.log(JSON.stringify(pairs.map(([a, b]) => semver.compare(a, b))))
"""], text=True))
        for (a, b), expected_cmp in zip(semver_pairs, node_cmps):
            self.assertEqual(mod.compare_semver(a, b), expected_cmp, msg=f"compare_semver({a}, {b}) drifted from node-semver")

        # M-7 + L-10: remove incomplete PEP 440 fallback; use packaging.version.Version,
        # packaging.tags.Tag / parse_wheel_filename, and SpecifierSet(requires_python) so
        # partial-platform-matrix wheels and Python-version mismatches are NEVER treated as installable.
        self.assertFalse(hasattr(release_archive, "_parse_pep440_fallback"))
        from packaging.tags import Tag
        linux_x64_tags = {Tag("cp310", "abi3", "manylinux_2_17_x86_64"), Tag("cp310", "abi3", "manylinux2014_x86_64")}
        pypi_payload = {
            "releases": {
                "0.1.24": [{"packagetype": "sdist", "filename": "bittensor_core-0.1.24.tar.gz", "yanked": False}],
                "0.1.25a1": [{"packagetype": "bdist_wheel", "filename": "bittensor_core-0.1.25a1-cp310-abi3-manylinux_2_17_x86_64.whl", "yanked": False, "requires_python": ">=3.10"}],
                # Partial platform matrix (macOS + aarch64 only) MUST be skipped on Linux x86_64!
                "0.1.25": [
                    {"packagetype": "bdist_wheel", "filename": "bittensor_core-0.1.25-cp310-abi3-macosx_11_0_arm64.whl", "yanked": False, "requires_python": ">=3.10"},
                    {"packagetype": "bdist_wheel", "filename": "bittensor_core-0.1.25-cp310-abi3-manylinux_2_28_aarch64.whl", "yanked": False, "requires_python": ">=3.10"},
                ],
                # Incompatible Requires-Python (<3.14) MUST be skipped on Python 3.14!
                "0.1.26": [
                    {"packagetype": "bdist_wheel", "filename": "bittensor_core-0.1.26-cp310-abi3-manylinux_2_17_x86_64.whl", "yanked": False, "requires_python": ">=3.10,<3.14"},
                ],
                "0.1.27": [
                    {"packagetype": "bdist_wheel", "filename": "bittensor_core-0.1.27-cp310-abi3-manylinux_2_17_x86_64.whl", "yanked": False, "requires_python": ">=3.10"},
                ],
            }
        }
        pypi_srv = _MockRegistryServer(lambda _p: (200, {"Content-Type": "application/json"}, json.dumps(pypi_payload).encode()))
        self.addCleanup(pypi_srv.close)
        with tempfile.TemporaryDirectory() as tmp:
            empty_dist = Path(tmp) / "empty"; empty_dist.mkdir()
            self.assertEqual(
                release_archive.resolve_min_pypi_core_version(
                    "0.1.24", empty_dist, base_url=pypi_srv.origin, target_tags=linux_x64_tags, python_version="3.14.0"
                ),
                "0.1.27",
            )
            self.assertEqual(
                release_archive.resolve_min_pypi_core_version(
                    "0.1.24", empty_dist, base_url=pypi_srv.origin, target_tags=linux_x64_tags, python_version="3.12.0"
                ),
                "0.1.26",
            )
            self.assertEqual(
                release_archive.resolve_min_pypi_core_version(
                    "0.1.25a0", empty_dist, base_url=pypi_srv.origin, target_tags=linux_x64_tags, python_version="3.14.0"
                ),
                "0.1.25a1",
            )

            # L7 + L17: _iter_validated_tar rejects non-zero-size DIRTYPE; open_bounded_zip & validate_flat_zip enforce limits.
            bad_dir_tgz = Path(tmp) / "bad-dir.tgz"
            with tarfile.open(bad_dir_tgz, "w:gz") as tf:
                d = tarfile.TarInfo("package/sub")
                d.type = tarfile.DIRTYPE
                d.size = 4
                tf.addfile(d, io.BytesIO(b"1234"))
            with tarfile.open(bad_dir_tgz, "r:gz") as tf:
                with self.assertRaisesRegex(ValueError, "non-zero-size directory"):
                    list(release_archive._iter_validated_tar(tf, "bad-dir.tgz"))
            big_zip = Path(tmp) / "big.zip"
            with zipfile.ZipFile(big_zip, "w") as zf:
                for i in range(4):
                    zf.writestr(f"f{i}.txt", b"hello")
            with self.assertRaisesRegex(release_archive.ArchiveSizeLimitError, "exceeds size limit"):
                release_archive.open_bounded_zip(big_zip, max_archive_bytes=10)
            with zipfile.ZipFile(big_zip) as zf:
                with self.assertRaisesRegex(release_archive.ArchiveEntryLimitError, "entry count"):
                    release_archive.validate_flat_zip(zf, max_entries=2)

            # M2 + L16: verify_release_dir requires proxy_proxy_blob.hex & upgrade-manifest.json when pending-release.json
            # exists, preserves legacy deployment.json-only mode, and --check-release-assets enforces size caps pre-download.
            rel_dir = Path(tmp) / "rel"; rel_dir.mkdir()
            wasm = b"fake-runtime-wasm"
            call_blob = b"0xdeadbeef"
            wasm_sha = hashlib.sha256(wasm).hexdigest()
            wasm_code_hash = hashlib.blake2b(wasm, digest_size=32).hexdigest()
            call_hash = hashlib.blake2b(bytes.fromhex("deadbeef"), digest_size=32).hexdigest()
            (rel_dir / "subtensor.wasm").write_bytes(wasm)
            (rel_dir / "subtensor-digest.json").write_text(json.dumps({"sha256": wasm_sha}))
            (rel_dir / "proxy_proxy_blob.hex").write_bytes(call_blob)
            (rel_dir / "pending-release.json").write_text(json.dumps({"expected_spec_version": 509, "commit": TEST_COMMIT, "proposal": {"callHash": f"0x{call_hash}"}}))
            (rel_dir / "upgrade-manifest.json").write_text(json.dumps({"spec_version": 509, "commit": TEST_COMMIT, "wasm_sha256": wasm_sha, "call_hash": f"0x{call_hash}"}))
            verify_art.verify_release_dir(rel_dir, expected_spec=509, expected_commit=TEST_COMMIT, expected_code_hash=wasm_code_hash)
            # Removing ONLY proxy_proxy_blob.hex MUST fail closed!
            (rel_dir / "proxy_proxy_blob.hex").unlink()
            with self.assertRaisesRegex(verify_art.ValidationError, "proxy_proxy_blob.hex"):
                verify_art.verify_release_dir(rel_dir, expected_spec=509, expected_commit=TEST_COMMIT, expected_code_hash=wasm_code_hash)
            # Legacy deployment.json-only release (no pending-release.json) remains accepted!
            legacy_dir = Path(tmp) / "legacy"; legacy_dir.mkdir()
            (legacy_dir / "subtensor.wasm").write_bytes(wasm)
            (legacy_dir / "subtensor-digest.json").write_text(json.dumps({"sha256": wasm_sha}))
            (legacy_dir / "deployment.json").write_text(json.dumps({"spec_version": 509, "commit": TEST_COMMIT, "code_hash": f"0x{wasm_code_hash}"}))
            verify_art.verify_release_dir(legacy_dir, expected_spec=509, expected_commit=TEST_COMMIT, expected_code_hash=wasm_code_hash)
            # L16: --check-release-assets rejects oversized asset BEFORE download!
            oversized_rel = {"assets": [
                {"id": 1, "name": "subtensor.wasm", "size": verify_art.MAX_WASM_SIZE + 1},
                {"id": 2, "name": "subtensor-digest.json", "size": 100},
                {"id": 3, "name": "deployment.json", "size": 100},
            ]}
            res_big_asset = subprocess.run([sys.executable, str(SCRIPTS_DIR / "verify-release-artifact.py"), "--check-release-assets"], input=json.dumps(oversized_rel), capture_output=True, text=True)
            self.assertEqual(res_big_asset.returncode, 1); self.assertIn("invalid advertised size", res_big_asset.stderr)

            # M10: commitStagedFiles post-swap backup cleanup EBUSY must NEVER enter fallback or corrupt committed outDir!
            subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const {{ commitStagedFiles }} = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))})
const root = {json.dumps(tmp)}
const stage = path.join(root, 'stage-m10'), out = path.join(root, 'out-m10')
fs.mkdirSync(stage); fs.mkdirSync(out)
fs.writeFileSync(path.join(stage, 'pkg.tgz'), 'NEW-TGZ')
fs.writeFileSync(path.join(stage, 'manifest.json'), '{{"version":"1.0.0"}}')
fs.writeFileSync(path.join(out, 'manifest.json'), '{{"version":"0.9.0"}}')
const origRm = fs.rmSync
fs.rmSync = function (p, opts) {{
  if (String(p).includes('.ts-dist-bak-')) {{ const e = new Error('busy'); e.code = 'EBUSY'; throw e }}
  return origRm.call(this, p, opts)
}}
try {{
  commitStagedFiles(stage, out, ['pkg.tgz'])
}} finally {{ fs.rmSync = origRm }}
assert.equal(fs.readFileSync(path.join(out, 'pkg.tgz'), 'utf8'), 'NEW-TGZ')
assert.equal(fs.readFileSync(path.join(out, 'manifest.json'), 'utf8'), '{{"version":"1.0.0"}}')
"""], check=True)

            # M3 + L6: build-ts-native-leg/action.yml rejects linux + emit-bindings=true and validates SHA-256 locals;
            # build-and-smoke-ts-dist.sh rejects empty "" digest and uses sha256sum -c --strict -.
            leg_action = (REPO_ROOT / ".github/actions/build-ts-native-leg/action.yml").read_text()
            self.assertIn('if [ "$os_kind" = "linux" ] && [ "$EMIT_BINDINGS" = "true" ]', leg_action)
            self.assertIn('[[ "$addon_sha" =~ ^[0-9a-f]{64}$ ]]', leg_action)
            build_sh = (SCRIPTS_DIR / "build-and-smoke-ts-dist.sh").read_text()
            self.assertIn("sha256sum -c --strict -", build_sh)
            self.assertIn('test("^[0-9a-f]{64}$")', build_sh)

            # M8: active peer watcher waiting on OLDER release v508 (or Python-only v509) MUST NOT suppress TS v509!
            m8_bin = Path(tmp) / "m8-bin"; m8_bin.mkdir()
            (m8_bin / "gh").write_text("""#!/usr/bin/env bash
ep="${!#}"
case "$ep" in
  *status=waiting*) echo '[{"total_count":1,"workflow_runs":[{"id":508,"head_branch":"main","status":"waiting","updated_at":"2026-12-24T01:00:00Z"}]}]' ;;
  *created=*per_page=1*) echo '{"total_count":0,"workflow_runs":[]}' ;;
  *actions/runs/508/jobs*)
    if [ "${MOCK_M8_CASE:-older}" = "older" ]; then
      echo '[{"total_count":2,"jobs":[{"id":1,"name":"Compare chain spec_version with main","status":"completed","conclusion":"success"},{"id":2,"name":"Publish TypeScript packages to npm (v508)","status":"waiting","conclusion":null}]}]'
    elif [ "${MOCK_M8_CASE:-older}" = "py_only_same" ]; then
      echo '[{"total_count":2,"jobs":[{"id":1,"name":"Compare chain spec_version with main","status":"completed","conclusion":"success"},{"id":2,"name":"Publish Python packages to PyPI (v509)","status":"waiting","conclusion":null}]}]'
    else
      echo '[{"total_count":1,"jobs":[{"id":1,"name":"Compare chain spec_version with main","status":"completed","conclusion":"success"}]}]'
    fi ;;
  *) echo '[{"total_count":0,"workflow_runs":[]}]' ;;
esac
""")
            (m8_bin / "gh").chmod(0o755)
            m8_env = dict(os.environ, PATH=f"{m8_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="999")
            out_older = subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "--target", "ts", "v509", "2026-12-24T00:00:00Z"], env=dict(m8_env, MOCK_M8_CASE="older"), text=True).strip()
            self.assertEqual(out_older, "ts_auto_fallback=true")
            out_py = subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "--target", "ts", "v509", "2026-12-24T00:00:00Z"], env=dict(m8_env, MOCK_M8_CASE="py_only_same"), text=True).strip()
            self.assertEqual(out_py, "ts_auto_fallback=true")
            out_sched = subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "--target", "ts", "v509", "2026-12-24T00:00:00Z"], env=dict(m8_env, MOCK_M8_CASE="scheduling"), text=True).strip()
            self.assertEqual(out_sched, "ts_auto_fallback=false")

            # L1: await-chain-runtime.sh mismatch on poll 1 followed by RPC outage on poll 2 MUST exit 2 (not 1)!
            l1_wasm = Path(tmp) / "rt.wasm"; l1_wasm.write_bytes(b"runtime-bytes")
            l1_calls = {"n": 0}
            class _FlakyRpcHandler(http.server.BaseHTTPRequestHandler):
                def do_POST(self):  # noqa: N802
                    body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
                    method = body.get("method")
                    if method == "chain_getFinalizedHead":
                        l1_calls["n"] += 1
                    if l1_calls["n"] >= 2:
                        self.send_response(503); self.end_headers(); return
                    if method == "chain_getFinalizedHead":
                        res = "0x" + "1" * 64
                    elif method == "state_getRuntimeVersion":
                        res = {"specVersion": 508}
                    else:
                        res = "0x" + "2" * 64
                    out = json.dumps({"jsonrpc": "2.0", "id": 1, "result": res}).encode()
                    self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(out))); self.end_headers(); self.wfile.write(out)
                def log_message(self, format, *args):  # noqa: A002
                    return
            rpc_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _FlakyRpcHandler)
            threading.Thread(target=rpc_srv.serve_forever, daemon=True).start()
            self.addCleanup(lambda: (rpc_srv.shutdown(), rpc_srv.server_close()))
            res_l1 = subprocess.run(
                [str(SCRIPTS_DIR / "await-chain-runtime.sh"), f"http://127.0.0.1:{rpc_srv.server_address[1]}", "509", str(l1_wasm)],
                env=dict(os.environ, WAIT_SECONDS="2", POLL_SECONDS="1"), capture_output=True, text=True,
            )
            self.assertEqual(res_l1.returncode, 2)
            self.assertGreaterEqual(l1_calls["n"], 2)

            # L2: gh_resolve_lightweight_tag & gh_verify_lightweight_tag handle commit/404/annotated/mismatch/500 cleanly.
            tag_bin = Path(tmp) / "tag-bin"; tag_bin.mkdir()
            (tag_bin / "gh").write_text(f"""#!/usr/bin/env bash
case "${{MOCK_TAG_CASE:-ok}}" in
  ok) echo '{{"object":{{"type":"commit","sha":"{TEST_COMMIT}"}}}}' ;;
  404) echo "gh: HTTP 404 Not Found" >&2; exit 1 ;;
  annotated) echo '{{"object":{{"type":"tag","sha":"{TEST_COMMIT}"}}}}' ;;
  500) echo "gh: HTTP 500" >&2; exit 1 ;;
esac
""")
            (tag_bin / "gh").chmod(0o755)
            t_env = dict(os.environ, PATH=f"{tag_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GH_API_RETRY_DELAY="0", GH_API_RETRY_ATTEMPTS="1")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--verify-lightweight-tag", "v509", TEST_COMMIT], env=t_env, text=True).strip(), TEST_COMMIT)
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--resolve-lightweight-tag", "v509"], env=dict(t_env, MOCK_TAG_CASE="404"), capture_output=True).returncode, 10)
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--resolve-lightweight-tag", "v509"], env=dict(t_env, MOCK_TAG_CASE="annotated"), capture_output=True).returncode, 11)
            self.assertEqual(subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--verify-lightweight-tag", "v509", "b" * 40], env=t_env, capture_output=True).returncode, 12)
            self.assertNotIn(subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--resolve-lightweight-tag", "v509"], env=dict(t_env, MOCK_TAG_CASE="500"), capture_output=True).returncode, (0, 10, 11, 12))

            # L4: check-native-parity.cjs preserves `//` inside Rust attribute strings and skips #[cfg(test)] mod.
            subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const {{ parseRustBindingSource }} = require({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/scripts/check-native-parity.cjs'))})
const rs = `
#[napi(js_name = "keep//slash")]
pub fn kept_fn() -> u32 {{ 1 }}
#[cfg(test)]
mod tests {{
  #[napi]
  pub fn ignored_test_fn() -> u32 {{ 2 }}
}}
`
const surface = {{ values: new Set(), classes: new Map() }}
parseRustBindingSource(rs, 'napi', surface)
assert.deepEqual([...surface.values], ['keep//slash'])
"""], check=True)

            # L5: substrate_wasm_code_hash reuses release_archive.py digest-file blake2b-256 cleanly.
            sub_hash = subprocess.check_output(
                ["bash", "-c", f'source {json.dumps(str(SCRIPTS_DIR / "substrate-runtime-lib.sh"))}; substrate_wasm_code_hash {json.dumps(str(l1_wasm))}'],
                text=True,
            ).strip()
            self.assertEqual(sub_hash, "0x" + hashlib.blake2b(b"runtime-bytes", digest_size=32).hexdigest())
            self.assertIn("release_archive.py", (SCRIPTS_DIR / "substrate-runtime-lib.sh").read_text())

    def test_round16_regressions(self) -> None:
        """Focused regressions for Round 16 findings (M-4, M-5, L-1, L-4, L-6, L-7, L-8, L-11, L-12, L-13, L-15b, L-15c)."""
        # L-4: ts-dist-lib.cjs sha256 CLI removed; build-ts-native-leg/action.yml uses release_archive.py digest-file sha256.
        res_sha_cli = subprocess.run(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "sha256", str(SCRIPTS_DIR / "ts-targets.json")], capture_output=True, text=True)
        self.assertEqual(res_sha_cli.returncode, 2)
        leg_src = (REPO_ROOT / ".github/actions/build-ts-native-leg/action.yml").read_text()
        leg_code = "\n".join(line for line in leg_src.splitlines() if not line.lstrip().startswith("#"))
        self.assertIn('release_archive.py" digest-file sha256', leg_code)
        self.assertNotIn("sha256sum", leg_code)
        self.assertNotIn("shasum", leg_code)

        # L-6: release_notes.py imports read_stable_python_versions directly (no release-python-versions.py subprocess).
        rn_src = (SCRIPTS_DIR / "release_notes.py").read_text()
        self.assertIn("read_stable_python_versions", rn_src)
        self.assertNotIn("release-python-versions.py", rn_src)

        # L-7: every input listed by sdk-build-key.py wheel --list is covered by check-core-wheels.yml paths.
        wheel_key = subprocess.run(
            [sys.executable, str(SCRIPTS_DIR / "sdk-build-key.py"), "wheel", "--list"],
            cwd=REPO_ROOT, capture_output=True, text=True, check=True,
        )
        wheel_inputs = [
            line.strip()
            for line in wheel_key.stderr.splitlines()
            if line.startswith("  ") and not line.strip().endswith("/.cargo/config") and not line.strip().endswith("/.cargo/config.toml") and not line.strip().startswith(".cargo/")
        ]
        # Verify .cargo paths separately too
        all_wheel_inputs = [line.strip() for line in wheel_key.stderr.splitlines() if line.startswith("  ")]
        self.assertTrue(all_wheel_inputs)
        ccw = yaml.safe_load((REPO_ROOT / ".github/workflows/check-core-wheels.yml").read_text())
        triggers = ccw[True]["pull_request"]["paths"]
        def _covered(rel: str) -> bool:
            for pat in triggers:
                if pat == rel:
                    return True
                if pat.endswith("/**"):
                    base = pat[:-3]
                    if rel == base or rel.startswith(base + "/"):
                        return True
            return False
        uncovered = [p for p in all_wheel_inputs if not _covered(p)]
        self.assertEqual(uncovered, [], f"check-core-wheels.yml pull_request.paths missing wheel build-key inputs: {uncovered}")

        # L-8: malformed napi config in package.json raises TargetConfigError (exit 2), never AttributeError/TypeError or exit 1.
        with tempfile.TemporaryDirectory() as tmp:
            for idx, payload in enumerate((
                "[]",
                json.dumps({"napi": None}),
                json.dumps({"napi": "bad"}),
                json.dumps({"napi": {"targets": [123]}}),
                json.dumps({"napi": {"targets": [{"triple": "x86_64-unknown-linux-gnu"}]}}),
            )):
                bad_pkg = Path(tmp) / f"bad-{idx}.json"
                bad_pkg.write_text(payload)
                with self.assertRaises(release_archive.TargetConfigError):
                    release_archive.resolve_ts_targets(bad_pkg)
                res = subprocess.run(
                    [sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--package-json", str(bad_pkg)],
                    capture_output=True, text=True,
                )
                self.assertEqual(res.returncode, 2, msg=f"expected exit 2 for malformed napi payload {payload}: {res.stderr}")

        # L-15b: check-ts-release.py --semver-batch & ts-dist-lib.cjs semverBatch.
        batch_out = subprocess.check_output(
            [sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--semver-batch"],
            input=json.dumps([["valid", "1.2.3"], ["stable", "1.2.3-rc.1"], ["prerelease", "1.2.3-rc.1"], ["gte", "11.5.1", "11.5.1"], ["compare", "1.2.3-rc.1", "1.2.3"]]),
            text=True,
        )
        self.assertEqual(json.loads(batch_out), [True, False, True, True, -1])

        # L-11: check-native-parity.cjs isCfgTestOnly & parseRustBindingSource handle #[cfg(not(test))] properly!
        subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const parity = require({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/scripts/check-native-parity.cjs'))})
assert.equal(parity.isCfgTestOnly('cfg(test)'), true)
assert.equal(parity.isCfgTestOnly('cfg(all(test, unix))'), true)
assert.equal(parity.isCfgTestOnly('cfg(not(not(test)))'), true)
assert.equal(parity.isCfgTestOnly('cfg(not(test))'), false)
assert.equal(parity.isCfgTestOnly('cfg(any(test, feature = "foo"))'), false)
assert.equal(parity.isCfgTestOnly('cfg(all(not(test), unix))'), false)
assert.equal(parity.isCfgTestOnly('cfg(feature = "test")'), false)
const rs = `
#[cfg(not(test))]
mod prod_mod {{
  #[napi]
  pub fn prod_fn() -> u32 {{ 1 }}
}}
#[cfg(test)]
mod unit_tests {{
  #[napi]
  pub fn test_fn() -> u32 {{ 2 }}
}}
`
const surface = {{ values: new Set(), classes: new Map() }}
parity.parseRustBindingSource(rs, 'napi', surface)
assert.deepEqual([...surface.values], ['prodFn'])
"""], check=True)

        # L-12: waitForBrowserResult rejects a late `{ ok: true }` that resolves after deadline and clamps per-request timeout.
        subprocess.run(["node", "-e", f"""
const assert = require('node:assert/strict')
const {{ waitForBrowserResult }} = require({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/scripts/browser-smoke-lib.cjs'))})
;(async () => {{
  const seenTimeouts = []
  const slowClient = {{
    events: [],
    async send(_method, _params, timeoutMs) {{
      seenTimeouts.push(timeoutMs)
      await new Promise((r) => setTimeout(r, 80))
      return {{ result: {{ value: {{ ok: true }} }} }}
    }},
  }}
  await assert.rejects(() => waitForBrowserResult(slowClient, 30), /timed out waiting for browser smoke result/)
  assert.equal(seenTimeouts.length, 1)
  assert.ok(seenTimeouts[0] > 0 && seenTimeouts[0] <= 30, `expected clamped timeout <= 30ms, got ${{seenTimeouts[0]}}`)
}})().catch((e) => {{ console.error(e); process.exit(1) }})
"""], check=True)

        # M-4: await-chain-runtime.sh deterministic clock test — healthy mismatch on poll 1 followed by
        # deadline expiring during sleep MUST exit 1 (runtime mismatch), NOT 2 (RPC error), and NOT run poll 2!
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            wasm = root / "rt.wasm"; wasm.write_bytes(b"runtime-bytes")
            clock_file = root / "clock"; clock_file.write_text("1000\n")
            poll_count = {"n": 0}
            class _HealthyMismatchHandler(http.server.BaseHTTPRequestHandler):
                def do_POST(self):  # noqa: N802
                    body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
                    method = body.get("method")
                    if method == "chain_getFinalizedHead":
                        poll_count["n"] += 1
                        res = "0x" + "1" * 64
                    elif method == "state_getRuntimeVersion":
                        res = {"specVersion": 508}
                    else:
                        res = "0x" + "2" * 64
                    out = json.dumps({"jsonrpc": "2.0", "id": 1, "result": res}).encode()
                    self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(out))); self.end_headers(); self.wfile.write(out)
                def log_message(self, format, *args):  # noqa: A002
                    return
            srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _HealthyMismatchHandler)
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            self.addCleanup(lambda: (srv.shutdown(), srv.server_close()))
            mock_bin = root / "bin"; mock_bin.mkdir()
            (mock_bin / "date").write_text(f'#!/bin/sh\ncat {json.dumps(str(clock_file))}\n')
            (mock_bin / "sleep").write_text(f'#!/bin/sh\ncur=$(cat {json.dumps(str(clock_file))})\necho $((cur + 10)) > {json.dumps(str(clock_file))}\n')
            (mock_bin / "date").chmod(0o755); (mock_bin / "sleep").chmod(0o755)
            res_m4 = subprocess.run(
                [str(SCRIPTS_DIR / "await-chain-runtime.sh"), f"http://127.0.0.1:{srv.server_address[1]}", "509", str(wasm)],
                env=dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", WAIT_SECONDS="5", POLL_SECONDS="3"),
                capture_output=True, text=True,
            )
            self.assertEqual(res_m4.returncode, 1, msg=res_m4.stderr)
            self.assertEqual(poll_count["n"], 1)

            # M-5 + L-13 + L-1 + L-15c: test excess-count drift rejection, ambiguous wait_for_run_job,
            # paginated commit-status page 2 lookup, ltrimstr job_release_tag, and combined --target python,ts!
            gh_bin = root / "gh-bin"; gh_bin.mkdir()
            calls_log = root / "gh-calls.log"
            (gh_bin / "gh").write_text(f"""#!{sys.executable}
import json, os, sys
from pathlib import Path
Path({json.dumps(str(calls_log))}).open("a").write(" ".join(sys.argv[1:]) + "\\n")
ep = next((a for a in sys.argv[1:] if a.startswith("repos/")), "")
mode = os.environ.get("MOCK_GH_MODE", "")
if mode == "excess_jobs":
    print(json.dumps([{{"total_count": 1, "jobs": [{{"id": 1, "name": "A"}}, {{"id": 2, "name": "B"}}]}}]))
elif mode == "ambiguous_jobs":
    print(json.dumps([{{"total_count": 2, "jobs": [{{"id": 1, "name": "Dup", "status": "completed", "conclusion": "success"}}, {{"id": 2, "name": "Dup", "status": "completed", "conclusion": "failure"}}]}}]))
elif mode == "paged_statuses":
    print(json.dumps([
        [{{"context": "ci/other", "state": "pending"}}],
        [{{"context": "announce/python-stable", "state": "success"}}],
    ]))
elif mode == "combined_fb":
    if "/runs?branch=main&status=" in ep:
        if "status=in_progress" in ep:
            print(json.dumps([{{"total_count": 1, "workflow_runs": [{{"id": 500, "head_branch": "main", "status": "in_progress", "updated_at": "2026-12-24T01:00:00Z"}}]}}]))
        else:
            print(json.dumps([{{"total_count": 0, "workflow_runs": []}}]))
    elif "per_page=1&created=" in ep:
        print(json.dumps({{"total_count": 0, "workflow_runs": []}}))
    elif "/runs/500/jobs" in ep:
        # Active peer run owns Cut GitHub release v508 (other release!) — tests L-1 ltrimstr extraction!
        print(json.dumps([{{"total_count": 2, "jobs": [
            {{"id": 10, "name": "Compare chain spec_version with main", "status": "completed", "conclusion": "success"}},
            {{"id": 11, "name": "Cut GitHub release v508", "status": "completed", "conclusion": "success"}},
        ]}}]))
    else:
        print(json.dumps([{{"total_count": 0, "jobs": []}}]))
""")
            (gh_bin / "gh").chmod(0o755)
            gh_env = dict(os.environ, PATH=f"{gh_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="999", GH_API_RETRY_DELAY="0")

            # M-5a: excess distinct jobs (2 != total_count 1) MUST fail closed (exit 2).
            res_ex = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--list-run-jobs", "123"], env=dict(gh_env, MOCK_GH_MODE="excess_jobs"), capture_output=True, text=True)
            self.assertEqual(res_ex.returncode, 2)
            # M-5b: ambiguous duplicate job name in wait_for_run_job MUST fail closed (exit 1).
            res_amb = subprocess.run([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--wait-for-run-job", "Dup"], env=dict(gh_env, MOCK_GH_MODE="ambiguous_jobs"), capture_output=True, text=True)
            self.assertEqual(res_amb.returncode, 1); self.assertIn("Ambiguous workflow jobs", res_amb.stderr)
            # L-13: paginated commit status lookup finds status on page 2.
            st_out = subprocess.check_output([str(SCRIPTS_DIR / "gh-api-retry.sh"), "--commit-status-state", TEST_COMMIT, "announce/python-stable"], env=dict(gh_env, MOCK_GH_MODE="paged_statuses"), text=True).strip()
            self.assertEqual(st_out, "success")
            # L-1 + L-15c: combined --target python,ts fetches run inventory & /jobs for run 500 ONCE,
            # and L-1 ltrimstr properly recognizes `Cut GitHub release v508` as another release (so both v509 fallbacks return true!).
            calls_log.write_text("")
            fb_both = subprocess.check_output(
                [str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "--target", "python,ts", "v509", "2026-12-24T00:00:00Z"],
                env=dict(gh_env, MOCK_GH_MODE="combined_fb"), text=True,
            ).strip().splitlines()
            self.assertEqual(fb_both, ["python_auto_fallback=true", "ts_auto_fallback=true"])
            logged = calls_log.read_text().splitlines()
            self.assertEqual(sum(1 for l in logged if "status=in_progress" in l), 1, "active runs must be fetched ONCE for combined python,ts")
            self.assertEqual(sum(1 for l in logged if "/runs/500/jobs" in l), 1, "run /jobs must be memoized ONCE across python and ts")

    def test_smoke_registry_automatic_optional_dependency(self) -> None:
        node_major = int(subprocess.check_output(["node", "-p", "process.versions.node.split('.')[0]"], text=True).strip())
        if node_major < 22:
            self.skipTest(f"Node >= 22 required for engines.node optionalDependencies check (found Node {node_major})")
        abi = host_platform_abi()
        if abi is None:
            self.skipTest(f"Unsupported host platform: {platform.system()}/{platform.machine()}")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION); dist = root / "dist"
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(dist), "--license", str(license_path)], check=True)
            subprocess.run(["node", str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"), "--dist-dir", str(dist), "--platform-abi", abi, "--only-registry-test", "--stub-external-deps"], check=True)


if __name__ == "__main__":
    unittest.main()
