#!/usr/bin/env python3
"""Unit tests for the TypeScript SDK npm release scripts."""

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
from pathlib import Path
from unittest import mock
from urllib.parse import quote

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

        commit_a = "a" * 40
        commit_b = "b" * 40

        def make_fixtures(
            version: str,
            *,
            commit: str = commit_a,
            workflow_path: str = ".github/workflows/release-train.yml",
            include_git_head: bool = True,
        ) -> tuple[dict[str, dict], dict[str, dict]]:
            docs, stmts = {}, {}
            for pkg in mod.PACKAGES:
                digest = hashlib.sha512(f"{pkg}@{version}".encode()).digest()
                att_url = f"https://registry.npmjs.org/-/npm/v1/attestations/{pkg}@{version}"
                meta = {
                    "name": pkg,
                    "version": version,
                    "dist": {"integrity": "sha512-" + base64.b64encode(digest).decode(), "attestations": {"url": att_url}},
                }
                if include_git_head:
                    meta["gitHead"] = commit
                docs[f"https://registry.npmjs.org/{pkg.replace('/', '%2F')}/{version}"] = meta
                docs[att_url] = {"attestations": [{"predicateType": mod.SLSA_PREDICATE_TYPE, "bundle": {"id": pkg}}]}
                stmts[pkg] = {
                    "_type": "https://in-toto.io/Statement/v1",
                    "predicateType": mod.SLSA_PREDICATE_TYPE,
                    "subject": [{"name": f"pkg:npm/{quote(pkg, safe='/')}@{version}", "digest": {"sha512": digest.hex()}}],
                    "predicate": {
                        "buildDefinition": {
                            "externalParameters": {
                                "workflow": {
                                    "repository": f"https://github.com/{mod.REPOSITORY}",
                                    "path": workflow_path,
                                }
                            },
                            "resolvedDependencies": [
                                {
                                    "uri": f"git+https://github.com/{mod.REPOSITORY}@refs/heads/main",
                                    "digest": {"gitCommit": commit},
                                }
                            ],
                        }
                    },
                }
            return docs, stmts

        docs, stmts = make_fixtures("0.1.0")
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: stmts[b["id"]]):
            self.assertEqual(len(mod.check_release(version="0.1.0", get_json=docs.get)), 5)
            partial = {k: v for k, v in docs.items() if k != "https://registry.npmjs.org/@bittensor%2Fsdk/0.1.0"}
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", get_json=partial.get)
            no_att = {k: v for k, v in docs.items() if not k.endswith("@bittensor/sdk@0.1.0")}
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", get_json=no_att.get)
            with self.assertRaises(ValueError):
                mod.check_release(version="0.1.0-rc.1", get_json=docs.get)

        bad_digest = json.loads(json.dumps(stmts))
        bad_digest["@bittensor/sdk"]["subject"][0]["digest"]["sha512"] = "00" * 64
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: bad_digest[b["id"]]):
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", get_json=docs.get)

        with mock.patch.object(mod, "_verify_dsse", side_effect=mod.IncompleteRelease("bad sig")):
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", get_json=docs.get)

        rc_docs, rc_stmts = make_fixtures("0.1.0-rc.1")
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: rc_stmts[b["id"]]):
            self.assertEqual(
                len(mod.check_release(version="0.1.0-rc.1", allow_prerelease=True, environment="testnet", expected_commit=commit_a, get_json=rc_docs.get)),
                5,
            )

        # H1: Mixed commits across the 5 packages must fail closed.
        mixed_stmts = json.loads(json.dumps(stmts))
        mixed_docs = json.loads(json.dumps(docs))
        mixed_stmts["@bittensor/sdk"]["predicate"]["buildDefinition"]["resolvedDependencies"][0]["digest"]["gitCommit"] = commit_b
        mixed_docs["https://registry.npmjs.org/@bittensor%2Fsdk/0.1.0"]["gitHead"] = commit_b
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: mixed_stmts[b["id"]]):
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", get_json=mixed_docs.get)

        # H1: Wrong expected_commit must fail closed; matching expected_commit passes.
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: stmts[b["id"]]):
            self.assertEqual(len(mod.check_release(version="0.1.0", expected_commit=commit_a, get_json=docs.get)), 5)
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", expected_commit=commit_b, get_json=docs.get)
            with self.assertRaises(ValueError):
                mod.check_release(version="0.1.0", expected_commit="not-a-sha", get_json=docs.get)

        # H1: Watcher (running on main=commit_b) resuming release-train (commit_a) succeeds when gitHead=commit_a.
        hybrid_stmts = json.loads(json.dumps(stmts))
        hybrid_stmts["@bittensor/sdk"]["predicate"]["buildDefinition"]["externalParameters"]["workflow"]["path"] = ".github/workflows/watch-mainnet-release.yml"
        hybrid_stmts["@bittensor/sdk"]["predicate"]["buildDefinition"]["resolvedDependencies"][0]["digest"]["gitCommit"] = commit_b
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: hybrid_stmts[b["id"]]):
            self.assertEqual(len(mod.check_release(version="0.1.0", expected_commit=commit_a, get_json=docs.get)), 5)

        # H1: Watcher provenance without package gitHead must fail closed.
        no_head_docs, no_head_stmts = make_fixtures(
            "0.1.0",
            commit=commit_b,
            workflow_path=".github/workflows/watch-mainnet-release.yml",
            include_git_head=False,
        )
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: no_head_stmts[b["id"]]):
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", get_json=no_head_docs.get)

        # F-05: Cross-origin dist.attestations.url must fail closed.
        evil_docs = json.loads(json.dumps(docs))
        evil_docs["https://registry.npmjs.org/@bittensor%2Fsdk/0.1.0"]["dist"]["attestations"]["url"] = "https://evil.example/att"
        with mock.patch.object(mod, "_verify_dsse", side_effect=lambda b, *_: stmts[b["id"]]):
            with self.assertRaises(mod.IncompleteRelease):
                mod.check_release(version="0.1.0", get_json=evil_docs.get)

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
            # provenance-verified idempotent skip, token stripping, and platform-first order).
            log_file = root / "npm-calls.log"
            check_log = root / "check-calls.log"
            mock_check = root / "mock-check"
            mock_check.write_text(
                f"""#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "{check_log}"
exit 0
"""
            )
            mock_check.chmod(mock_check.stat().st_mode | stat.S_IXUSR)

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
    printf '%s\\n' '{{"name":"@bittensor/sdk-linux-x64-gnu","version":"0.1.0"}}'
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
                    "--check-bin",
                    str(mock_check),
                ],
                env=old_env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_old.returncode, 0)
            self.assertIn("11.5.1", res_old.stderr)

            # npm 11.5.1 succeeds, strips auth tokens, skips already-published linux-x64-gnu
            # after verifying provenance, and publishes remaining 3 platform packages BEFORE @bittensor/sdk.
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
                    "--check-bin",
                    str(mock_check),
                ],
                env=ok_env,
                check=True,
            )
            check_calls = check_log.read_text().splitlines()
            self.assertEqual(
                check_calls,
                ["--version 0.1.0 --package @bittensor/sdk-linux-x64-gnu --environment mainnet"],
            )
            calls = log_file.read_text().splitlines()
            publish_calls = [c for c in calls if c.startswith("publish ")]
            self.assertEqual(len(publish_calls), 4)
            self.assertIn("bittensor-sdk-linux-arm64-gnu-0.1.0.tgz --access public --provenance", publish_calls[0])
            self.assertIn("bittensor-sdk-darwin-arm64-0.1.0.tgz --access public --provenance", publish_calls[1])
            self.assertIn("bittensor-sdk-darwin-x64-0.1.0.tgz --access public --provenance", publish_calls[2])
            self.assertIn("bittensor-sdk-0.1.0.tgz --access public --provenance", publish_calls[3])


    def test_source_package_json_keeps_private_and_node_glob(self) -> None:
        pkg = json.loads((REPO_ROOT / "sdk" / "bittensor-ts" / "package.json").read_text())
        self.assertTrue(pkg.get("private"))
        self.assertEqual(pkg.get("publishConfig", {}).get("access"), "public")
        self.assertIn("*.node", pkg.get("files", []))

    def test_relabel_fails_when_native_loader_version_marker_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            in_dir = root / "in"
            out_dir = root / "out"
            in_dir.mkdir()
            entries = []
            for name in (
                "@bittensor/sdk-linux-x64-gnu",
                "@bittensor/sdk-linux-arm64-gnu",
                "@bittensor/sdk-darwin-arm64",
                "@bittensor/sdk-darwin-x64",
                "@bittensor/sdk",
            ):
                slug = name.lstrip("@").replace("/", "-")
                filename = f"{slug}-0.1.0.tgz"
                pkg_json = {"name": name, "version": "0.1.0", "publishConfig": {"access": "public"}}
                if name == "@bittensor/sdk":
                    pkg_json["optionalDependencies"] = {
                        "@bittensor/sdk-linux-x64-gnu": "0.1.0",
                        "@bittensor/sdk-linux-arm64-gnu": "0.1.0",
                        "@bittensor/sdk-darwin-arm64": "0.1.0",
                        "@bittensor/sdk-darwin-x64": "0.1.0",
                    }
                tgz = in_dir / filename
                with tarfile.open(tgz, "w:gz") as tf:
                    raw = json.dumps(pkg_json).encode()
                    info = tarfile.TarInfo("package/package.json")
                    info.size = len(raw)
                    tf.addfile(info, __import__("io").BytesIO(raw))
                    if name == "@bittensor/sdk":
                        loader = b"// no version guard here\nmodule.exports = {}\n"
                        linfo = tarfile.TarInfo("package/native.cjs")
                        linfo.size = len(loader)
                        tf.addfile(linfo, __import__("io").BytesIO(loader))
                entries.append(
                    {
                        "name": name,
                        "version": "0.1.0",
                        "platformArchABI": None if name == "@bittensor/sdk" else name.removeprefix("@bittensor/sdk-"),
                        "filename": filename,
                        "sha256": hashlib.sha256(tgz.read_bytes()).hexdigest(),
                    }
                )
            (in_dir / "manifest.json").write_text(json.dumps({"schema": 1, "version": "0.1.0", "packages": entries}))
            res = subprocess.run(
                ["node", str(SCRIPTS_DIR / "relabel-ts-dist.cjs"), "--in-dir", str(in_dir), "--out-dir", str(out_dir), "--version", "0.1.0-rc.1"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("did not contain expected version guard tokens", res.stderr)

    def test_watcher_workflow_invariants(self) -> None:
        wf = (REPO_ROOT / ".github" / "workflows" / "watch-mainnet-release.yml").read_text()
        self.assertIn('if [ "${INPUT_TS_ONLY:-false}" = true ]; then', wf)
        self.assertIn("needs.check.outputs.release_needed == 'false'", wf)
        self.assertIn('"$RUNNER_TEMP/install-tool.sh" wasm-pack wasm-bindgen wasm-opt', wf)
        self.assertIn("--locked --script .github/scripts/check-ts-release.py", wf)

if __name__ == "__main__":
    unittest.main()
