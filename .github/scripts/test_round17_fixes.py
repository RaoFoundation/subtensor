#!/usr/bin/env python3
"""Modular regression tests for Round 17 fixes (CI-1, C-1, H-1..H-5, M-1..M-15, L-1..L-24).

Added as a dedicated standalone suite without modifying any pre-existing test files.
"""

from __future__ import annotations

import base64
import datetime
import hashlib
import http.server
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
import zipfile
from pathlib import Path
from unittest import mock

import yaml

SCRIPTS_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parents[1]
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import release_archive  # noqa: E402


def _load_mod(name: str, filename: str):
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, SCRIPTS_DIR / filename)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


check_ts = _load_mod("check_ts_release_r17", "check-ts-release.py")
check_py = _load_mod("check_python_release_r17", "check-python-release.py")
verify_art = _load_mod("verify_release_artifact_r17", "verify-release-artifact.py")
select_dist = _load_mod("select_stable_dist_r17", "select-stable-dist.py")
sdk_build_key = _load_mod("sdk_build_key_r17", "sdk-build-key.py")


class TestCI1AndPathCoverage(unittest.TestCase):
    """CI-1 (tomlkit in sdk-tests) and L-3 (release_archive.py + rust-setup path coverage)."""

    def test_ci1_sdk_tests_provisions_hash_pinned_tomlkit_venv(self) -> None:
        wf = yaml.safe_load((REPO_ROOT / ".github/workflows/runtime-checks.yml").read_text(encoding="utf-8"))
        sdk_steps = "\n".join(s.get("run", "") for s in wf["jobs"]["sdk-tests"]["steps"])
        self.assertIn("sdk-dist-test-venv", sdk_steps)
        self.assertIn("sdk-build-requirements.txt", sdk_steps)
        self.assertIn("--require-hashes", sdk_steps)
        self.assertIn("test_prepare_sdk_dist.py", sdk_steps)

        # Also verify the extracted requirements lines from sdk-build-requirements.txt are non-empty.
        reqs_txt = (REPO_ROOT / ".github/scripts/deploy/sdk-build-requirements.txt").read_text(encoding="utf-8")
        self.assertIn("tomlkit==", reqs_txt)
        self.assertIn("packaging==", reqs_txt)

        # Verify test_round17_fixes.py itself is wired into runtime-checks.yml release tooling.
        tooling_steps = "\n".join(s.get("run", "") for s in wf["jobs"]["release-notes"]["steps"])
        self.assertIn("test_round17_fixes.py", tooling_steps)
        self.assertIn("pyasn1", tooling_steps)

    def test_l3_path_filters_include_release_archive_and_rust_setup(self) -> None:
        for classifier, expected_kv in (
            ("classify-runtime-changes.sh", "python_sdk=true"),
            ("classify-rust-changes.sh", "rust=true"),
            ("classify-bittensor-e2e-changes.sh", "e2e=true"),
            ("classify-typescript-e2e-changes.sh", "evm=true"),
        ):
            with tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp) / "out.txt"
                subprocess.run(
                    ["bash", str(SCRIPTS_DIR / classifier), str(out)],
                    input=".github/scripts/release_archive.py\n",
                    text=True,
                    check=True,
                    capture_output=True,
                )
                self.assertIn(expected_kv, out.read_text(encoding="utf-8"), f"{classifier} missed release_archive.py")

        for wf_rel in (
            ".github/workflows/check-docker.yml",
            ".github/workflows/validate-sccache.yml",
            ".github/workflows/eco-tests.yml",
        ):
            self.assertIn("release_archive", (REPO_ROOT / wf_rel).read_text(encoding="utf-8"))

        self.assertIn(".github/actions/rust-setup", sdk_build_key.BUILDS["wheel"].inputs)
        wheel_wf = yaml.safe_load((REPO_ROOT / ".github/workflows/check-core-wheels.yml").read_text(encoding="utf-8"))
        self.assertIn(".github/actions/rust-setup/**", wheel_wf[True]["pull_request"]["paths"])


