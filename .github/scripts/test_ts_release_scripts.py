#!/usr/bin/env python3
"""Unit tests for the TypeScript SDK npm release helper scripts."""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import os
import stat
import subprocess
import tarfile
import tempfile
import unittest
from functools import lru_cache
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / ".github" / "scripts"
TS_SDK_VERSION = json.loads(
    (REPO_ROOT / "sdk" / "bittensor-ts" / "package.json").read_text()
)["version"]


def _load_check_ts_release():
    spec = importlib.util.spec_from_file_location(
        "check_ts_release", SCRIPTS_DIR / "check-ts-release.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@lru_cache(maxsize=4)
def _make_cert_b64(environment: str) -> str:
    with tempfile.TemporaryDirectory() as tmp:
        cfg = Path(tmp) / "ext.cnf"
        cfg.write_text(
            "[req]\ndistinguished_name=dn\nx509_extensions=ext\n"
            "[dn]\nCN=test\n"
            f"[ext]\n1.3.6.1.4.1.57264.1.23=ASN1:UTF8String:{environment}\n"
        )
        der = subprocess.check_output(
            [
                "openssl", "req", "-x509", "-newkey", "ec",
                "-pkeyopt", "ec_paramgen_curve:prime256v1",
                "-nodes", "-keyout", str(Path(tmp) / "k.pem"),
                "-subj", "/CN=test", "-days", "1",
                "-config", str(cfg), "-outform", "DER",
            ],
            stderr=subprocess.DEVNULL,
        )
        return base64.b64encode(der).decode("ascii")


def _make_npm_responses(
    packages: tuple[str, ...],
    version: str,
    *,
    repository: str = "RaoFoundation/subtensor",
    workflow: str = "release-train.yml",
    ref: str = "refs/heads/main",
    environment: str = "mainnet",
    tamper_digest: bool = False,
) -> dict[str, dict]:
    cert_b64 = _make_cert_b64(environment)
    responses: dict[str, dict] = {}
    for pkg in packages:
        raw_digest = hashlib.sha512(f"{pkg}@{version}".encode()).digest()
        sri = "sha512-" + base64.b64encode(raw_digest).decode("ascii")
        att_hex = ("00" * 64) if tamper_digest else raw_digest.hex()
        encoded_pkg = pkg.replace("/", "%2F")
        responses[f"https://registry.npmjs.org/{encoded_pkg}/{version}"] = {
            "name": pkg,
            "version": version,
            "dist": {"integrity": sri},
        }
        statement = {
            "_type": "https://in-toto.io/Statement/v1",
            "predicateType": "https://slsa.dev/provenance/v1",
            "subject": [
                {
                    "name": f"pkg:npm/{pkg.replace('@', '%40')}@{version}",
                    "digest": {"sha512": att_hex},
                }
            ],
            "predicate": {
                "buildDefinition": {
                    "buildType": "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1",
                    "externalParameters": {
                        "workflow": {
                            "repository": f"https://github.com/{repository}",
                            "path": f".github/workflows/{workflow}",
                            "ref": ref,
                        }
                    },
                }
            },
        }
        payload = base64.b64encode(json.dumps(statement).encode()).decode("ascii")
        responses[f"https://registry.npmjs.org/-/npm/v1/attestations/{encoded_pkg}@{version}"] = {
            "attestations": [
                {
                    "predicateType": "https://slsa.dev/provenance/v1",
                    "bundle": {
                        "verificationMaterial": {"certificate": {"rawBytes": cert_b64}},
                        "dsseEnvelope": {"payload": payload},
                    },
                }
            ]
        }
    return responses


class TestTsReleaseScripts(unittest.TestCase):
    def test_check_ts_release_complete_incomplete_and_provenance(self) -> None:
        mod = _load_check_ts_release()
        present = _make_npm_responses(mod.PACKAGES, "0.1.0")
        verified = mod.check_release(version="0.1.0", get_json=present.get)
        self.assertEqual(len(verified), 5)

        single = mod.check_release(
            version="0.1.0", packages=("@bittensor/sdk",), get_json=present.get
        )
        self.assertEqual(single, ["@bittensor/sdk@0.1.0"])

        partial = dict(present)
        partial.pop("https://registry.npmjs.org/@bittensor%2Fsdk/0.1.0")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=partial.get)

        no_att = dict(present)
        no_att.pop("https://registry.npmjs.org/-/npm/v1/attestations/@bittensor%2Fsdk@0.1.0")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=no_att.get)

        bad_digest = _make_npm_responses(mod.PACKAGES, "0.1.0", tamper_digest=True)
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=bad_digest.get)

        wrong_repo = _make_npm_responses(mod.PACKAGES, "0.1.0", repository="evil/subtensor")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=wrong_repo.get)

        wrong_wf = _make_npm_responses(mod.PACKAGES, "0.1.0", workflow="untrusted.yml")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=wrong_wf.get)

        wrong_ref = _make_npm_responses(mod.PACKAGES, "0.1.0", ref="refs/heads/feature")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=wrong_ref.get)

        wrong_env = _make_npm_responses(mod.PACKAGES, "0.1.0", environment="testnet")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=wrong_env.get)

        with self.assertRaises(ValueError):
            mod.check_release(version="0.1.0-rc.1", get_json=present.get)

        rc_present = _make_npm_responses(mod.PACKAGES, "0.1.0-rc.1", environment="testnet")
        verified_rc = mod.check_release(
            version="0.1.0-rc.1",
            environment="testnet",
            allow_prerelease=True,
            get_json=rc_present.get,
        )
        self.assertEqual(len(verified_rc), 5)

    def test_prepare_relabel_and_publish_flow(self) -> None:
        ver = TS_SDK_VERSION
        rc_ver = f"{ver}-rc.42"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk_dir = root / "sdk"
            native_dir = root / "native"
            stable_dist = root / "stable-dist"
            rc_dist = root / "rc-dist"
            (sdk_dir / "dist" / "wasm").mkdir(parents=True)
            native_dir.mkdir(parents=True)

            # Copy the real package.json, README.md, SHARED_POLICY.md, LICENSE.
            for name in ("package.json", "README.md", "SHARED_POLICY.md"):
                (sdk_dir / name).write_bytes(
                    (REPO_ROOT / "sdk" / "bittensor-ts" / name).read_bytes()
                )
            license_path = root / "LICENSE"
            license_path.write_bytes((REPO_ROOT / "LICENSE").read_bytes())

            # Populate built dist files PLUS stray .map and .node files to ensure exclusion.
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
            (sdk_dir / "bittensor_sdk.linux-x64-gnu.node").write_bytes(b"STRAY_NODE")

            (native_dir / "native.cjs").write_text(
                f"if (bindingPackageVersion !== '{ver}') throw new Error('expected {ver} but got ' + bindingPackageVersion);\n"
            )
            (native_dir / "native.generated.d.ts").write_text("export function bindingVersion(): string\n")
            for plat in ("linux-x64-gnu", "linux-arm64-gnu", "darwin-arm64", "darwin-x64"):
                (native_dir / f"bittensor_sdk.{plat}.node").write_bytes(f"BIN-{plat}".encode())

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

            manifest = json.loads((stable_dist / "manifest.json").read_text())
            self.assertEqual(manifest["version"], ver)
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

            # Verify root tarball contents directly (private stripped, no .map/.node).
            main_tgz = stable_dist / manifest["packages"][-1]["filename"]
            with tarfile.open(main_tgz, "r:gz") as tf:
                names = set(tf.getnames())
                self.assertIn("package/dist/wasm/bittensor_core_wasm_bg.wasm", names)
                self.assertIn("package/native.cjs", names)
                self.assertIn("package/LICENSE", names)
                self.assertFalse(any(n.endswith(".map") for n in names))
                self.assertFalse(any(n.endswith(".node") for n in names))
                pkg_json = json.loads(tf.extractfile("package/package.json").read().decode())
                self.assertNotIn("private", pkg_json)
                self.assertEqual(
                    pkg_json["optionalDependencies"],
                    {
                        "@bittensor/sdk-linux-x64-gnu": ver,
                        "@bittensor/sdk-linux-arm64-gnu": ver,
                        "@bittensor/sdk-darwin-arm64": ver,
                        "@bittensor/sdk-darwin-x64": ver,
                    },
                )

            # Test relabel-ts-dist.cjs for RC.
            subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "relabel-ts-dist.cjs"),
                    "--in-dir",
                    str(stable_dist),
                    "--out-dir",
                    str(rc_dist),
                    "--version",
                    rc_ver,
                ],
                check=True,
            )
            rc_manifest = json.loads((rc_dist / "manifest.json").read_text())
            self.assertEqual(rc_manifest["version"], rc_ver)
            rc_main_tgz = rc_dist / rc_manifest["packages"][-1]["filename"]
            with tarfile.open(rc_main_tgz, "r:gz") as tf:
                pkg_json = json.loads(tf.extractfile("package/package.json").read().decode())
                self.assertEqual(pkg_json["version"], rc_ver)
                self.assertEqual(
                    pkg_json["optionalDependencies"]["@bittensor/sdk-linux-x64-gnu"],
                    rc_ver,
                )
                loader = tf.extractfile("package/native.cjs").read().decode()
                self.assertIn(f"bindingPackageVersion !== '{rc_ver}'", loader)

            # Compute exact SHA-512 SRI for linux-x64-gnu tarball.
            linux_x64_tgz = stable_dist / manifest["packages"][0]["filename"]
            linux_x64_sri = "sha512-" + base64.b64encode(
                hashlib.sha512(linux_x64_tgz.read_bytes()).digest()
            ).decode("ascii")

            # Test publish-ts-npm.cjs with a mock npm binary (verifying version gate,
            # pre-flight dist.integrity check, token stripping, and platform-first order).
            log_file = root / "npm-calls.log"
            mock_npm = root / "mock-npm"
            mock_npm.write_text(
                f"""#!/usr/bin/env bash
set -euo pipefail
if [ "$1" = "--version" ]; then
  echo "${{MOCK_NPM_VERSION:-11.5.1}}"
  exit 0
fi
if [ -n "${{NPM_TOKEN:-}}" ] || [ -n "${{NODE_AUTH_TOKEN:-}}" ]; then
  echo "ERROR: auth token leaked into npm env" >&2
  exit 99
fi
echo "$*" >> "{log_file}"
if [ "$1" = "view" ]; then
  if [ "$2" = "@bittensor/sdk-linux-x64-gnu@{ver}" ]; then
    printf '"%s"\\n' "${{MOCK_LINUX_SRI:-{linux_x64_sri}}}"
    exit 0
  fi
  if [ "$2" = "@bittensor/sdk@{ver}" ] && [ -n "${{MOCK_ROOT_SRI:-}}" ]; then
    printf '"%s"\\n' "$MOCK_ROOT_SRI"
    exit 0
  fi
  echo "npm error code E404" >&2
  exit 1
fi
if [ "$1" = "publish" ]; then
  exit 0
fi
exit 2
"""
            )
            mock_npm.chmod(mock_npm.stat().st_mode | stat.S_IXUSR)

            # Older npm must fail closed.
            old_env = dict(os.environ, MOCK_NPM_VERSION="11.5.0")
            res_old = subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                    "--dist-dir",
                    str(stable_dist),
                    "--expected-version",
                    ver,
                    "--npm-bin",
                    str(mock_npm),
                ],
                env=old_env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_old.returncode, 0)
            self.assertIn("11.5.1", res_old.stderr)

            # Digest mismatch on package 5 must fail in pre-flight with ZERO publishes.
            bad_env = dict(os.environ, MOCK_NPM_VERSION="11.5.1", MOCK_ROOT_SRI="sha512-AAAA")
            res_bad = subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                    "--dist-dir",
                    str(stable_dist),
                    "--expected-version",
                    ver,
                    "--npm-bin",
                    str(mock_npm),
                ],
                env=bad_env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_bad.returncode, 0)
            self.assertIn("dist.integrity", res_bad.stderr)
            pre_calls = log_file.read_text().splitlines()
            self.assertEqual([c for c in pre_calls if c.startswith("publish ")], [])
            log_file.unlink()

            # npm 11.5.1 succeeds, strips auth tokens, skips already-published linux-x64-gnu
            # with matching SRI, and publishes the remaining 3 platform packages BEFORE @bittensor/sdk.
            ok_env = dict(
                os.environ,
                MOCK_NPM_VERSION="11.5.1",
                NPM_TOKEN="should-be-stripped",
                NODE_AUTH_TOKEN="should-be-stripped",
            )
            subprocess.run(
                [
                    "node",
                    str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                    "--dist-dir",
                    str(stable_dist),
                    "--expected-version",
                    ver,
                    "--npm-bin",
                    str(mock_npm),
                ],
                env=ok_env,
                check=True,
            )
            calls = log_file.read_text().splitlines()
            publish_calls = [c for c in calls if c.startswith("publish ")]
            self.assertEqual(len(publish_calls), 4)
            self.assertIn(f"bittensor-sdk-linux-arm64-gnu-{ver}.tgz --access public --provenance", publish_calls[0])
            self.assertIn(f"bittensor-sdk-darwin-arm64-{ver}.tgz --access public --provenance", publish_calls[1])
            self.assertIn(f"bittensor-sdk-darwin-x64-{ver}.tgz --access public --provenance", publish_calls[2])
            self.assertIn(f"bittensor-sdk-{ver}.tgz --access public --provenance", publish_calls[3])


if __name__ == "__main__":
    unittest.main()
