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
from cryptography.x509.oid import NameOID, ObjectIdentifier

SCRIPTS_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parents[1]
TARGETS = json.loads((SCRIPTS_DIR / "ts-targets.json").read_text())["targets"]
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


def _der_utf8_oracle(text: str) -> bytes:
    """Independent DER UTF8String oracle produced by OpenSSL/cryptography (L30/R21)."""
    der = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, text)]).public_bytes()
    oid_cn = bytes.fromhex("0603550403")
    return der[der.index(oid_cn) + len(oid_cn) :]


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
        exts["1.3.6.1.4.1.57264.1.23"] = raw_env_override if raw_env_override is not None else _der_utf8_oracle(environment)
    if include_sub_oid:
        exts["1.3.6.1.4.1.57264.1.24"] = _der_utf8_oracle(sub_override or f"repo:{repository}:environment:{environment}")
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


def make_napi_cli_loader_fixture(version: str) -> str:
    """Local fixture mirroring @napi-rs/cli@3.7.2's error-chaining loader template (verified against cli.js in CI)."""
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
    (native_dir / "native.cjs").write_text(make_napi_cli_loader_fixture(version))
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

        # L30/R21: canonical DER UTF8String decoder verified against independent OpenSSL/cryptography oracle.
        for sample in ("mainnet", "x" * 130, "y" * 300):
            self.assertEqual(mod._decode_canonical_der_utf8(_der_utf8_oracle(sample)), sample)

        # L21: single SemVer 2.0.0 source of truth (Python + ts-dist-lib.cjs delegating to it).
        ordered = ["1.0.0-1", "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0", "11.5.1-beta.0", "11.5.1"]
        for i in range(len(ordered) - 1):
            a, b = ordered[i], ordered[i + 1]
            self.assertEqual(mod.compare_semver(a, b), -1)
            self.assertEqual(subprocess.check_output(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "semver", "compare", a, b], text=True).strip(), "-1")
        for bad_v in ("01.2.3", "1.2.3-rc.01", "1.2.3-rc..1", "1.2.3+build", "v1.2.3"):
            self.assertFalse(mod.is_valid_semver(bad_v))
            self.assertEqual(subprocess.run(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "semver", "valid", bad_v], capture_output=True).returncode, 1)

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

        # check_rc_eligible & any_package_exists
        self.assertTrue(mod.check_rc_eligible(version=TEST_VERSION, get_json=lambda _u: None)[0])
        self.assertTrue(mod.check_rc_eligible(version=TEST_VERSION, get_json={"https://registry.npmjs.org/@bittensor%2Fsdk": {"name": "@bittensor/sdk", "dist-tags": {"latest": "0.0.0-placeholder.0"}}}.get)[0])
        self.assertFalse(mod.check_rc_eligible(version=TEST_VERSION, get_json={"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu": {"name": "@bittensor/sdk-linux-x64-gnu", "dist-tags": {"latest": "2.5.0"}}}.get)[0])
        self.assertFalse(mod.check_rc_eligible(version=TEST_VERSION, get_json={f"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu/{TEST_VERSION}": {"name": "@bittensor/sdk-linux-x64-gnu"}}.get)[0])
        self.assertEqual(len(mod.any_package_exists(version=TEST_VERSION, get_json={f"https://registry.npmjs.org/@bittensor%2Fsdk-linux-x64-gnu/{TEST_VERSION}": {"name": "@bittensor/sdk-linux-x64-gnu"}}.get)), 1)
        self.assertEqual(mod.any_package_exists(version=TEST_VERSION, get_json=lambda _u: None), [])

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
                for stderr in ("failed to fetch TUF trusted root", "HTTP 503 Service Unavailable", "unknown flag: --bad", "unexpected init panic"):
                    with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr=stderr)):
                        with self.assertRaises(mod.RegistryError, msg=f"expected RegistryError for {stderr!r}"):
                            mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=0, stdout="not-json", stderr="")):
                    with self.assertRaises(mod.RegistryError):
                        mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw)
                for reject_msg in (
                    "verification failed: certificate mismatch",
                    "expected SourceRepositoryRef to be refs/heads/main, got refs/heads/other",
                    "expected SourceRepositoryDigest to be deadbeef503cafebabe000000000000000000000",
                ):
                    with mock.patch.object(mod.subprocess, "run", return_value=mock.Mock(returncode=1, stdout="", stderr=reject_msg)):
                        self.assertIsNone(mod.verify_bundle_with_gh(Path(tf.name), {}, **b_kw), msg=f"expected None for {reject_msg!r}")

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
        with self.assertRaises(mod._PY_HTTP.ApiError):
            mod._PY_HTTP.fetch_json(f"{redir.origin}/pypi/bittensor/1.0.0/json")
        no_node_env = dict(os.environ, PATH="/nonexistent")
        self.assertEqual(subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--registry", redir.origin], env=no_node_env, capture_output=True, text=True).returncode, 2)
        with tempfile.TemporaryDirectory() as tdir:
            mfile = Path(tdir) / "manifest.json"; mfile.write_text("{}")
            res_nonode = subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--preflight-manifest", str(mfile), "--registry", redir.origin], env=no_node_env, capture_output=True, text=True)
            self.assertEqual(res_nonode.returncode, 2); self.assertIn("ts-dist-lib.cjs failed to run", res_nonode.stderr)
        res_dl = subprocess.run([sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", TEST_VERSION, "--registry", redir.origin, "--deadline", "1"], capture_output=True, text=True)
        self.assertEqual(res_dl.returncode, 2); self.assertIn("deadline reached", res_dl.stderr)

    def test_napi_loader_template_and_browser_helpers(self) -> None:
        # L29: test our loader template fixture via assertVersionMismatchGuard, and verify
        # the real pinned @napi-rs/cli template matches it in CI.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_nm, plat_nm = root / "node_modules" / "@bittensor" / "sdk", root / "node_modules" / "@bittensor" / "sdk-linux-x64-gnu"
            sdk_nm.mkdir(parents=True); plat_nm.mkdir(parents=True)
            (sdk_nm / "package.json").write_text(json.dumps({"name": "@bittensor/sdk", "version": TEST_VERSION, "exports": {"./native": "./native.cjs"}}))
            (sdk_nm / "native.cjs").write_text(make_napi_cli_loader_fixture(TEST_VERSION))
            (plat_nm / "package.json").write_text(json.dumps({"name": "@bittensor/sdk-linux-x64-gnu", "version": TEST_VERSION, "main": "index.js"}))
            (plat_nm / "index.js").write_text("module.exports = { bindingVersion: () => '1.0.0' }\n")
            subprocess.run(["node", "-e", f"""
const {{ hardenNativeLoader }} = require({json.dumps(str(SCRIPTS_DIR / "ts-dist-lib.cjs"))})
const {{ assertVersionMismatchGuard }} = require({json.dumps(str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"))})
hardenNativeLoader({json.dumps(str(sdk_nm / "native.cjs"))}, {json.dumps(TEST_VERSION)}, {json.dumps(TEST_VERSION)})
const env = {{ ...process.env }}; delete env.NAPI_RS_ENFORCE_VERSION_CHECK
assertVersionMismatchGuard({json.dumps(str(root))}, {json.dumps(str(plat_nm))}, {json.dumps(TEST_VERSION)}, env)
"""], check=True)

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
  if (typeof WebSocket === 'function') {{
    const origWs = globalThis.WebSocket
    globalThis.WebSocket = class FakeWs extends EventTarget {{ close() {{}} }}
    try {{
      const client = cdp('ws://127.0.0.1:1/test', {{ connectTimeoutMs: 25 }})
      await assert.rejects(() => client.ready, /timed out connecting/)
    }} finally {{ globalThis.WebSocket = origWs }}
  }}
}})().catch((e) => {{ console.error(e); process.exit(1) }})
"""], check=True)

    def test_browser_exports_parity_and_cjs_index_exportstar_ast(self) -> None:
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
        # L20: CJS __exportStar(require('./sub'), exports) resolves sub/index.js.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "sub").mkdir()
            (root / "sub" / "index.js").write_text("exports.fromIndex = 42;\n")
            (root / "entry.js").write_text("__exportStar(require('./sub'), exports);\n")
            cjs_out = subprocess.check_output(["node", "-e", f"""