class TestC1AndM11WatcherFallbackIsolation(unittest.TestCase):
    """C-1 (fail closed on /jobs error, never cache failed runs) and M-11 (per-target isolation)."""

    def _make_mock_gh(self, root: Path, script_body: str) -> Path:
        mock_bin = root / "bin"
        mock_bin.mkdir(parents=True, exist_ok=True)
        gh = mock_bin / "gh"
        gh.write_text(
            "#!/usr/bin/env bash\nset -euo pipefail\n"
            'slurp=false\nfor a in "$@"; do [ "$a" = "--slurp" ] && slurp=true; done\n'
            'emit() { if [ "$slurp" = true ]; then printf "[%s]\\n" "$1"; else printf "%s\\n" "$1"; fi; }\n'
            + script_body,
            encoding="utf-8",
        )
        gh.chmod(0o755)
        return mock_bin

    def test_c1_jobs_http_503_fails_closed_and_does_not_poison_cache(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache_file = root / "fallback-runs.json"
            mock_bin = self._make_mock_gh(
                root,
                r"""
ep="${!#}"
case "$ep" in
  *status=in_progress*)
    emit '{"total_count":1,"workflow_runs":[{"id":9002,"head_branch":"main","status":"in_progress","created_at":"2026-12-24T01:05:00Z"}]}'
    ;;
  *status=queued*|*status=waiting*|*status=requested*|*status=pending*|*status=action_required*)
    emit '{"total_count":0,"workflow_runs":[]}'
    ;;
  *status=completed*|*created=*)
    emit '{"total_count":1,"workflow_runs":[{"id":9001,"head_branch":"main","status":"completed","created_at":"2026-12-24T01:02:00Z"}]}'
    ;;
  */actions/runs/*/jobs*)
    echo "HTTP 503 Service Unavailable" >&2
    exit 1
    ;;
  *) echo "unexpected $ep" >&2; exit 2 ;;
esac
""",
            )
            env = dict(
                os.environ,
                PATH=f"{mock_bin}:{os.environ.get('PATH', '')}",
                GITHUB_REPOSITORY="RaoFoundation/subtensor",
                GITHUB_RUN_ID="9999",
                GH_API_RETRY_ATTEMPTS="1",
                GH_API_RETRY_DELAY="0",
                TS_FALLBACK_CACHE_FILE=str(cache_file),
            )
            res = subprocess.run(
                [
                    "bash",
                    str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"),
                    "--target",
                    "python,ts",
                    "v601",
                    "2026-12-24T01:00:00Z",
                ],
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("python_auto_fallback=error", res.stdout)
            self.assertIn("ts_auto_fallback=error", res.stdout)
            self.assertNotIn("python_auto_fallback=true", res.stdout)
            self.assertNotIn("ts_auto_fallback=true", res.stdout)
            if cache_file.exists():
                cached = json.loads(cache_file.read_text(encoding="utf-8"))
                self.assertNotIn("9001", cached.get("runs", {}))
                self.assertNotIn("9002", cached.get("runs", {}))

    def test_m11_per_target_budget_and_error_isolation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # With MAX_JOB_QUERIES=1 and 3 historical runs:
            # - python inspects 9003 (query 1 -> blocks python -> python_auto_fallback=false, stops);
            # - ts reuses memoized 9003 (0 queries, clean), inspects 9002 (query 1, clean), then
            #   reaches 9001 (query 2 > budget 1 -> ts_auto_fallback=error, exit 1) while python stays false!
            mock_bin = self._make_mock_gh(
                root,
                r"""
ep="${!#}"
case "$ep" in
  *status=in_progress*|*status=queued*|*status=waiting*|*status=requested*|*status=pending*|*status=action_required*)
    emit '{"total_count":0,"workflow_runs":[]}'
    ;;
  *status=completed*|*created=*)
    emit '{"total_count":3,"workflow_runs":[{"id":9003,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-12-24T01:07:00Z","updated_at":"2026-12-24T01:08:00Z"},{"id":9002,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-12-24T01:05:00Z","updated_at":"2026-12-24T01:06:00Z"},{"id":9001,"head_branch":"main","status":"completed","conclusion":"failure","created_at":"2026-12-24T01:02:00Z","updated_at":"2026-12-24T01:03:00Z"}]}'
    ;;
  */actions/runs/9003/jobs*)
    emit '{"total_count":1,"jobs":[{"id":1,"name":"Publish Python packages to PyPI (v601)","status":"completed","conclusion":"failure","steps":[]}]}'
    ;;
  */actions/runs/9002/jobs*|*/actions/runs/9001/jobs*)
    emit '{"total_count":1,"jobs":[{"id":2,"name":"Compare chain spec_version with main","status":"completed","conclusion":"success","steps":[]}]}'
    ;;
  *) echo "unexpected $ep" >&2; exit 2 ;;
esac
""",
            )
            env = dict(
                os.environ,
                PATH=f"{mock_bin}:{os.environ.get('PATH', '')}",
                GITHUB_REPOSITORY="RaoFoundation/subtensor",
                GITHUB_RUN_ID="9999",
                GH_API_RETRY_ATTEMPTS="1",
                GH_API_RETRY_DELAY="0",
                TS_FALLBACK_MAX_JOB_QUERIES="1",
            )
            res = subprocess.run(
                [
                    "bash",
                    str(SCRIPTS_DIR / "ts-watcher-fallback-state.sh"),
                    "--target",
                    "python,ts",
                    "v601",
                    "2026-12-24T01:00:00Z",
                ],
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("python_auto_fallback=false", res.stdout)
            self.assertIn("ts_auto_fallback=error", res.stdout)


class TestH1M7L5L17L19L24WorkflowsAndPlanning(unittest.TestCase):
    """H-1, M-7, L-5, L-17, L-19, L-24 workflow & shell helper contracts."""

    def test_h1_watcher_publish_sdk_uses_stable_python_pypi_concurrency(self) -> None:
        watch = yaml.safe_load((REPO_ROOT / ".github/workflows/watch-mainnet-release.yml").read_text(encoding="utf-8"))
        self.assertEqual(watch["jobs"]["publish-sdk"]["concurrency"]["group"], "stable-python-pypi")
        self.assertEqual(watch["jobs"]["announce-python"]["concurrency"]["group"], "announce-python-stable")

    def test_m7_and_l5_train_handoff_respects_fallback_ownership_and_trigger_check(self) -> None:
        def run_plan(**env_vars: str) -> dict[str, str]:
            env = dict(os.environ)
            env.setdefault("ENABLE_NPM_PUBLISH", "true")
            env.update(env_vars)
            out = subprocess.check_output(
                ["bash", str(SCRIPTS_DIR / "watch-mainnet-plan.sh"), "--decide"],
                env=env,
                text=True,
            )
            return dict(line.split("=", 1) for line in out.strip().splitlines())

        # M-7: automatic train_handoff=true post-finalization does NOT override fallback ownership.
        p_owned = run_plan(
            EVENT_NAME="workflow_dispatch",
            TRAIN_HANDOFF="true",
            RETRY_TARGET="ts",
            FORCE_TS_RETRY="true",
            RELEASE_NEEDED="false",
            TS_NEEDED="true",
            TS_AUTO_FALLBACK="false",
        )
        self.assertEqual(p_owned["ts_trigger"], "none")
        self.assertEqual(p_owned["ts_dispatch_eligible"], "false")

        # When fallback state grants ownership (ts_auto_fallback=true), train_handoff runs immediately.
        p_free = run_plan(
            EVENT_NAME="workflow_dispatch",
            TRAIN_HANDOFF="true",
            RETRY_TARGET="ts",
            FORCE_TS_RETRY="true",
            RELEASE_NEEDED="false",
            TS_NEEDED="true",
            TS_AUTO_FALLBACK="true",
        )
        self.assertEqual(p_free["ts_trigger"], "now")

        # Manual dispatch (TRAIN_HANDOFF=false) still overrides immediately.
        p_manual = run_plan(
            EVENT_NAME="workflow_dispatch",
            TRAIN_HANDOFF="false",
            RETRY_TARGET="ts",
            FORCE_TS_RETRY="true",
            RELEASE_NEEDED="false",
            TS_NEEDED="true",
            TS_AUTO_FALLBACK="false",
        )
        self.assertEqual(p_manual["ts_trigger"], "now")

        # L-5: scheduled run with pypi_check_error=true and ENABLE_NPM_PUBLISH=false (so ts_trigger=none
        # even if ts_auto_fallback=true) MUST exit 2 instead of 0.
        p_l5 = run_plan(
            EVENT_NAME="schedule",
            ENABLE_NPM_PUBLISH="false",
            RELEASE_NEEDED="false",
            PYPI_CHECK_ERROR="true",
            TS_NEEDED="true",
            TS_AUTO_FALLBACK="true",
        )
        self.assertEqual(p_l5["ts_trigger"], "none")
        self.assertEqual(p_l5["check_exit_code"], "2")

        # Confirm release-train.yml passes train_handoff=true on all 3 recovery dispatches.
        rt_raw = (REPO_ROOT / ".github/workflows/release-train.yml").read_text(encoding="utf-8")
        self.assertEqual(rt_raw.count("-f train_handoff=true"), 3)

    def test_l17_shared_python_publish_helper_and_combined_verify_select(self) -> None:
        for wf_name in ("watch-mainnet-release.yml", "release-train.yml", "publish-python-stable.yml"):
            raw = (REPO_ROOT / ".github/workflows" / wf_name).read_text(encoding="utf-8")
            self.assertIn(".github/scripts/publish-python-pypi.sh dist", raw)
            self.assertNotIn("uv publish --trusted-publishing always", raw)
            self.assertIn("--select", raw)

    def test_l19_gh_parse_release_json_distinguishes_draft_from_final(self) -> None:
        sha = "b" * 40
        for draft, pre, expected_state in (
            (True, False, "draft"),
            (True, True, "draft"),
            (False, True, "prerelease"),
            (False, False, "final"),
        ):
            payload = json.dumps({"target_commitish": sha, "draft": draft, "prerelease": pre, "published_at": "2026-12-24T00:00:00Z"})
            out = subprocess.check_output(
                [
                    "bash",
                    "-c",
                    f'source {json.dumps(str(SCRIPTS_DIR / "gh-api-retry.sh"))}; gh_parse_release_json "$1"; printf "%s %s %s %s" "$GH_RELEASE_STATE" "$GH_RELEASE_TARGET_SHA" "$GH_RELEASE_IS_DRAFT" "$GH_RELEASE_IS_PRERELEASE"',
                    "_",
                    payload,
                ],
                text=True,
            )
            self.assertEqual(out, f"{expected_state} {sha} {str(draft).lower()} {str(pre).lower()}")
        # Verify watch-mainnet-release.yml release job and release-train.yml propose-mainnet both pass --draft=false.
        self.assertIn("--draft=false", (REPO_ROOT / ".github/workflows/watch-mainnet-release.yml").read_text(encoding="utf-8"))
        self.assertIn("--draft=false", (REPO_ROOT / ".github/workflows/release-train.yml").read_text(encoding="utf-8"))

    def test_l24_watch_mainnet_delegates_post_turn_to_publish_and_verify_ts(self) -> None:
        watch = (REPO_ROOT / ".github/workflows/watch-mainnet-release.yml").read_text(encoding="utf-8")
        self.assertIn("publish-and-verify-ts.sh --precheck-only", watch)
        # Verify L-8 env checks in publish-and-verify-ts.sh
        res = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "publish-and-verify-ts.sh"), "--precheck-only"],
            env={"PATH": os.environ.get("PATH", ""), "TS_VERSION": "0.1.0", "NPM_ENV": "mainnet", "NPM_TAG": "latest"},
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("GITHUB_REPOSITORY", res.stderr)

        res_bad_dl = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "publish-and-verify-ts.sh"), "--precheck-only"],
            env={
                "PATH": os.environ.get("PATH", ""),
                "GITHUB_REPOSITORY": "RaoFoundation/subtensor",
                "TS_VERSION": "0.1.0",
                "NPM_ENV": "mainnet",
                "NPM_TAG": "latest",
                "JOB_DEADLINE": "not-a-number",
            },
            capture_output=True,
            text=True,
        )
        self.assertEqual(res_bad_dl.returncode, 2)


