#!/usr/bin/env python3
"""Unit tests for the TypeScript SDK npm release scripts."""

from __future__ import annotations

import importlib.util
import json
import os
import stat
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent.parent


def load_check_ts_release():
    spec = importlib.util.spec_from_file_location(
        "check_ts_release", SCRIPTS_DIR / "check-ts-release.py"
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


class TsReleaseScriptsTest(unittest.TestCase):
    def test_check_ts_release_complete_and_incomplete(self) -> None:
        mod = load_check_ts_release()
        present = {
            f"https://registry.npmjs.org/{pkg.replace('/', '%2F')}/0.1.0": {
                "name": pkg,
                "version": "0.1.0",
            }
            for pkg in mod.PACKAGES
        }
        verified = mod.check_release(version="0.1.0", get_json=present.get)
        self.assertEqual(len(verified), 5)

        partial = dict(present)
        partial.pop("https://registry.npmjs.org/@bittensor%2Fsdk/0.1.0")
        with self.assertRaises(mod.IncompleteRelease):
            mod.check_release(version="0.1.0", get_json=partial.get)

        with self.assertRaises(ValueError):
            mod.check_release(version="0.1.0-rc.1", get_json=present.get)

        rc_present = {
            f"https://registry.npmjs.org/{pkg.replace('/', '%2F')}/0.1.0-rc.1": {
                "name": pkg,
                "version": "0.1.0-rc.1",
            }
            for pkg in mod.PACKAGES
        }
        verified_rc = mod.check_release(
            version="0.1.0-rc.1", allow_prerelease=True, get_json=rc_present.get
        )
        self.assertEqual(len(verified_rc), 5)

    def test_prepare_relabel_and_publish_flow(self) -> None:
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
                "if (bindingPackageVersion !== '0.1.0') throw new Error('expected 0.1.0 but got ' + bindingPackageVersion);\n"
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
            self.assertEqual(manifest["version"], "0.1.0")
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
                    {
                        "@bittensor/sdk-linux-x64-gnu": "0.1.0",
                        "@bittensor/sdk-linux-arm64-gnu": "0.1.0",
                        "@bittensor/sdk-darwin-arm64": "0.1.0",
                        "@bittensor/sdk-darwin-x64": "0.1.0",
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
                    "0.1.0-rc.42",
                ],
                check=True,
            )
            rc_manifest = json.loads((rc_dist / "manifest.json").read_text())
            self.assertEqual(rc_manifest["version"], "0.1.0-rc.42")
            rc_main_tgz = rc_dist / rc_manifest["packages"][-1]["filename"]
            with tarfile.open(rc_main_tgz, "r:gz") as tf:
                pkg_json = json.loads(tf.extractfile("package/package.json").read().decode())
                self.assertEqual(pkg_json["version"], "0.1.0-rc.42")
                self.assertEqual(
                    pkg_json["optionalDependencies"]["@bittensor/sdk-linux-x64-gnu"],
                    "0.1.0-rc.42",
                )
                loader = tf.extractfile("package/native.cjs").read().decode()
                self.assertIn("bindingPackageVersion !== '0.1.0-rc.42'", loader)

            # Test publish-ts-npm.cjs with a mock npm binary (verifying version gate,
            # idempotent skip, token stripping, and platform-first publish order).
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
  if [ "$2" = "@bittensor/sdk-linux-x64-gnu@0.1.0" ]; then
    echo "0.1.0"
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
                    "0.1.0",
                    "--npm-bin",
                    str(mock_npm),
                ],
                env=old_env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_old.returncode, 0)
            self.assertIn("11.5.1", res_old.stderr)

            # npm 11.5.1 succeeds, strips auth tokens, skips already-published linux-x64-gnu,
            # and publishes the remaining 3 platform packages BEFORE @bittensor/sdk.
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
                    "0.1.0",
                    "--npm-bin",
                    str(mock_npm),
                ],
                env=ok_env,
                check=True,
            )
            calls = log_file.read_text().splitlines()
            publish_calls = [c for c in calls if c.startswith("publish ")]
            self.assertEqual(len(publish_calls), 4)
            self.assertIn("bittensor-sdk-linux-arm64-gnu-0.1.0.tgz --access public --provenance", publish_calls[0])
            self.assertIn("bittensor-sdk-darwin-arm64-0.1.0.tgz --access public --provenance", publish_calls[1])
            self.assertIn("bittensor-sdk-darwin-x64-0.1.0.tgz --access public --provenance", publish_calls[2])
            self.assertIn("bittensor-sdk-0.1.0.tgz --access public --provenance", publish_calls[3])


if __name__ == "__main__":
    unittest.main()