const ts = require({json.dumps(str(ts_mod))})
const {{ collectModuleExports }} = require({json.dumps(str(smoke_lib))})
console.log(JSON.stringify([...collectModuleExports({json.dumps(str(root / 'entry.js'))}, ts)]))
"""], text=True)
            self.assertIn("fromIndex", json.loads(cjs_out))

    def test_verify_ts_native_turn_lock_fallback_and_candidate_selection(self) -> None:
        # L18 (no SIGPIPE on long nm output), L19 (elf expect_pq), L26 (single version comparator), L27 (tomllib).
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); mock_bin = root / "bin"; mock_bin.mkdir(); (root / "ts-native-out").mkdir()
            rel_en, rel_dis = "ts-native-out/bittensor_sdk.darwin-arm64.js", "ts-native-out/bittensor_sdk.darwin-x64.js"
            (root / rel_en).write_text("module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => true }\n")
            (root / rel_dis).write_text("const r = (n) => async () => { throw new Error('[BITTENSOR_CORE:CRYPTO] ' + n) }; module.exports = { bindingVersion: () => '1.0.0', ledgerEnabled: () => true, pqProverEnabled: () => false, migrateProof: r('m'), proveMnemonicMigration: r('mn'), proveLedgerMigration: r('l'), proveEvmMigration: r('e'), proveLedgerMnemonicMigration: r('lm'), proveEvmMnemonicMigration: r('em') }\n")
            cargo_id = "/Users/runner/work/subtensor/target/aarch64-apple-darwin/release/deps/libbittensor_ts_native.dylib"
            for name, body in {
                "file": '#!/bin/sh\necho "$1: Mach-O 64-bit dynamically linked shared library ${MOCK_ARCH:-arm64}"\n',
                "lipo": '#!/bin/sh\n[ "$1" = "-archs" ] && echo "${MOCK_ARCH:-arm64}" || echo "Non-fat file: $2 is architecture: ${MOCK_ARCH:-arm64}"\n',
                "otool": f'#!/bin/sh\nif [ "$1" = "-D" ]; then printf "%s:\\n{cargo_id}\\n" "$2"; elif [ "$1" = "-L" ]; then printf "%s:\\n\\t{cargo_id} (compatibility)\\n\\t/usr/lib/libSystem.B.dylib (compatibility)\\n\\t${{MOCK_EXTRA_DYLIB:-/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation}} (compatibility)\\n" "$2"; else printf "cmd LC_BUILD_VERSION\\n  minos ${{MOCK_MINOS:-11.0}}\\n"; fi\n',
                # L18: emit 50000 lines after _napi_register_module_v1 to trigger SIGPIPE if piped directly to grep -q.
                "nm": f'#!{sys.executable}\nprint("0000000000001000 T _napi_register_module_v1")\nprint("0000000000002000 T _filler\\n" * 50000)\n',
                "ldd": '#!/bin/sh\necho "libc.so.6 => /lib64/libc.so.6"\n',
                "readelf": '#!/bin/sh\nprintf " 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\\n 0x0000000000000001 (NEEDED) Shared library: [libstdc++.so.6]\\n"\n',
                "objdump": '#!/bin/sh\nprintf "00000000 DF *UND* 0 GLIBC_2.17 memcpy\\n00000000 DF *UND* 0 ${MOCK_CXX_SYM:-GLIBCXX_3.4.19} _Zfoo\\n"\n',
                "rustup": '#!/bin/sh\necho "RUSTUP:$*"\n',
            }.items():
                p = mock_bin / name; p.write_text(body); p.chmod(0o755)
            env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}")
            pq_h = str(REPO_ROOT / "sdk/bittensor-ts/scripts/check-pq-prover-disabled.cjs")
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "true"], cwd=root, env=env, check=True, capture_output=True)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_MINOS="11.0.0"), check=True, capture_output=True)
            res_hi = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_MINOS="11.0.1"), capture_output=True, text=True)
            self.assertNotEqual(res_hi.returncode, 0); self.assertIn("exceeding deployment target", res_hi.stdout + res_hi.stderr)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_dis, "x86_64", "11.0", "false", pq_h, "true"], cwd=root, env=dict(env, MOCK_ARCH="x86_64"), check=True, capture_output=True)
            for bad in ("@rpath/libfoo.dylib", "@loader_path/libfoo.dylib", "/tmp/evil.dylib"):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "macho", rel_en, "arm64", "11.0", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_EXTRA_DYLIB=bad), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0); self.assertIn("outside macOS system allowlist", res.stdout + res.stderr)
            # L19: ELF mode honors expect_pq=true and expect_pq=false.
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_en, "2.17", "3.4.19", "1.3.7", "true", pq_h, "true"], cwd=root, env=env, check=True, capture_output=True)
            subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_dis, "2.17", "3.4.19", "1.3.7", "false", pq_h, "true"], cwd=root, env=env, check=True, capture_output=True)
            for sym, needle in (("GLIBCXX_3.4.30", "exceeding floor"), ("GLIBC_PRIVATE", "GLIBC_PRIVATE")):
                res = subprocess.run([str(SCRIPTS_DIR / "verify-ts-native.sh"), "elf", rel_en, "2.17", "3.4.19", "1.3.7", "true", pq_h, "false"], cwd=root, env=dict(env, MOCK_CXX_SYM=sym), capture_output=True, text=True)
                self.assertNotEqual(res.returncode, 0); self.assertIn(needle, res.stdout + res.stderr)
            # L27: install-rust-toolchain.sh parses single-quoted channel + inline comments via tomllib.
            tc_file = root / "rust-toolchain.toml"
            tc_file.write_text("[toolchain]\nchannel = '1.88.0' # pinned\n")
            tc_out = subprocess.check_output([str(SCRIPTS_DIR / "install-rust-toolchain.sh"), "--override-only", "--toolchain-file", str(tc_file)], env=env, text=True)
            self.assertIn("RUSTUP:override set 1.88.0", tc_out)

        # Workflow structural invariants (M3, M6, M9, L10, L23, L25).
        wf_dir = REPO_ROOT / ".github" / "workflows"
        wf_jobs = {f: yaml.safe_load((wf_dir / f).read_text())["jobs"] for f in ("release-train.yml", "build-ts-native.yml", "publish-ts-stable.yml", "watch-mainnet-release.yml")}
        for f, jobs in wf_jobs.items():
            for jname, job in jobs.items():
                conc = job.get("concurrency")
                grp = conc.get("group") if isinstance(conc, dict) else conc
                self.assertNotEqual(grp, "stable-ts-npm", f"{f}:{jname} must not use single-slot stable-ts-npm concurrency group")
        for wf_name in ("build-ts-native.yml", "build-core-wheels.yml"):
            self.assertNotIn("quay.io/pypa/manylinux", (wf_dir / wf_name).read_text())
        self.assertIn("run-in-manylinux.sh\" --print-image", (wf_dir / "build-core-wheels.yml").read_text())
        self.assertIn("--verify-manifest-attestation", (wf_dir / "release-train.yml").read_text())
        # M6: finalize_only!=true gates finalizing TS auto-publish branch in watch-mainnet-release.yml.
        watch_raw = (wf_dir / "watch-mainnet-release.yml").read_text()
        for jid in ("build-ts-native", "publish-ts"):
            self.assertIn("inputs.finalize_only != true && needs.release.result == 'success'", wf_jobs["watch-mainnet-release.yml"][jid]["if"])
        # M3: publish-ts acquires turn BEFORE selecting artifact and rechecks completion post-turn.
        pub_ts_steps = [s.get("name", "") for s in wf_jobs["watch-mainnet-release.yml"]["publish-ts"]["steps"]]
        self.assertLess(pub_ts_steps.index("Acquire npm publish turn"), pub_ts_steps.index("Recheck npm completion after acquiring turn"))
        self.assertLess(pub_ts_steps.index("Recheck npm completion after acquiring turn"), pub_ts_steps.index("Download and verify matching attested release-train distribution"))
        # M9: watch-mainnet-release declares target_sha/target_spec and every force_ts_retry dispatch in release-train passes them.
        watch_inputs = yaml.safe_load(watch_raw)[True]["workflow_dispatch"]["inputs"]
        self.assertIn("target_sha", watch_inputs); self.assertIn("target_spec", watch_inputs)
        rt_raw = (wf_dir / "release-train.yml").read_text()
        self.assertEqual(rt_raw.count("-f retry_target=ts -f force_ts_retry=true -f target_sha=\"$GITHUB_SHA\" -f target_spec=\"$SPEC\""), 2)
        # L23: check-release-notes.py spec is used instead of ad hoc spec-version regex.
        self.assertEqual(subprocess.check_output(["python3", str(SCRIPTS_DIR / "check-release-notes.py"), "spec", "--file", str(REPO_ROOT / "runtime/src/lib.rs")], text=True).strip().isdigit(), True)
        self.assertIn("check-release-notes.py spec", rt_raw); self.assertIn("check-release-notes.py spec", watch_raw)
        # L25: run-in-manylinux.sh --print-image resolves catalog image cleanly.
        self.assertIn("manylinux2014_x86_64@sha256:", subprocess.check_output([str(SCRIPTS_DIR / "run-in-manylinux.sh"), "--print-image", "linux-x64-gnu"], text=True))

        wheel_wf = (wf_dir / "check-core-wheels.yml").read_text()
        self.assertEqual(wheel_wf.count(".github/scripts/run-in-manylinux.sh"), 2)
        self.assertIn(".github/scripts/run-in-manylinux.sh", (SCRIPTS_DIR / "sdk-build-key.py").read_text())
        self.assertIn(".github/scripts/ts-targets.json", (SCRIPTS_DIR / "sdk-build-key.py").read_text())
        build_sh = (SCRIPTS_DIR / "build-and-smoke-ts-dist.sh").read_text()
        self.assertIn('[ -x .github/scripts/install-tool.sh ] && tool_installer=".github/scripts/install-tool.sh"', build_sh)
        self.assertIn('browser_lib="${scripts_dir}/browser-smoke-lib.cjs"', build_sh)
        all_rt = {j.get("name", "") for j in (*wf_jobs["release-train.yml"].values(), *wf_jobs["build-ts-native.yml"].values())}
        m = re.search(r'test\("\^\(([^)]+)\)"\)', next(s["run"] for s in wf_jobs["release-train.yml"]["publish-ts-on-enactment"]["steps"] if s.get("id") == "build_check"))
        self.assertIsNotNone(m)
        for prefix in m.group(1).split("|"):
            self.assertTrue(any(n.startswith(prefix) for n in all_rt))
        watch_names = {j.get("name", "") for j in wf_jobs["watch-mainnet-release.yml"].values()}
        gh_retry_src = (SCRIPTS_DIR / "gh-api-retry.sh").read_text()
        for needed in ("Compare chain spec_version with main", "Build bittensor-ts native addons", "Build the stable TypeScript SDK distribution", "Publish TypeScript packages to npm"):
            self.assertTrue(any(n.startswith(needed) for n in watch_names), f"missing {needed} in watch-mainnet-release.yml")
            self.assertIn(needed, gh_retry_src)

        # L6: gh-api-retry.sh never retries HTTP 404 and emits only final attempt's stderr.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); mock_bin = root / "bin"; mock_bin.mkdir(); count_file = root / "calls"
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
c=$(cat "{count_file}" 2>/dev/null || echo 0); c=$((c + 1)); echo "$c" > "{count_file}"
if [ "${{MOCK_SEQ:-404}}" = "404" ]; then echo "gh: HTTP 404 Not Found" >&2; exit 1; fi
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

        # M3 + L12: publish-and-verify-ts.sh skips uploading if npm is already complete post-turn,
        # and passes --expected-manifest + --deadline during upload/post-publish verification.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); p_scripts = root / "scripts"; p_scripts.mkdir(); call_log = root / "pub.log"
            shutil.copy2(SCRIPTS_DIR / "publish-and-verify-ts.sh", p_scripts / "publish-and-verify-ts.sh")
            (p_scripts / "check-ts-release.py").write_text(f"""#!/usr/bin/env python3