class TestH2H5L4L18NativeAndSubstrateRpc(unittest.TestCase):
    """H-2 (no-packaging dotted version compare), H-5 (clamped curl 28->124), L-4, L-18."""

    def test_h2_compare_dotted_versions_works_without_packaging(self) -> None:
        code = (
            "import sys\n"
            "sys.modules['packaging'] = None\n"
            "sys.modules['packaging.version'] = None\n"
            f"sys.path.insert(0, {str(SCRIPTS_DIR)!r})\n"
            "import release_archive\n"
            "assert release_archive.compare_dotted_versions('11.0', '11.0') == 0\n"
            "assert release_archive.compare_dotted_versions('11.0', '11.0.0') == 0\n"
            "assert release_archive.compare_dotted_versions('2.28', '2.17') == 1\n"
            "assert release_archive.compare_dotted_versions('2.17', '2.28') == -1\n"
        )
        subprocess.run([sys.executable, "-c", code], check=True)
        # Comparator bad args return exit 2 (distinct from rc=1 version rejection).
        rc_reject = subprocess.run(
            [sys.executable, str(SCRIPTS_DIR / "release_archive.py"), "compare-dotted", "2.28", "2.17"],
            capture_output=True,
        ).returncode
        rc_err = subprocess.run(
            [sys.executable, str(SCRIPTS_DIR / "release_archive.py"), "compare-dotted", "not-a-ver", "2.17"],
            capture_output=True,
        ).returncode
        self.assertEqual(rc_reject, 1)
        self.assertEqual(rc_err, 2)

    def test_h5_substrate_rpc_maps_clamped_curl_28_to_124(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"
            mock_bin.mkdir()
            curl = mock_bin / "curl"
            curl.write_text("#!/usr/bin/env bash\nsleep 2\nexit 28\n", encoding="utf-8")
            curl.chmod(0o755)
            deadline = int(time.time()) + 1
            res = subprocess.run(
                [
                    "bash",
                    "-c",
                    f'source {json.dumps(str(SCRIPTS_DIR / "substrate-runtime-lib.sh"))}; SUBSTRATE_RPC_DEADLINE={deadline} substrate_rpc https://rpc.example chain_getFinalizedHead "[]"',
                ],
                env=dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}"),
                capture_output=True,
                text=True,
            )
            self.assertEqual(res.returncode, 124)

    def test_l4_rust_toolchain_matching_and_dashdash_arg(self) -> None:
        installed = "\n".join([
            "nightly-2025-01-01-x86_64-unknown-linux-gnu",
            "1.85.0-beta.1-x86_64-unknown-linux-gnu",
            "1.85.0-x86_64-unknown-linux-gnu (default)",
            "stable-aarch64-apple-darwin",
        ])
        self.assertIsNone(release_archive.match_installed_rust_toolchain("nightly", installed))
        self.assertEqual(
            release_archive.match_installed_rust_toolchain("1.85.0", installed),
            "1.85.0-x86_64-unknown-linux-gnu",
        )
        self.assertEqual(
            release_archive.match_installed_rust_toolchain("stable", installed),
            "stable-aarch64-apple-darwin",
        )
        # install-rust-toolchain.sh preserves positional extra_components after `--`.
        with tempfile.TemporaryDirectory() as tmp:
            mock_bin = Path(tmp) / "bin"
            mock_bin.mkdir()
            log = Path(tmp) / "rustup.log"
            for tool in ("rustup", "cargo", "rustc"):
                p = mock_bin / tool
                p.write_text(f"#!/usr/bin/env bash\necho \"{tool} $*\" >> {json.dumps(str(log))}\n", encoding="utf-8")
                p.chmod(0o755)
            subprocess.run(
                ["bash", str(SCRIPTS_DIR / "install-rust-toolchain.sh"), "--", "rustfmt,clippy"],
                env=dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}"),
                check=True,
                capture_output=True,
            )
            logged = log.read_text(encoding="utf-8")
            self.assertIn("rustup component add rustfmt", logged)
            self.assertIn("rustup component add clippy", logged)


class TestH3H4M6M8PythonSourceVerification(unittest.TestCase):
    """H-3 (uncompressed > 64 MiB sdist), H-4 (patched vendored crates), M-6, M-8, L-16."""

    def test_h3_source_matches_handles_sdist_above_64mib_uncompressed(self) -> None:
        # 8 files x 9 MiB of zeros = 72 MiB uncompressed (< 10 MiB per member, ~75 KiB compressed).
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "sdk" / "python"
            pkg.mkdir(parents=True)
            (pkg / "pyproject.toml").write_text('[project]\nname = "bittensor"\nversion = "1.2.3.dev0"\n', encoding="utf-8")
            (pkg / "bittensor").mkdir()
            big_files: dict[str, bytes] = {}
            for i in range(8):
                rel = f"bittensor/big_{i}.bin"
                data = b"\x00" * (9 * 1024 * 1024)
                (pkg / rel).write_bytes(data)
                big_files[rel] = data
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            subprocess.run(["git", "add", "."], cwd=root, check=True)
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as tf:
                def add_bytes(name: str, payload: bytes) -> None:
                    ti = tarfile.TarInfo(f"bittensor-1.2.3/{name}")
                    ti.size = len(payload)
                    tf.addfile(ti, io.BytesIO(payload))
                add_bytes("pyproject.toml", b'[project]\nname = "bittensor"\nversion = "1.2.3"\n')
                for rel, data in big_files.items():
                    add_bytes(rel, data)
            sdist_bytes = buf.getvalue()
            self.assertLess(len(sdist_bytes), check_py.MAX_SDIST_SIZE)
            self.assertGreater(sum(len(v) for v in big_files.values()), check_py.MAX_SDIST_SIZE)
            orig_cwd = os.getcwd()
            os.chdir(root)
            try:
                self.assertTrue(check_py.source_matches(sdist_bytes, "bittensor-1.2.3.tar.gz", sdk=True))
            finally:
                os.chdir(orig_cwd)

    def test_h4_compiled_local_manifests_includes_patched_vendor_and_detects_drift(self) -> None:
        orig_cwd = os.getcwd()
        os.chdir(REPO_ROOT)
        try:
            roots, manifests, _allowed = check_py._discover_core_path_deps()
        finally:
            os.chdir(orig_cwd)
        self.assertIn("vendor/risc0-zkvm/Cargo.toml", manifests)
        self.assertIn("vendor/risc0-circuit-rv32im/Cargo.toml", manifests)
        self.assertTrue(any(p.startswith("vendor/polkadot-sdk/") for p in manifests))
        self.assertIn("vendor/risc0-zkvm/src/", roots)
        self.assertIn("vendor/risc0-circuit-rv32im/src/", roots)

        # Verify source_matches compares files inside a patched vendor crate and detects drift.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "sdk/bittensor-core-py/src").mkdir(parents=True)
            (root / "sdk/bittensor-core/src").mkdir(parents=True)
            (root / "vendor/risc0-zkvm/src").mkdir(parents=True)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["sdk/bittensor-core-py", "sdk/bittensor-core"]\n[patch.crates-io]\nrisc0-zkvm = { path = "vendor/risc0-zkvm" }\n',
                encoding="utf-8",
            )
            (root / "sdk/bittensor-core-py/pyproject.toml").write_text(
                '[project]\nname = "bittensor-core"\nversion = "0.1.0"\n[tool.maturin]\nmanifest-path = "Cargo.toml"\n',
                encoding="utf-8",
            )
            (root / "sdk/bittensor-core-py/Cargo.toml").write_text(
                '[package]\nname = "bittensor-core-py"\nversion = "0.1.0"\nedition = "2021"\n[dependencies]\nbittensor-core = { path = "../bittensor-core" }\nrisc0-zkvm = "1.0.0"\n',
                encoding="utf-8",
            )
            (root / "sdk/bittensor-core-py/src/lib.rs").write_text("pub fn core_py() {}\n", encoding="utf-8")
            (root / "sdk/bittensor-core/Cargo.toml").write_text(
                '[package]\nname = "bittensor-core"\nversion = "0.1.0"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (root / "sdk/bittensor-core/src/lib.rs").write_text("pub fn core() {}\n", encoding="utf-8")
            (root / "vendor/risc0-zkvm/Cargo.toml").write_text(
                '[package]\nname = "risc0-zkvm"\nversion = "1.0.0"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (root / "vendor/risc0-zkvm/src/lib.rs").write_text("pub fn patched() -> u32 { 1 }\n", encoding="utf-8")
            lock_txt = (
                'version = 4\n'
                '[[package]]\nname = "bittensor-core-py"\nversion = "0.1.0"\ndependencies = ["bittensor-core", "risc0-zkvm"]\n'
                '[[package]]\nname = "bittensor-core"\nversion = "0.1.0"\n'
                '[[package]]\nname = "risc0-zkvm"\nversion = "1.0.0"\n'
            )
            (root / "Cargo.lock").write_text(lock_txt, encoding="utf-8")
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            subprocess.run(["git", "add", "."], cwd=root, check=True)

            def build_sdist(vendor_src: bytes) -> bytes:
                buf = io.BytesIO()
                with tarfile.open(fileobj=buf, mode="w:gz") as tf:
                    entries = {
                        "pyproject.toml": (root / "sdk/bittensor-core-py/pyproject.toml").read_bytes(),
                        "Cargo.toml": (root / "Cargo.toml").read_bytes(),
                        "Cargo.lock": lock_txt.encode("utf-8"),
                        "sdk/bittensor-core-py/Cargo.toml": (root / "sdk/bittensor-core-py/Cargo.toml").read_bytes(),
                        "sdk/bittensor-core-py/src/lib.rs": b"pub fn core_py() {}\n",
                        "sdk/bittensor-core/Cargo.toml": (root / "sdk/bittensor-core/Cargo.toml").read_bytes(),
                        "sdk/bittensor-core/src/lib.rs": b"pub fn core() {}\n",
                        "vendor/risc0-zkvm/Cargo.toml": (root / "vendor/risc0-zkvm/Cargo.toml").read_bytes(),
                        "vendor/risc0-zkvm/src/lib.rs": vendor_src,
                    }
                    for rel, payload in entries.items():
                        ti = tarfile.TarInfo(f"bittensor_core-0.1.0/{rel}")
                        ti.size = len(payload)
                        tf.addfile(ti, io.BytesIO(payload))
                return buf.getvalue()

            ok_sdist = build_sdist(b"pub fn patched() -> u32 { 1 }\n")
            bad_sdist = build_sdist(b"pub fn patched() -> u32 { 2 }\n")
            orig_cwd = os.getcwd()
            os.chdir(root)
            try:
                self.assertTrue(check_py.source_matches(ok_sdist, "bittensor_core-0.1.0.tar.gz", sdk=False))
                self.assertFalse(check_py.source_matches(bad_sdist, "bittensor_core-0.1.0.tar.gz", sdk=False))
            finally:
                os.chdir(orig_cwd)

    def test_m6_cargo_lock_closure_signature_normalizes_short_vs_full_dep_refs(self) -> None:
        lock_full = release_archive.load_toml_text(
            'version = 4\n'
            '[[package]]\nname = "root"\nversion = "0.1.0"\ndependencies = ["blake2 0.10.6"]\n'
            '[[package]]\nname = "blake2"\nversion = "0.10.6"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n'
        )
        lock_short = release_archive.load_toml_text(
            'version = 4\n'
            '[[package]]\nname = "root"\nversion = "0.1.0"\ndependencies = ["blake2"]\n'
            '[[package]]\nname = "blake2"\nversion = "0.10.6"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n'
        )
        self.assertEqual(
            release_archive.cargo_lock_closure_signature(lock_full, ("root",)),
            release_archive.cargo_lock_closure_signature(lock_short, ("root",)),
        )

    def test_m8_source_matches_handles_missing_tool_table_and_rejects_published_dev0(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "sdk" / "python"
            (pkg / "bittensor").mkdir(parents=True)
            (pkg / "pyproject.toml").write_text(
                '[project]\nname = "bittensor"\nversion = "1.2.3.dev0"\n[tool.uv.sources]\nbittensor-core = { path = "../bittensor-core-py" }\n',
                encoding="utf-8",
            )
            (pkg / "bittensor/__init__.py").write_text("__version__ = '1.2.3'\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            subprocess.run(["git", "add", "."], cwd=root, check=True)

            def make_sdist(pyproject_bytes: bytes) -> bytes:
                buf = io.BytesIO()
                with tarfile.open(fileobj=buf, mode="w:gz") as tf:
                    for rel, data in (("pyproject.toml", pyproject_bytes), ("bittensor/__init__.py", b"__version__ = '1.2.3'\n")):
                        ti = tarfile.TarInfo(f"bittensor-1.2.3/{rel}")
                        ti.size = len(data)
                        tf.addfile(ti, io.BytesIO(data))
                return buf.getvalue()

            orig_cwd = os.getcwd()
            os.chdir(root)
            try:
                # Published sdist with empty [tool] removed matches local .dev0 + [tool.uv.sources]!
                self.assertTrue(
                    check_py.source_matches(
                        make_sdist(b'[project]\nname = "bittensor"\nversion = "1.2.3"\n'),
                        "bittensor-1.2.3.tar.gz",
                        sdk=True,
                    )
                )
                # Published sdist still declaring .dev0 MUST NOT match!
                self.assertFalse(
                    check_py.source_matches(
                        make_sdist(b'[project]\nname = "bittensor"\nversion = "1.2.3.dev0"\n'),
                        "bittensor-1.2.3.tar.gz",
                        sdk=True,
                    )
                )
                # Malformed/missing [project] returns False cleanly (never KeyError).
                self.assertFalse(
                    check_py.source_matches(
                        make_sdist(b"[other]\nx = 1\n"),
                        "bittensor-1.2.3.tar.gz",
                        sdk=True,
                    )
                )
            finally:
                os.chdir(orig_cwd)


class TestM1M9M10M15L1L6L15SecurityAndVerifiers(unittest.TestCase):
    """M-1, M-9, M-10, M-15, L-1, L-6, L-15 security and verifier hardening."""

    def test_m1_strict_url_and_scheme_validation(self) -> None:
        bad_urls = [
            "https://registry.npmjs.org/\n@bittensor:registry=https://evil.example",
            "https://registry.npmjs.org:badport",
            "https://user:pass@registry.npmjs.org",
            "https://registry.npmjs.org/subpath",
            "http://registry.npmjs.org",
            "file:///etc/passwd",
        ]
        for url in bad_urls:
            with self.assertRaises(ValueError, msg=f"validate_https_origin_url accepted {url!r}"):
                release_archive.validate_https_origin_url(url)
            with self.assertRaises(ValueError, msg=f"check-ts-release accepted {url!r}"):
                check_ts.validate_registry_url(url)
            res = subprocess.run(
                [
                    "node",
                    "-e",
                    f"const lib = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))}); lib.createIsolatedNpmContext({json.dumps(url)})",
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res.returncode, 0, f"createIsolatedNpmContext accepted {url!r}")
        with self.assertRaises(release_archive.ApiError):
            release_archive.fetch_bytes(f"file://{SCRIPTS_DIR / 'ts-targets.json'}")
        from urllib.error import URLError as _URLError
        with self.assertRaises(_URLError):
            release_archive._OPENER.open(f"file://{SCRIPTS_DIR / 'ts-targets.json'}")
        with self.assertRaises(ValueError):
            check_py.check_release(
                sdk_version="1.0.0",
                core_version="1.0.0",
                repository="RaoFoundation/subtensor",
                workflows=check_py.PUBLISHER_WORKFLOWS,
                environment="mainnet",
                base_url="http://pypi.org",
            )

    def test_m9_gh_policy_rejection_with_timeout_branch_name_not_misclassified_transient(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tb = Path(tmp) / "a.tgz"
            tb.write_bytes(b"x")
            fake = subprocess.CompletedProcess(
                ["gh"],
                1,
                stdout="",
                stderr="X Verification failed\nError: expected SourceRef to match refs/heads/main, got refs/heads/fix-timeout-503\n",
            )
            with mock.patch.object(check_ts.shutil, "which", return_value="/usr/bin/gh"), mock.patch.object(
                check_ts.subprocess, "run", return_value=fake
            ):
                res = check_ts.verify_bundle_with_gh(
                    tb, {}, repository="RaoFoundation/subtensor", expected_ref="refs/heads/main", expected_commits=None
                )
            self.assertIsNone(res)

    def test_m10_no_gh_version_when_cache_disabled_and_manifest_filename_checked(self) -> None:
        with mock.patch.object(check_ts, "_verifier_fingerprint") as fp_mock:
            with self.assertRaises(check_ts.IncompleteRelease):
                check_ts.check_release(
                    version="1.0.0",
                    get_json=lambda _u: None,
                    attestation_cache_dir=None,
                    attestation_cache_ttl=0,
                )
            fp_mock.assert_not_called()
        with tempfile.TemporaryDirectory() as tmp:
            bad = Path(tmp) / "other.json"
            bad.write_text("{}", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "Expected manifest.json path"):
                check_ts._load_verified_manifest(
                    bad,
                    version="1.0.0",
                    package_json=None,
                    only_package=None,
                    verified_manifest_sha256=None,
                    deadline=None,
                )

    def test_m15_resolve_min_pypi_core_version_rejects_invalid_floor_and_cli_exits_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(ValueError):
                release_archive.resolve_min_pypi_core_version("not-a-pep440-version!!!", Path(tmp))
            # CLI catches ApiError cleanly and exits 2 (not unhandled traceback).
            code = (
                f"import sys; sys.path.insert(0, {str(SCRIPTS_DIR)!r})\n"
                "import release_archive\n"
                "from unittest.mock import patch\n"
                f"with patch.object(release_archive, 'fetch_json', side_effect=release_archive.ApiError('boom')):\n"
                f"    sys.argv = ['release_archive.py', 'min-pypi-core', '0.1.0', {tmp!r}]\n"
                "    rc = release_archive.main()\n"
                "assert rc == 2, f'expected rc=2, got {rc}'\n"
            )
            subprocess.run([sys.executable, "-c", code], check=True)

    def test_l1_semver_batch_compare_returns_ints_and_unambiguous_cache_keys(self) -> None:
        out = subprocess.check_output(
            [
                "node",
                "-e",
                f"""const {{ semverBatch }} = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))});
console.log(JSON.stringify({{
  cmp: semverBatch([['compare','1.0.0','2.0.0'],['compare','2.0.0','2.0.0'],['compare','2.0.0','1.0.0']]),
  nul: semverBatch([['valid', '1.0.0'], ['valid', '1.0.0\\u0000x'], ['compare', '1.0.0', '2.0.0']]),
}}))""",
            ],
            text=True,
        )
        parsed = json.loads(out)
        self.assertEqual(parsed["cmp"], [-1, 0, 1])
        self.assertEqual(parsed["nul"], [True, False, -1])
        # Verify compare_semver matches real node-semver at float64 boundary (equal strings continue; distinct colliding strings return 0).
        self.assertEqual(check_ts.compare_semver("1.0.0-9007199254740992.1", "1.0.0-9007199254740992.2"), -1)
        self.assertEqual(check_ts.compare_semver("1.0.0-9007199254740992.1", "1.0.0-9007199254740993.2"), 0)

    def test_l6_and_l15_hardening_and_pyasn1_der_utf8(self) -> None:
        # L-6: nested rejected basename inside tar rejected.
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as tf:
            ti = tarfile.TarInfo("package/sub/.npmrc/file.txt")
            ti.size = 1
            tf.addfile(ti, io.BytesIO(b"x"))
        buf.seek(0)
        with tarfile.open(fileobj=buf, mode="r:gz") as tf:
            with self.assertRaises(ValueError):
                list(release_archive._iter_validated_tar(tf, "test.tar.gz", reject_basenames=frozenset({".npmrc"})))

        # L-6: bool/int equality rejected in verify-release-artifact.py.
        with self.assertRaises(verify_art.ValidationError):
            verify_art._require_equal(True, 1, "spec_version")

        # L-6: select-stable-dist.py refuses directory entry cleanly (SystemExit, not IsADirectoryError).
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            (dist / "sub_dir").mkdir()
            with self.assertRaises(SystemExit):
                select_dist.select_stable("1.0.0", "1.0.0", dist)

        # L-6: negative/NaN wait-interval-seconds rejected with rc=2.
        for bad_val in ("-1", "nan", "inf"):
            r = subprocess.run(
                [sys.executable, str(SCRIPTS_DIR / "check-ts-release.py"), "--version", "1.0.0", "--wait-interval-seconds", bad_val],
                capture_output=True,
            )
            self.assertEqual(r.returncode, 2)

        # L-15: pyasn1 canonical DER UTF8String decoder accepts valid DER and rejects non-canonical/wrong-tag.
        self.assertEqual(check_ts._decode_canonical_der_utf8(b"\x0c\x07mainnet"), "mainnet")
        for bad_der in (
            b"\x0c\x81\x07mainnet",  # non-canonical long-form length
            b"\x04\x07mainnet",  # OCTET STRING instead of UTF8String
            b"\x0c\x07mainnet\x00",  # trailing garbage
        ):
            with self.assertRaises(ValueError):
                check_ts._decode_canonical_der_utf8(bad_der)


class TestM5L2L7L8L20L21NodeAndRustParity(unittest.TestCase):
    """M-5, L-2, L-7, L-8, L-20, L-21 Node scripts & Rust parity lexer."""

    def test_m5_l20_l21_native_loader_requires_exports_uses_detect_libc_and_shared_digest(self) -> None:
        script = f"""
const assert = require('node:assert/strict')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const lib = require({json.dumps(str(SCRIPTS_DIR / 'ts-dist-lib.cjs'))})

// M-5: 0 named exports or missing bindingVersion MUST be rejected!
assert.throws(() => lib.renderPublishedNativeLoader('1.0.0', lib.EXPECTED_TARGETS, []), /at least one named native export/)
assert.throws(() => lib.renderPublishedNativeLoader('1.0.0', lib.EXPECTED_TARGETS, ['otherFn']), /bindingVersion/)

const rendered = lib.renderPublishedNativeLoader('1.0.0', lib.EXPECTED_TARGETS, ['bindingVersion', 'coreVersion'])
// L-21: uses detect-libc, NO /usr/bin/ldd!
assert.ok(rendered.includes("require('detect-libc')"))
assert.ok(!rendered.includes('/usr/bin/ldd'))

// M-5: hardenNativeLoader validates fromVersion even when fromVersion === toVersion!
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'r17-m5-'))
try {{
  const badLoader = path.join(tmp, 'native.cjs')
  fs.writeFileSync(badLoader, 'module.exports.bindingVersion = nativeBinding.bindingVersion\\n')
  assert.throws(() => lib.hardenNativeLoader(badLoader, '1.0.0', '1.0.0'), /missing expected version checks/)
  // L-6: writeManifest rejects duplicate filenames.
  assert.throws(() => lib.writeManifest(tmp, {{
    version: '1.0.0',
    packages: [
      {{ name: 'a', filename: 'dup.tgz', bytes: 1, sha256: '0'.repeat(64) }},
      {{ name: 'b', filename: 'dup.tgz', bytes: 1, sha256: '0'.repeat(64) }},
    ],
  }}), /Duplicate package filename/)
  // L-20: digestFile matches Python sha256_file.
  const f = path.join(tmp, 'data.bin')
  fs.writeFileSync(f, 'hello-round17')
  assert.equal(lib.sha256File(f), {json.dumps(hashlib.sha256(b'hello-round17').hexdigest())})
}} finally {{
  fs.rmSync(tmp, {{ recursive: true, force: true }})
}}
"""
        subprocess.run(["node", "-e", script], check=True)

        pkg = json.loads((REPO_ROOT / "sdk/bittensor-ts/package.json").read_text(encoding="utf-8"))
        lock = json.loads((REPO_ROOT / "sdk/bittensor-ts/package-lock.json").read_text(encoding="utf-8"))
        self.assertEqual(pkg["dependencies"]["detect-libc"], "2.0.4")
        self.assertEqual(lock["packages"][""]["dependencies"]["detect-libc"], "2.0.4")
        self.assertEqual(lock["packages"]["node_modules/detect-libc"]["version"], "2.0.4")

    def test_l2_rust_lexer_handles_escaped_chars_cfg_test_items_and_multiline_braces(self) -> None:
        script = f"""
const assert = require('node:assert/strict')
const parity = require({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/scripts/check-native-parity.cjs'))})

const src = [
  "fn keep_chars<'a>(x: &'a str) -> [char; 5] {{",
  "  let _q = '\\\\'';",
  "  let _b = '\\\\\\\\';",
  "  let _x = '\\\\x7f';",
  "  let _u = '\\\\u{{10FFFF}}';",
  "  let _bb = b'\\\\'';",
  "  ['{{', '}}', _q, _b, _u]",
  "}}",
  "#[napi] #[allow(dead_code)] pub fn inline_exported() -> u32 {{ 1 }}",
  "#[cfg(test)] pub mod pub_tests {{ #[napi] pub fn leaked_pub_mod() {{}} }}",
  "#[cfg(test)] pub(crate) mod crate_tests",
  "{{ #[napi] pub fn leaked_next_line_mod() {{}} }}",
  "#[cfg(test)] #[allow(dead_code)] pub fn standalone_test_fn()",
  "{{ #[napi] pub fn leaked_standalone_fn() {{}} }}",
  "#[cfg(test)] use foo::bar;",
  "#[napi]",
  "pub struct MyBox;",
  "#[napi]",
  "impl MyBox",
  "{{",
  "  #[napi]",
  "  pub fn next_line_method(&self) -> u32 {{ 7 }}",
  "}}",
].join('\\n')

const surface = {{ values: new Set(), classes: new Map() }}
parity.parseRustBindingSource(src, 'napi', surface)
assert.ok(surface.values.has('inlineExported'), 'inline #[napi] pub fn must be parsed')
assert.ok(surface.values.has('MyBox'), 'struct MyBox must be parsed')
assert.ok(surface.classes.get('MyBox')?.instance.has('nextLineMethod'), 'brace-on-next-line impl method must be parsed')
for (const leaked of ['leakedPubMod', 'leakedNextLineMod', 'leakedStandaloneFn', 'standaloneTestFn']) {{
  assert.ok(!surface.values.has(leaked), `cfg(test) symbol leaked: ${{leaked}}`)
}}
"""
        subprocess.run(["node", "-e", script], check=True)

    def test_l7_browser_smoke_lib_rejects_bad_url_and_symlink_escape_and_stop_chrome(self) -> None:
        script = f"""
const assert = require('node:assert/strict')
const fs = require('node:fs')
const http = require('node:http')
const os = require('node:os')
const path = require('node:path')
const lib = require({json.dumps(str(REPO_ROOT / 'sdk/bittensor-ts/scripts/browser-smoke-lib.cjs'))})

const rawGet = (port, rawPath) => new Promise((resolve, reject) => {{
  const req = http.request({{ host: '127.0.0.1', port, path: rawPath, method: 'GET' }}, (res) => {{
    res.resume()
    res.on('end', () => resolve(res.statusCode))
  }})
  req.on('error', reject)
  req.end()
}})

;(async () => {{
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'r17-l7-'))
  const pubDir = path.join(tmp, 'pub')
  fs.mkdirSync(pubDir)
  const secret = path.join(tmp, 'secret.txt')
  fs.writeFileSync(secret, 'TOP_SECRET')
  fs.symlinkSync(secret, path.join(pubDir, 'escape.txt'))
  fs.writeFileSync(path.join(pubDir, 'ok.txt'), 'ok')
  const {{ server, url }} = await lib.serveStatic(pubDir)
  const port = new URL(url).port
  try {{
    assert.equal(await rawGet(port, '/ok.txt'), 200)
    assert.equal(await rawGet(port, '/%ZZ'), 400)
    assert.equal(await rawGet(port, '/ok%00.txt'), 400)
    assert.equal(await rawGet(port, '/escape.txt'), 404)
  }} finally {{
    await new Promise((r) => server.close(r))
    fs.rmSync(tmp, {{ recursive: true, force: true }})
  }}
  // stopChrome resolves immediately when signalCode is set or kill throws ESRCH.
  await lib.stopChrome({{ exitCode: null, signalCode: 'SIGTERM', kill() {{ throw new Error('should not kill') }} }})
  await lib.stopChrome({{
    exitCode: null, signalCode: null,
    once() {{}}, off() {{}},
    kill() {{ const e = new Error('ESRCH'); e.code = 'ESRCH'; throw e }},
  }})
}})().catch((e) => {{ console.error(e); process.exit(1) }})
"""
        subprocess.run(["node", "-e", script], check=True)


class TestM12M13M14L12L22ShellAndAdjacent(unittest.TestCase):
    """M-12, M-13, M-14, L-8, L-12, L-22 shell & adjacent script hardening."""

    def test_m12_select_ts_dist_artifact_invalid_aid_and_expired_not_masking_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "package.json"
            pkg.write_text('{"name":"@bittensor/sdk","version":"0.1.0"}\n', encoding="utf-8")
            mock_bin = root / "bin"
            mock_bin.mkdir()
            py3_wrap = mock_bin / "python3"
            py3_wrap.write_text(f"#!/bin/sh\nexec {json.dumps(sys.executable)} \"$@\"\n", encoding="utf-8")
            py3_wrap.chmod(0o755)
            env = dict(
                os.environ,
                PATH=f"{mock_bin}:{os.environ.get('PATH', '')}",
                GITHUB_REPOSITORY="RaoFoundation/subtensor",
                TS_ARTIFACT_IDS="../bad",
                TS_VERSION="0.1.0",
                RELEASE_SHA="a" * 40,
                PACKAGE_JSON=str(pkg),
            )
            res_bad = subprocess.run(
                ["bash", str(SCRIPTS_DIR / "select-ts-dist-artifact.sh")],
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(res_bad.returncode, 2)
            self.assertIn("Invalid candidate artifact ID", res_bad.stderr)

            # All candidates expired -> deterministic exit 1 (not exit 2).
            gh = mock_bin / "gh"
            gh.write_text(
                '#!/usr/bin/env bash\necho \'{"id":444,"expired":true,"size_in_bytes":100}\'\n',
                encoding="utf-8",
            )
            gh.chmod(0o755)
            res_exp = subprocess.run(
                ["bash", str(SCRIPTS_DIR / "select-ts-dist-artifact.sh")],
                env=dict(env, TS_ARTIFACT_IDS="444"),
                capture_output=True,
                text=True,
            )
            self.assertEqual(res_exp.returncode, 1)
            self.assertIn("expired", res_exp.stderr.lower())

    def test_m13_and_l22_await_mainnet_enactment_fails_fast_on_annotated_tag(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            wasm = root / "subtensor.wasm"
            wasm.write_bytes(b"wasm-r17")
            code_hash = "0x" + hashlib.blake2b(b"wasm-r17", digest_size=32).hexdigest()
            probe = root / "probe.sh"
            probe.write_text(
                f"#!/usr/bin/env bash\nprintf 'finalized_head=0x{'1'*64}\\nspec_version=601\\ncode_hash={code_hash}\\n'\n",
                encoding="utf-8",
            )
            probe.chmod(0o755)
            mock_bin = root / "bin"
            mock_bin.mkdir()
            calls_log = root / "gh.calls"
            gh = mock_bin / "gh"
            gh.write_text(
                f"#!/usr/bin/env bash\necho \"$*\" >> {json.dumps(str(calls_log))}\n"
                'case "$*" in *git/ref/tags/v601*) echo \'{"object":{"type":"tag","sha":"' + "c" * 40 + '"}}\' ;; *) echo "{}" ;; esac\n',
                encoding="utf-8",
            )
            gh.chmod(0o755)
            t0 = time.monotonic()
            res = subprocess.run(
                ["bash", str(SCRIPTS_DIR / "await-mainnet-enactment.sh")],
                env=dict(
                    os.environ,
                    PATH=f"{mock_bin}:{os.environ.get('PATH', '')}",
                    SPEC="601",
                    WASM=str(wasm),
                    RELEASE_SHA="a" * 40,
                    MAINNET_HTTP="https://mainnet.example",
                    GITHUB_REPOSITORY="RaoFoundation/subtensor",
                    GITHUB_RUN_ID="123",
                    GITHUB_OUTPUT=str(root / "out.txt"),
                    GH_TOKEN="tok",
                    WAIT_MINUTES="5",
                    POLL_SECONDS="60",
                    RUNTIME_PROBE=str(probe),
                ),
                capture_output=True,
                text=True,
            )
            elapsed = time.monotonic() - t0
            self.assertEqual(res.returncode, 1)
            self.assertLess(elapsed, 10.0, "annotated-tag rc=11 must fail fast without retrying until WAIT_MINUTES")
            self.assertEqual(len(calls_log.read_text(encoding="utf-8").splitlines()), 1)

    def test_m14_gh_download_bounded_preserves_caller_errexit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            mock_bin = root / "bin"
            mock_bin.mkdir()
            gh = mock_bin / "gh"
            gh.write_text("#!/usr/bin/env bash\necho 'HTTP 502 bad gateway' >&2\nexit 1\n", encoding="utf-8")
            gh.chmod(0o755)
            out = subprocess.check_output(
                [
                    "bash",
                    "-c",
                    f'set +e; source {json.dumps(str(SCRIPTS_DIR / "gh-api-retry.sh"))}; '
                    f'GH_API_RETRY_ATTEMPTS=1 GH_API_RETRY_DELAY=0 gh_download_bounded repos/a/b/zip {json.dumps(str(root / "x.zip"))} 1024 2>/dev/null; '
                    'rc=$?; [[ "$-" == *e* ]] && echo "ERREXT_ON:$rc" || echo "ERREXT_OFF:$rc"',
                ],
                env=dict(os.environ, PATH=f"{mock_bin}:{os.environ.get('PATH', '')}"),
                text=True,
            ).strip()
            self.assertTrue(out.startswith("ERREXT_OFF:"), f"gh_download_bounded mutated caller errexit: {out}")

    def test_l8_release_train_enactment_state_validates_commit_sha(self) -> None:
        res = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "release-train-enactment-state.sh"), "not-a-sha"],
            env=dict(os.environ, GITHUB_REPOSITORY="RaoFoundation/subtensor"),
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 2)

    def test_l12_relabel_core_dist_rejects_bad_versions_and_sdist_traversal(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            src, dst = Path(tmp) / "src", Path(tmp) / "dst"
            src.mkdir()
            # Invalid old version rejected cleanly.
            r1 = subprocess.run(
                [sys.executable, str(SCRIPTS_DIR / "relabel-core-dist.py"), "../bad", "0.1.0rc1", str(src), str(dst)],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r1.returncode, 0)
            # Traversal member in sdist rejected via release_archive._iter_validated_tar.
            sdist = src / "bittensor_core-0.1.0.tar.gz"
            with tarfile.open(sdist, "w:gz") as tf:
                ti = tarfile.TarInfo("../escape.txt")
                ti.size = 1
                tf.addfile(ti, io.BytesIO(b"x"))
            whl = src / "bittensor_core-0.1.0-cp310-abi3-manylinux_2_17_x86_64.whl"
            with zipfile.ZipFile(whl, "w") as zf:
                zf.writestr("bittensor_core-0.1.0.dist-info/METADATA", "Version: 0.1.0\n")
            r2 = subprocess.run(
                [sys.executable, str(SCRIPTS_DIR / "relabel-core-dist.py"), "0.1.0", "0.1.0rc1", str(src), str(dst)],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r2.returncode, 0)
            self.assertNotIn("ImportError", r2.stderr)

            # Positive relabeling succeeds end-to-end with valid wheel + sdist!
            src2, dst2 = Path(tmp) / "src2", Path(tmp) / "dst2"
            src2.mkdir()
            sdist2 = src2 / "bittensor_core-0.1.0.tar.gz"
            with tarfile.open(sdist2, "w:gz") as tf:
                for rel, body in (
                    ("bittensor_core-0.1.0/PKG-INFO", b"Name: bittensor-core\nVersion: 0.1.0\n"),
                    ("bittensor_core-0.1.0/pyproject.toml", b'[project]\nname = "bittensor-core"\nversion = "0.1.0"\n'),
                ):
                    ti = tarfile.TarInfo(rel)
                    ti.size = len(body)
                    tf.addfile(ti, io.BytesIO(body))
            whl2 = src2 / "bittensor_core-0.1.0-cp310-abi3-manylinux_2_17_x86_64.whl"
            meta_bytes = b"Metadata-Version: 2.1\nName: bittensor-core\nVersion: 0.1.0\n"
            rec_hash = "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(meta_bytes).digest()).rstrip(b"=").decode()
            record_txt = (
                f"bittensor_core-0.1.0.dist-info/METADATA,{rec_hash},{len(meta_bytes)}\n"
                "bittensor_core-0.1.0.dist-info/RECORD,,\n"
            )
            with zipfile.ZipFile(whl2, "w") as zf:
                zf.writestr("bittensor_core-0.1.0.dist-info/METADATA", meta_bytes)
                zf.writestr("bittensor_core-0.1.0.dist-info/RECORD", record_txt)
            subprocess.run(
                [sys.executable, str(SCRIPTS_DIR / "relabel-core-dist.py"), "0.1.0", "0.1.0rc1", str(src2), str(dst2)],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertTrue((dst2 / "bittensor_core-0.1.0rc1.tar.gz").is_file())
            self.assertTrue((dst2 / "bittensor_core-0.1.0rc1-cp310-abi3-manylinux_2_17_x86_64.whl").is_file())


class TestL14RealGhAttestationVerifyE2E(unittest.TestCase):
    """L-14: positive + negative cryptographic E2E interop test with real `gh attestation verify`."""

    def test_real_gh_attestation_verify_json_interoperates_with_check_ts_release(self) -> None:
        if not shutil.which("gh"):
            self.skipTest("gh CLI not installed")
        from cryptography import x509
        from cryptography.hazmat.primitives import hashes, serialization
        from cryptography.hazmat.primitives.asymmetric import ec
        from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID, ObjectIdentifier
        from pyasn1.codec.der import encoder as der_encoder
        from pyasn1.type import char

        def der_utf8(s: str) -> bytes:
            return der_encoder.encode(char.UTF8String(s))

        now = datetime.datetime.now(datetime.timezone.utc)
        ca_key = ec.generate_private_key(ec.SECP256R1())
        ca_name = x509.Name([
            x509.NameAttribute(NameOID.ORGANIZATION_NAME, "test-fulcio.example"),
            x509.NameAttribute(NameOID.COMMON_NAME, "Test Fulcio CA"),
        ])
        ca_cert = (
            x509.CertificateBuilder()
            .subject_name(ca_name)
            .issuer_name(ca_name)
            .public_key(ca_key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - datetime.timedelta(hours=1))
            .not_valid_after(now + datetime.timedelta(hours=24))
            .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
            .add_extension(
                x509.KeyUsage(
                    digital_signature=True, content_commitment=False, key_encipherment=False,
                    data_encipherment=False, key_agreement=False, key_cert_sign=True,
                    crl_sign=True, encipher_only=False, decipher_only=False,
                ),
                critical=True,
            )
            .sign(ca_key, hashes.SHA256())
        )

        leaf_key = ec.generate_private_key(ec.SECP256R1())
        commit = "d" * 40
        san_uri = "https://github.com/RaoFoundation/subtensor/.github/workflows/release-train.yml@refs/heads/main"
        leaf_builder = (
            x509.CertificateBuilder()
            .subject_name(x509.Name([]))
            .issuer_name(ca_name)
            .public_key(leaf_key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - datetime.timedelta(minutes=5))
            .not_valid_after(now + datetime.timedelta(minutes=10))
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
            .add_extension(
                x509.KeyUsage(
                    digital_signature=True, content_commitment=False, key_encipherment=False,
                    data_encipherment=False, key_agreement=False, key_cert_sign=False,
                    crl_sign=False, encipher_only=False, decipher_only=False,
                ),
                critical=True,
            )
            .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.CODE_SIGNING]), critical=False)
            .add_extension(x509.SubjectAlternativeName([x509.UniformResourceIdentifier(san_uri)]), critical=True)
        )
        # Fulcio legacy v1 OID 1.3.6.1.4.1.57264.1.5 (raw UTF-8 githubWorkflowRepository) + v2 DER UTF8Strings .1.8..1.24.
        leaf_builder = leaf_builder.add_extension(
            x509.UnrecognizedExtension(ObjectIdentifier("1.3.6.1.4.1.57264.1.5"), b"RaoFoundation/subtensor"),
            critical=False,
        )
        for oid, val in {
            "1.3.6.1.4.1.57264.1.8": "https://token.actions.githubusercontent.com",
            "1.3.6.1.4.1.57264.1.9": san_uri,
            "1.3.6.1.4.1.57264.1.10": commit,
            "1.3.6.1.4.1.57264.1.11": "github-hosted",
            "1.3.6.1.4.1.57264.1.12": "https://github.com/RaoFoundation/subtensor",
            "1.3.6.1.4.1.57264.1.13": commit,
            "1.3.6.1.4.1.57264.1.14": "refs/heads/main",
            "1.3.6.1.4.1.57264.1.15": "123456789",
            "1.3.6.1.4.1.57264.1.16": "https://github.com/RaoFoundation",
            "1.3.6.1.4.1.57264.1.17": "987654321",
            "1.3.6.1.4.1.57264.1.18": san_uri,
            "1.3.6.1.4.1.57264.1.19": commit,
            "1.3.6.1.4.1.57264.1.20": "push",
            "1.3.6.1.4.1.57264.1.21": "https://github.com/RaoFoundation/subtensor/actions/runs/42/attempts/1",
            "1.3.6.1.4.1.57264.1.22": "public",
            "1.3.6.1.4.1.57264.1.23": "mainnet",
            "1.3.6.1.4.1.57264.1.24": "repo:RaoFoundation/subtensor:environment:mainnet",
        }.items():
            leaf_builder = leaf_builder.add_extension(
                x509.UnrecognizedExtension(ObjectIdentifier(oid), der_utf8(val)), critical=False
            )
        leaf_cert = leaf_builder.sign(ca_key, hashes.SHA256())

        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            tarball = tdir / "pkg.tgz"
            tarball.write_bytes(b"real-gh-verify-round17-e2e")
            digest_hex = hashlib.sha512(tarball.read_bytes()).hexdigest()
            purl = "pkg:npm/%40bittensor/sdk@2.4.7"
            statement = {
                "_type": "https://in-toto.io/Statement/v1",
                "subject": [{"name": purl, "digest": {"sha512": digest_hex}}],
                "predicateType": "https://slsa.dev/provenance/v1",
                "predicate": {
                    "buildDefinition": {
                        "buildType": "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1",
                        "externalParameters": {},
                    },
                    "runDetails": {"builder": {"id": "https://github.com/actions/runner/github-hosted"}},
                },
            }
            payload_bytes = json.dumps(statement, separators=(",", ":")).encode("utf-8")
            payload_type = "application/vnd.in-toto+json"
            pae = f"DSSEv1 {len(payload_type)} {payload_type} {len(payload_bytes)} ".encode("utf-8") + payload_bytes
            sig = leaf_key.sign(pae, ec.ECDSA(hashes.SHA256()))

            tlog_key = ec.generate_private_key(ec.SECP256R1())
            tlog_pub_der = tlog_key.public_key().public_bytes(
                serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo
            )
            log_id = hashlib.sha256(tlog_pub_der).digest()
            leaf_pem_b64 = base64.b64encode(leaf_cert.public_bytes(serialization.Encoding.PEM)).decode("ascii")
            dsse_body = json.dumps(
                {
                    "apiVersion": "0.0.1",
                    "kind": "dsse",
                    "spec": {
                        "envelopeHash": {"algorithm": "sha256", "value": hashlib.sha256(b"env").hexdigest()},
                        "payloadHash": {"algorithm": "sha256", "value": hashlib.sha256(payload_bytes).hexdigest()},
                        "signatures": [{"signature": base64.b64encode(sig).decode("ascii"), "verifier": leaf_pem_b64}],
                    },
                },
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
            leaf_hash = hashlib.sha256(b"\x00" + dsse_body).digest()
            ckpt_note = f"rekor.example - 1\n1\n{base64.b64encode(leaf_hash).decode('ascii')}\n"
            ckpt_sig = tlog_key.sign(ckpt_note.encode("utf-8"), ec.ECDSA(hashes.SHA256()))
            checkpoint_env = f"{ckpt_note}\n\u2014 rekor.example {base64.b64encode(log_id[:4] + ckpt_sig).decode('ascii')}\n"
            integrated_time = int(now.timestamp())
            set_payload = json.dumps(
                {
                    "body": base64.b64encode(dsse_body).decode("ascii"),
                    "integratedTime": integrated_time,
                    "logID": log_id.hex(),
                    "logIndex": 0,
                },
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
            set_sig = tlog_key.sign(set_payload, ec.ECDSA(hashes.SHA256()))

            bundle = {
                "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
                "verificationMaterial": {
                    "certificate": {
                        "rawBytes": base64.b64encode(leaf_cert.public_bytes(serialization.Encoding.DER)).decode("ascii")
                    },
                    "tlogEntries": [{
                        "logIndex": "0",
                        "logId": {"keyId": base64.b64encode(log_id).decode("ascii")},
                        "kindVersion": {"kind": "dsse", "version": "0.0.1"},
                        "integratedTime": str(integrated_time),
                        "inclusionPromise": {"signedEntryTimestamp": base64.b64encode(set_sig).decode("ascii")},
                        "inclusionProof": {
                            "logIndex": "0",
                            "rootHash": base64.b64encode(leaf_hash).decode("ascii"),
                            "treeSize": "1",
                            "hashes": [],
                            "checkpoint": {"envelope": checkpoint_env},
                        },
                        "canonicalizedBody": base64.b64encode(dsse_body).decode("ascii"),
                    }],
                },
                "dsseEnvelope": {
                    "payloadType": payload_type,
                    "payload": base64.b64encode(payload_bytes).decode("ascii"),
                    "signatures": [{"sig": base64.b64encode(sig).decode("ascii")}],
                },
            }
            trusted_root = {
                "mediaType": "application/vnd.dev.sigstore.trustedroot+json;version=0.1",
                "tlogs": [{
                    "baseUrl": "https://rekor.example",
                    "hashAlgorithm": "SHA2_256",
                    "publicKey": {
                        "rawBytes": base64.b64encode(tlog_pub_der).decode("ascii"),
                        "keyDetails": "PKIX_ECDSA_P256_SHA_256",
                        "validFor": {"start": (now - datetime.timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ")},
                    },
                    "logId": {"keyId": base64.b64encode(log_id).decode("ascii")},
                }],
                "certificateAuthorities": [{
                    "subject": {"organization": "test-fulcio.example", "commonName": "Test Fulcio CA"},
                    "uri": "https://fulcio.example",
                    "certChain": {
                        "certificates": [{
                            "rawBytes": base64.b64encode(ca_cert.public_bytes(serialization.Encoding.DER)).decode("ascii")
                        }]
                    },
                    "validFor": {"start": (now - datetime.timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ")},
                }],
            }
            bundle_path = tdir / "bundle.json"
            root_path = tdir / "trusted_root.jsonl"
            bundle_path.write_text(json.dumps(bundle), encoding="utf-8")
            root_path.write_text(json.dumps(trusted_root) + "\n", encoding="utf-8")

            res = subprocess.run(
                [
                    "gh", "attestation", "verify", str(tarball),
                    "--bundle", str(bundle_path),
                    "--custom-trusted-root", str(root_path),
                    "--format", "json",
                    "--digest-alg", "sha512",
                    "--repo", "RaoFoundation/subtensor",
                    "--deny-self-hosted-runners",
                    "--source-ref", "refs/heads/main",
                    "--source-digest", commit,
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, f"real gh attestation verify failed: {res.stderr}")
            parsed = json.loads(res.stdout)

            # Positive match via real gh JSON output + full `_matching_slsa_provenance` (which also enforces Fulcio .1.23/.1.24 env!).
            pol = check_ts.Policy(
                base="https://registry.npmjs.org",
                repository="RaoFoundation/subtensor",
                repository_id="123456789",
                workflows=check_ts.STABLE_PUBLISHER_WORKFLOWS,
                environment="mainnet",
                expected_ref="refs/heads/main",
                expected_commits=(commit,),
                platform_packages=check_ts.PLATFORM_PACKAGES,
            )
            self.assertTrue(check_ts._gh_result_matches(parsed, pol, expected_purl=purl, sha512_hex=digest_hex))
            cert_b64 = parsed[0]["attestation"]["bundle"]["verificationMaterial"]["certificate"]["rawBytes"]
            self.assertEqual(
                check_ts.extract_fulcio_env_extensions(cert_b64),
                ("mainnet", "repo:RaoFoundation/subtensor:environment:mainnet"),
            )
            att_doc = {"attestations": [{"predicateType": check_ts.SLSA_PREDICATE, "bundle": bundle}]}
            self.assertTrue(
                check_ts._matching_slsa_provenance(
                    att_doc,
                    pol,
                    package="@bittensor/sdk",
                    version="2.4.7",
                    sha512_hex=digest_hex,
                    tarball_url="https://registry.npmjs.org/@bittensor/sdk/-/sdk-2.4.7.tgz",
                    tarball_path=tarball,
                    deadline=None,
                    get_bytes=lambda _u, **_kw: tarball.read_bytes(),
                    verify_bundle=lambda _tb, _b, **_kw: parsed,
                )
            )

            # Negative rejections on environment (enforced via Fulcio .1.23/.1.24 in _matching_slsa_provenance),
            # repository ID, PURL, and digest.
            self.assertFalse(
                check_ts._matching_slsa_provenance(
                    att_doc,
                    pol._replace(environment="testnet"),
                    package="@bittensor/sdk",
                    version="2.4.7",
                    sha512_hex=digest_hex,
                    tarball_url="https://registry.npmjs.org/@bittensor/sdk/-/sdk-2.4.7.tgz",
                    tarball_path=tarball,
                    deadline=None,
                    get_bytes=lambda _u, **_kw: tarball.read_bytes(),
                    verify_bundle=lambda _tb, _b, **_kw: parsed,
                )
            )
            self.assertFalse(
                check_ts._gh_result_matches(
                    parsed,
                    pol._replace(repository_id="999999999"),
                    expected_purl=purl,
                    sha512_hex=digest_hex,
                )
            )
            self.assertFalse(check_ts._gh_result_matches(parsed, pol, expected_purl="pkg:npm/%40bittensor/other@2.4.7", sha512_hex=digest_hex))
            self.assertFalse(check_ts._gh_result_matches(parsed, pol, expected_purl=purl, sha512_hex="0" * 128))


if __name__ == "__main__":
    unittest.main()