import os, sys
if len(sys.argv) > 1 and sys.argv[1] == "--semver": sys.exit(1)
with open({json.dumps(str(call_log))}, "a") as fh: fh.write("check " + " ".join(sys.argv[1:]) + "\\n")
if "--expected-manifest" in sys.argv: sys.exit(0)
sys.exit(int(os.environ.get("MOCK_PRE_RC", "0")))
""")
            (p_scripts / "publish-ts-npm.cjs").write_text(f"""#!/usr/bin/env node
require('node:fs').appendFileSync({json.dumps(str(call_log))}, 'publish ' + process.argv.slice(2).join(' ') + '\\n')
""")
            p_env = dict(os.environ, GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_REPOSITORY_ID=TEST_REPO_ID, DIST_DIR=str(root / "dist"), TS_VERSION=TEST_VERSION, MANIFEST_SHA256="1" * 64, SOURCE_COMMIT=TEST_COMMIT, NPM_ENV="mainnet", NPM_TAG="latest", ALLOW_SUPERSEDED="true", JOB_DEADLINE=str(int(time.time()) + 600))
            subprocess.run([str(p_scripts / "publish-and-verify-ts.sh")], env=dict(p_env, MOCK_PRE_RC="0"), check=True, capture_output=True)
            log0 = call_log.read_text()
            self.assertIn("--allow-superseded", log0); self.assertNotIn("publish ", log0)
            call_log.write_text("")
            subprocess.run([str(p_scripts / "publish-and-verify-ts.sh")], env=dict(p_env, MOCK_PRE_RC="1"), check=True, capture_output=True)
            log1 = call_log.read_text()
            self.assertIn("publish ", log1); self.assertIn("--deadline", log1); self.assertIn("--expected-manifest", log1); self.assertIn(f"--repository-id {TEST_REPO_ID}", log1)

        # H1 + M4 + M7: wait-ts-publish-turn.sh takes ONE unfiltered snapshot (no status=),
        # blocks on versioned watcher job `Publish TypeScript packages to npm (v602)`, respects settle deadline, fails closed on HTTP 503.
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"; mock_bin.mkdir(); turn_log = Path(tmp) / "turn.log"
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
ep="${{!#}}"; echo "$ep" >> "{turn_log}"; empty='[{{"workflow_runs":[]}}]'
[ "${{MOCK_GH_FAIL:-false}}" != "true" ] || {{ echo "HTTP 503" >&2; exit 1; }}
case "$ep" in
  *status=*) echo "UNEXPECTED_PER_STATUS_QUERY:$ep" >&2; exit 99 ;;
  *release-train.yml/runs*) echo "${{MOCK_TRAIN_RUNS:-$empty}}" ;;
  *publish-ts-stable.yml/runs*) echo '[{{"workflow_runs":[{{"id":99,"head_branch":"main","status":"in_progress"}}]}}]' ;;
  *watch-mainnet-release.yml/runs*) echo "${{MOCK_WATCH_RUNS:-$empty}}" ;;
  *actions/runs/99/jobs*) echo '[{{"jobs":[{{"id":990,"name":"Publish stable TypeScript packages to npm","status":"in_progress","steps":[{{"name":"Acquire npm publish turn","started_at":"2026-12-24T01:00:10Z"}},{{"name":"Publish to npm","status":"queued"}}]}}]}}]' ;;
  *actions/runs/50/jobs*) ts=$([ "${{MOCK_EARLIER_TURN:-false}}" = "true" ] && echo '"2026-12-24T01:00:05Z"' || echo 'null'); echo '[{{"jobs":[{{"id":500,"name":"Publish stable TypeScript once mainnet runs this upgrade","status":"in_progress","steps":[{{"name":"Acquire npm publish turn","started_at":'"$ts"'}},{{"name":"Publish to npm","status":"queued"}}]}}]}}]' ;;
  *actions/runs/60/jobs*) echo '[{{"jobs":[{{"id":600,"name":"Publish TypeScript packages to npm (v602)","status":"in_progress","steps":[{{"name":"Acquire npm publish turn","started_at":"2026-12-24T01:00:01Z"}},{{"name":"Publish to npm","status":"in_progress"}}]}}]}}]' ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            b_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="99", TS_PUBLISH_JOB_NAME="Publish stable TypeScript packages to npm", TS_PUBLISH_TURN_TIMEOUT_SECONDS="5", TS_PUBLISH_TURN_POLL_SECONDS="5", TS_PUBLISH_TURN_SETTLE_SECONDS="0", GH_API_RETRY_DELAY="0")
            # Completed run in unfiltered snapshot does not block.
            subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_TRAIN_RUNS='[{"workflow_runs":[{"id":50,"head_branch":"main","status":"completed"}]}]'), check=True, capture_output=True)
            self.assertNotIn("status=", turn_log.read_text())
            # H1: watcher job WITH `(v602)` suffix MUST block!
            res_watch = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_WATCH_RUNS='[{"workflow_runs":[{"id":60,"head_branch":"main","status":"in_progress"}]}]'), capture_output=True, text=True)
            self.assertNotEqual(res_watch.returncode, 0); self.assertIn("watch-mainnet-release.yml (60#600)", res_watch.stderr)
            # Waiting run with active earlier turn blocks.
            res_wait = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_TRAIN_RUNS='[{"workflow_runs":[{"id":50,"head_branch":"main","status":"waiting"}]}]', MOCK_EARLIER_TURN="true"), capture_output=True, text=True)
            self.assertNotEqual(res_wait.returncode, 0); self.assertIn("release-train.yml (50#500)", res_wait.stderr)
            # Settle window larger than deadline fails immediately.
            res_settle = subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, TS_PUBLISH_TURN_TIMEOUT_SECONDS="5", TS_PUBLISH_TURN_SETTLE_SECONDS="20"), capture_output=True, text=True)
            self.assertNotEqual(res_settle.returncode, 0); self.assertIn("settle window", res_settle.stderr)
            self.assertNotEqual(subprocess.run([str(SCRIPTS_DIR / "wait-ts-publish-turn.sh")], env=dict(b_env, MOCK_GH_FAIL="true"), capture_output=True).returncode, 0)

        # M4 + L2: ts-watcher-fallback-state.sh takes ONE unfiltered snapshot (no status=) and
        # anchors created>= to published_at - 48h (never forgets failures after 14 days).
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"; mock_bin.mkdir(); req_log = Path(tmp) / "fb-requests.log"
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
ep="${{!#}}"; echo "$ep" >> "{req_log}"
empty='[{{"workflow_runs":[]}}]'; [ "${{MOCK_FB_FAIL:-false}}" != "true" ] || {{ echo "HTTP 503" >&2; exit 1; }}
case "$ep" in
  *status=*) echo "UNEXPECTED_PER_STATUS_QUERY:$ep" >&2; exit 99 ;;
  *watch-mainnet-release.yml/runs*) echo "${{MOCK_RUNS:-$empty}}" ;;
  *runs/201/jobs*) echo '[{{"jobs":[{{"name":"Compare chain spec_version with main","status":"completed"}},{{"name":"Publish TypeScript packages to npm (v509)","status":"completed","conclusion":"skipped"}}]}}]' ;;
  *runs/202/jobs*) echo '[{{"jobs":[{{"name":"Compare chain spec_version with main","status":"completed"}},{{"name":"Publish TypeScript packages to npm (v509)","status":"waiting","conclusion":null}}]}}]' ;;
  *runs/203/jobs*) echo '[{{"jobs":[{{"name":"Compare chain spec_version with main","status":"completed"}},{{"name":"Publish TypeScript packages to npm (v508)","status":"completed","conclusion":"failure"}}]}}]' ;;
  *runs/204/jobs*) echo '[{{"jobs":[{{"name":"Compare chain spec_version with main","status":"completed"}},{{"name":"Build bittensor-ts native addons (v509) / Linux linux-arm64-gnu","status":"in_progress","conclusion":null}}]}}]' ;;
  *runs/205/jobs*) echo '[{{"jobs":[{{"name":"Compare chain spec_version with main","status":"completed"}},{{"name":"Build bittensor-ts native addons (v509) / macOS darwin-x64","status":"completed","conclusion":"failure"}}]}}]' ;;
  *runs/206/jobs*) echo '[{{"jobs":[]}}]' ;;
  *runs/207/jobs*) echo '[{{"jobs":[{{"name":"Compare chain spec_version with main","status":"completed"}},{{"name":"Publish TypeScript packages to npm (v509)","status":"completed","conclusion":"failure"}},{{"name":"Publish Python packages to PyPI","status":"waiting","conclusion":null}}]}}]' ;;
esac
""")
            (mock_bin / "gh").chmod(0o755)
            fb_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_RUN_ID="300", GH_API_RETRY_DELAY="0")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_RUNS='[{"workflow_runs":[{"id":201,"head_branch":"main","status":"waiting"}]}]'), text=True).strip(), "ts_auto_fallback=true")
            self.assertNotIn("status=", req_log.read_text())
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_RUNS='[{"workflow_runs":[{"id":202,"head_branch":"main","status":"waiting"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_RUNS='[{"workflow_runs":[{"id":207,"head_branch":"main","status":"waiting"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_RUNS='[{"workflow_runs":[{"id":204,"head_branch":"main","status":"in_progress"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            # L2: 25-day-old release uses published_at - 48h (2026-11-27), never forgetting after 14 days!
            req_log.write_text("")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-11-29T02:00:00Z"], env=dict(fb_env, MOCK_RUNS='[{"workflow_runs":[{"id":205,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-11-29T03:00:00Z","updated_at":"2026-11-29T03:05:00Z"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertIn("created=%3E%3D2026-11-27T02:00:00Z", req_log.read_text())
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_RUNS='[{"workflow_runs":[{"id":203,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-12-24T01:55:00Z","updated_at":"2026-12-24T02:05:00Z"}]}]'), text=True).strip(), "ts_auto_fallback=true")
            self.assertEqual(subprocess.check_output([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509", "2026-12-24T02:00:00Z"], env=dict(fb_env, MOCK_RUNS='[{"workflow_runs":[{"id":206,"head_branch":"main","status":"requested"}]}]'), text=True).strip(), "ts_auto_fallback=false")
            self.assertNotEqual(subprocess.run([str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"), "v509"], env=dict(fb_env, MOCK_FB_FAIL="true"), capture_output=True).returncode, 0)

        # L1 (lazy streaming rejects gzip bomb before decompression), L4 + L25 (verify_train_manifest_attestation repo ID),
        # and select-ts-dist-artifact.sh error classification.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); bad_zip = root / "bad.zip"
            with zipfile.ZipFile(bad_zip, "w") as zf:
                zf.writestr("../escape.txt", b"x")
            self.assertNotEqual(subprocess.run(["python3", str(SCRIPTS_DIR / "ts-archive.py"), "extract-zip", str(bad_zip), str(root / "out")], capture_output=True).returncode, 0)
            # L1: real 300 MiB gzip bomb (tiny on disk) rejected immediately via lazy tf.next() without decompressing body!
            bomb = root / "bomb.tgz"
            with tarfile.open(bomb, "w:gz", compresslevel=1) as tf:
                info = tarfile.TarInfo(name="package/bomb.bin"); info.size = 300 * 1024 * 1024
                class _ZeroStream(io.RawIOBase):
                    def __init__(self, n: int): self.rem = n
                    def read(self, sz: int = -1) -> bytes:
                        n = self.rem if sz < 0 else min(sz, self.rem); self.rem -= n; return b"\x00" * n
                tf.addfile(info, _ZeroStream(info.size))
            for sub in (["inspect-tar", str(bomb)], ["read-tar", str(bomb), "package/bomb.bin"], ["extract-tar", str(bomb), str(root / "bomb-out")]):
                t0 = time.monotonic()
                res_bomb = subprocess.run(["python3", str(SCRIPTS_DIR / "ts-archive.py"), *sub], capture_output=True, text=True)
                elapsed = time.monotonic() - t0
                self.assertNotEqual(res_bomb.returncode, 0); self.assertIn("size limit", res_bomb.stderr)
                self.assertLess(elapsed, 0.4, f"ts-archive.py {sub[0]} took {elapsed:.3f}s (should abort on header before decompressing)")

            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION); good_dist = root / "good-dist"
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(good_dist), "--license", str(license_path), "--source-commit", TEST_COMMIT], check=True, capture_output=True)
            good_zip = root / "good.zip"
            with zipfile.ZipFile(good_zip, "w") as zf:
                for f in sorted(good_dist.iterdir()):
                    zf.write(f, f.name)
            sel_scripts = root / "scripts"; shutil.copytree(SCRIPTS_DIR, sel_scripts)
            (sel_scripts / "check-ts-release.py").write_text(f"""#!/usr/bin/env python3
import os, subprocess, sys
if len(sys.argv) > 1 and sys.argv[1] in ("--semver", "--resolve-targets", "--validate-optional-deps"):
    sys.exit(subprocess.run([sys.executable, {json.dumps(str(SCRIPTS_DIR / "check-ts-release.py"))}, *sys.argv[1:]]).returncode)
sys.stderr.write(os.environ.get("MOCK_CHECK_MSG", ""))
sys.exit(int(os.environ.get("MOCK_CHECK_RC", "0")))
""")
            (sel_scripts / "check-ts-release.py").chmod(0o755)
            mock_bin = root / "sel-bin"; mock_bin.mkdir()
            (mock_bin / "gh").write_text(f"""#!/usr/bin/env bash
if [ "$1" = "attestation" ]; then
  printf '[{{"verificationResult":{{"signature":{{"certificate":{{"sourceRepositoryIdentifier":"%s"}}}}}}}}]\\n' "${{MOCK_ATTEST_REPO_ID:-{TEST_REPO_ID}}}"
  exit 0
fi
case "${{!#}}" in *artifacts/111/zip*) echo corrupt ;; *artifacts/222/zip*) cat "{good_zip}" ;; *) exit 1 ;; esac
""")
            (mock_bin / "gh").chmod(0o755)
            out_file = root / "gh-out"
            sel_env = dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}", GITHUB_REPOSITORY="RaoFoundation/subtensor", GITHUB_REPOSITORY_ID=TEST_REPO_ID, TS_ARTIFACT_IDS="111,222", TS_VERSION=TEST_VERSION, RELEASE_SHA=TEST_COMMIT, PACKAGE_JSON=str(sdk_dir / "package.json"), OUT_DIR=str(root / "selected"), GITHUB_OUTPUT=str(out_file), GH_API_RETRY_DELAY="0")
            subprocess.run([str(sel_scripts / "select-ts-dist-artifact.sh")], env=sel_env, check=True, capture_output=True)
            self.assertIn("manifest_sha256=", out_file.read_text())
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
            insp = json.loads(subprocess.check_output(["node", str(SCRIPTS_DIR / "ts-dist-lib.cjs"), "inspect-package", str(sdk_root / "package.json")], text=True))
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

    def test_prepare_relabel_real_npm_and_publish_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION)
            # L15: >1.5 MiB native.generated.d.ts must read cleanly without ENOBUFS!
            (native_dir / "native.generated.d.ts").write_text("export function bindingVersion(): string\n" + "// pad\n" * 240_000)
            stable_dist, rc_dist = root / "stable-dist", root / "rc-dist"
            stable_dist.mkdir(); (stable_dist / "unrelated-0.0.1.tgz").write_bytes(b"keep-me")
            # L14: stale `@bittensor/sdk` tarball from an earlier version is cleaned on commit, while unrelated .tgz stays.
            (stable_dist / "bittensor-sdk-0.0.1.tgz").write_bytes(b"stale")
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(stable_dist), "--license", str(license_path), "--source-commit", TEST_COMMIT], check=True)
            self.assertTrue((stable_dist / "unrelated-0.0.1.tgz").exists())
            self.assertFalse((stable_dist / "bittensor-sdk-0.0.1.tgz").exists())
            manifest_bytes = (stable_dist / "manifest.json").read_bytes()
            manifest_sha256, manifest = hashlib.sha256(manifest_bytes).hexdigest(), json.loads(manifest_bytes)
            # L15: verify readTarballFile succeeds on >1.5 MiB member!
            dts_len = int(subprocess.check_output(["node", "-e", f"console.log(require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))}).readTarballFile({json.dumps(str(stable_dist / manifest['packages'][-1]['filename']))}, 'package/native.generated.d.ts').length)"], text=True).strip())
            self.assertGreater(dts_len, 1_500_000)
            # L13: verifyTarball rejects tarballs exceeding maxTarballBytes.
            res_sz = subprocess.run(["node", "-e", f"const l = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))}); l.verifyManifestAndTarballs({json.dumps(str(stable_dist))}, {{ maxTarballBytes: 10 }})"], capture_output=True, text=True)
            self.assertNotEqual(res_sz.returncode, 0); self.assertIn("Invalid bytes", res_sz.stderr)

            with tarfile.open(stable_dist / manifest["packages"][-1]["filename"], "r:gz") as tf:
                loader_src = tf.extractfile("package/native.cjs").read().decode()
                packed_pkg = json.loads(tf.extractfile("package/package.json").read().decode())
                packed_js = tf.extractfile("package/dist/index.js").read().decode()
            self.assertNotIn("NAPI_RS_ENFORCE_VERSION_CHECK", loader_src)
            self.assertIn(f"if (bindingPackageVersion !== '{TEST_VERSION}')", loader_src)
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

            # L5 (top-level `tag`), L17 (unexpected `scripts`), publishConfig, shadow-root, symlink, .npmrc rejections.
            for case, needle in (
                ("shadow-root", "outside package/"), ("symlink-member", "non-regular tar entry"),
                ("inner-npmrc", "Refusing .npmrc"), ("bad-publish-config", 'publishConfig must strictly be {"access":"public"}'),
                ("top-level-tag", 'must not declare top-level "tag"'), ("injected-scripts", "must not contain scripts"),
                ("symlink-tarball", "non-regular tarball file"),
            ):
                bad_dir = root / f"bad-{case}"; shutil.copytree(stable_dist, bad_dir)
                bm = json.loads((bad_dir / "manifest.json").read_text()); target_tgz = bad_dir / bm["packages"][0]["filename"]
                if case == "symlink-tarball":
                    rc = root / "real-target.tgz"; shutil.copy2(target_tgz, rc); target_tgz.unlink(); target_tgz.symlink_to(rc)
                elif case in ("bad-publish-config", "top-level-tag", "injected-scripts"):
                    with tarfile.open(target_tgz, "r:gz") as rf:
                        members = [(m, rf.extractfile(m).read() if m.isfile() else None) for m in rf.getmembers()]
                    with tarfile.open(target_tgz, "w:gz") as wf:
                        for m, data in members:
                            if m.name == "package/package.json":
                                p = json.loads(data)
                                if case == "bad-publish-config": p["publishConfig"]["tag"] = "hijack"
                                elif case == "top-level-tag": p["tag"] = "hijack"
                                else: p["scripts"] = {"postinstall": "evil"}
                                data = json.dumps(p).encode(); m.size = len(data)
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

            with mock.patch.object(mod, "_run_dist_lib", wraps=mod._run_dist_lib) as spy_dist:
                plan_fast = mod.preflight_manifest(manifest_path=stable_dist / "manifest.json", version=TEST_VERSION, tag="latest", verified_manifest_sha256=manifest_sha256, get_json=lambda _u: None)
                self.assertEqual(len(plan_fast["publish"]), 5)
                self.assertTrue(any("--skip-tarball-inspect" in call.args for call in spy_dist.call_args_list))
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
            subprocess.run(["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION, "--expected-manifest-sha256", manifest_sha256, "--expected-source-commit", TEST_COMMIT, "--expected-commit", TEST_COMMIT, "--repository-id", TEST_REPO_ID, "--registry", reg.origin, "--dry-run", "--allow-old-npm"], cwd=poison_cwd, env=real_npm_env, check=True)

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
            match_polls["n"], match_polls["mode"] = 0, "att_404"
            self.assertEqual(subprocess.run(m_cmd, env=gh_env, capture_output=True).returncode, 2)
            self.assertEqual(match_polls["n"], 3)
            match_polls["n"], match_polls["mode"] = 0, "stale_tag"
            res_tag = subprocess.run(m_cmd, env=gh_env, capture_output=True, text=True)
            self.assertEqual(res_tag.returncode, 1); self.assertIn("npm dist-tag add", res_tag.stderr)
            self.assertEqual(match_polls["n"], 3)
            res_pub_tag = subprocess.run(["node", str(SCRIPTS_DIR / "publish-ts-npm.cjs"), "--dist-dir", str(stable_dist), "--expected-version", TEST_VERSION, "--expected-manifest-sha256", manifest_sha256, "--registry", match_reg.origin, "--npm-bin", str(mock_npm), "--conflict-retries", "2", "--conflict-retry-ms", "10"], env=gh_env, capture_output=True, text=True)
            self.assertNotEqual(res_pub_tag.returncode, 0); self.assertIn("npm dist-tag add", res_pub_tag.stderr)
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

    def test_smoke_registry_automatic_optional_dependency(self) -> None:
        node_major = int(subprocess.check_output(["node", "-p", "process.versions.node.split('.')[0]"], text=True).strip())
        if node_major < 22:
            self.skipTest(f"Node >= 22 required for engines.node optionalDependencies check (found Node {node_major})")
        host_key = f"{platform.system().lower()}/{platform.machine().lower()}"
        abi = next((t["platformArchABI"] for t in TARGETS if host_key in t.get("hostKeys", ())), None)
        if abi is None:
            self.skipTest(f"Unsupported host platform: {host_key}")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); sdk_dir, native_dir, license_path = make_fixture_sdk(root, TEST_VERSION); dist = root / "dist"
            subprocess.run(["node", str(SCRIPTS_DIR / "prepare-ts-dist.cjs"), "--sdk-dir", str(sdk_dir), "--native-dir", str(native_dir), "--out-dir", str(dist), "--license", str(license_path)], check=True)
            subprocess.run(["node", str(SCRIPTS_DIR / "smoke-test-ts-tarballs.cjs"), "--dist-dir", str(dist), "--platform-abi", abi, "--only-registry-test", "--stub-external-deps"], check=True)


if __name__ == "__main__":
    unittest.main()
