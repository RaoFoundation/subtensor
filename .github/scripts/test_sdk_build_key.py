#!/usr/bin/env python3
"""Unit tests for .github/scripts/sdk-build-key.py."""

from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = Path(__file__).with_name("sdk-build-key.py")


def run_git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", *args],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def write_file(repo: Path, rel: str, content: str) -> None:
    target = repo / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(textwrap.dedent(content).lstrip("\n"), encoding="utf-8")


def init_fixture_repo(root: Path) -> Path:
    """Create a minimal tracked workspace exercising wheel key computation."""
    run_git(root, "init", "-q")
    run_git(root, "config", "user.email", "test@example.com")
    run_git(root, "config", "user.name", "Test User")

    (root / ".github/scripts").mkdir(parents=True, exist_ok=True)
    shutil.copy2(SCRIPT, root / ".github/scripts/sdk-build-key.py")
    write_file(root, "rust-toolchain.toml", '[toolchain]\nchannel = "1.85.0"\n')
    write_file(root, ".github/workflows/bittensor-core-wheel.yml", "name: wheel\n")
    write_file(root, ".github/scripts/install-tool.sh", "#!/usr/bin/env bash\n")
    write_file(root, ".github/scripts/deploy/sdk-build-requirements.txt", "maturin==1.0\n")
    write_file(root, "sdk/bittensor-core-py/pyproject.toml", "[project]\nname='bittensor-core'\n")

    write_file(
        root,
        "Cargo.toml",
        """
        [workspace]
        members = [
            "sdk/bittensor-core-py",
            "sdk/bittensor-core",
            "crates/build-helper",
            "crates/renamed-real",
            "crates/target-dep",
            "crates/both-dep",
            "crates/dev-only",
            "crates/target-dev-only",
            "crates/unrelated",
        ]
        resolver = "2"

        [workspace.dependencies]
        renamed-alias = { package = "renamed-real", path = "crates/renamed-real" }
        dev-only = { path = "crates/dev-only" }
        """,
    )
    write_file(
        root,
        "sdk/bittensor-core-py/Cargo.toml",
        """
        [package]
        name = "bittensor-core-py"
        version = "0.1.0"
        edition = "2021"

        [dependencies]
        bittensor-core = { path = "../bittensor-core" }
        """,
    )
    write_file(root, "sdk/bittensor-core-py/src/lib.rs", "pub fn py() {}\n")

    write_file(
        root,
        "sdk/bittensor-core/Cargo.toml",
        """
        [package]
        name = "bittensor-core"
        version = "0.1.0"
        edition = "2021"

        [dependencies]
        renamed-alias.workspace = true
        both-dep = { path = "../../crates/both-dep" }
        reg-dep = "1.0.0"

        [build-dependencies]
        build-helper = { path = "../../crates/build-helper" }

        [target.'cfg(target_os = "linux")'.dependencies]
        target-dep = { path = "../../crates/target-dep" }

        [dev-dependencies]
        dev-only.workspace = true
        both-dep = { path = "../../crates/both-dep" }
        dev-reg = "0.5.0"

        [target.'cfg(unix)'.dev-dependencies]
        target-dev-only = { path = "../../crates/target-dev-only" }
        """,
    )
    write_file(root, "sdk/bittensor-core/src/lib.rs", "pub fn core() {}\n")
    write_file(root, "sdk/bittensor-core/tests/unit.rs", "#[test] fn t() {}\n")

    for crate in (
        "build-helper",
        "renamed-real",
        "target-dep",
        "both-dep",
        "dev-only",
        "target-dev-only",
        "unrelated",
    ):
        write_file(
            root,
            f"crates/{crate}/Cargo.toml",
            f"""
            [package]
            name = "{crate}"
            version = "0.1.0"
            edition = "2021"
            """,
        )
        write_file(root, f"crates/{crate}/src/lib.rs", f"pub const NAME: &str = {crate!r};\n")

    write_file(
        root,
        "Cargo.lock",
        """
        version = 4

        [[package]]
        name = "bittensor-core-py"
        version = "0.1.0"
        dependencies = [
            "bittensor-core",
        ]

        [[package]]
        name = "bittensor-core"
        version = "0.1.0"
        dependencies = [
            "both-dep",
            "build-helper",
            "dev-only",
            "dev-reg",
            "reg-dep",
            "renamed-real",
            "target-dep",
            "target-dev-only",
        ]

        [[package]]
        name = "build-helper"
        version = "0.1.0"

        [[package]]
        name = "renamed-real"
        version = "0.1.0"

        [[package]]
        name = "target-dep"
        version = "0.1.0"

        [[package]]
        name = "both-dep"
        version = "0.1.0"

        [[package]]
        name = "dev-only"
        version = "0.1.0"

        [[package]]
        name = "target-dev-only"
        version = "0.1.0"

        [[package]]
        name = "unrelated"
        version = "0.1.0"
        dependencies = [
            "unrelated-reg",
        ]

        [[package]]
        name = "reg-dep"
        version = "1.0.0"
        source = "registry+https://github.com/rust-lang/crates.io-index"
        checksum = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        dependencies = [
            "reg-transitive",
        ]

        [[package]]
        name = "reg-transitive"
        version = "2.0.0"
        source = "registry+https://github.com/rust-lang/crates.io-index"
        checksum = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

        [[package]]
        name = "dev-reg"
        version = "0.5.0"
        source = "registry+https://github.com/rust-lang/crates.io-index"
        checksum = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"

        [[package]]
        name = "unrelated-reg"
        version = "3.0.0"
        source = "registry+https://github.com/rust-lang/crates.io-index"
        checksum = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
        """,
    )

    run_git(root, "add", "-A")
    run_git(root, "commit", "-q", "-m", "initial")
    return root


def run_key(repo: Path, build: str = "wheel", list_inputs: bool = False) -> subprocess.CompletedProcess[str]:
    cmd = [sys.executable, str(repo / ".github/scripts/sdk-build-key.py"), build]
    if list_inputs:
        cmd.append("--list")
    return subprocess.run(cmd, cwd=repo, capture_output=True, text=True)


class SdkBuildKeyTests(unittest.TestCase):
    def test_repo_closures_exclude_dev_only_crates_and_raw_lockfile(self) -> None:
        for build, expected_prefix in (
            ("wheel", "bittensor-core-wheel-v1-"),
            ("ts-package", "bittensor-ts-package-v1-"),
            ("ts-wasm", "bittensor-ts-wasm-v2-"),
        ):
            proc = run_key(REPO_ROOT, build, list_inputs=True)
            self.assertEqual(proc.returncode, 0, msg=proc.stderr)
            self.assertTrue(proc.stdout.strip().startswith(expected_prefix), proc.stdout)
            listed = {line.strip() for line in proc.stderr.splitlines()[1:]}
            # Dev-only dependencies of bittensor-core must not enter the closure.
            self.assertNotIn("pallets/pq-keys", listed)
            self.assertNotIn("common", listed)
            self.assertNotIn("Cargo.lock", listed)
            # Real transitive path dependencies must remain in the closure.
            for required in (
                "sdk/bittensor-core",
                "primitives/hashed",
                "support/macros",
                "tools/pq-migration-prover/seed-statement",
                "vendor/fips204",
                "vendor/fips205",
                "vendor/risc0-zkvm",
                "vendor/w3f-bls",
                "vendor/polkadot-sdk/substrate/primitives/core",
            ):
                self.assertIn(required, listed, msg=f"{required} missing from {build}")

    def test_dev_deps_and_unrelated_lock_entries_do_not_invalidate(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = init_fixture_repo(Path(tmp))
            baseline = run_key(repo)
            self.assertEqual(baseline.returncode, 0, baseline.stderr)

            # Edit dev-only path crate, target dev-only path crate, unrelated crate,
            # and tests/ of a real path crate.
            write_file(repo, "crates/dev-only/src/lib.rs", "pub const X: u32 = 1;\n")
            write_file(repo, "crates/target-dev-only/src/lib.rs", "pub const Y: u32 = 2;\n")
            write_file(repo, "crates/unrelated/src/lib.rs", "pub const Z: u32 = 3;\n")
            write_file(repo, "sdk/bittensor-core/tests/unit.rs", "#[test] fn changed() {}\n")

            # Change unrelated and dev-only entries in Cargo.lock.
            lock_text = (repo / "Cargo.lock").read_text(encoding="utf-8")
            lock_text = lock_text.replace("cccccccc", "eeeeeeee").replace("dddddddd", "ffffffff")
            lock_text += '\n[[package]]\nname = "extra-unrelated"\nversion = "9.9.9"\n'
            (repo / "Cargo.lock").write_text(lock_text, encoding="utf-8")
            run_git(repo, "add", "-A")

            after = run_key(repo)
            self.assertEqual(after.returncode, 0, after.stderr)
            self.assertEqual(after.stdout, baseline.stdout)

    def test_real_dependencies_and_lock_changes_invalidate(self) -> None:
        cases = [
            ("build-dependency source", "crates/build-helper/src/lib.rs", "pub fn changed() {}\n"),
            ("workspace-renamed dependency", "crates/renamed-real/src/lib.rs", "pub fn changed() {}\n"),
            ("target-specific dependency", "crates/target-dep/src/lib.rs", "pub fn changed() {}\n"),
            ("both normal and dev dep", "crates/both-dep/src/lib.rs", "pub fn changed() {}\n"),
            ("core source", "sdk/bittensor-core/src/lib.rs", "pub fn core() { let _ = 1; }\n"),
        ]
        for label, rel_path, new_content in cases:
            with self.subTest(label), tempfile.TemporaryDirectory() as tmp:
                repo = init_fixture_repo(Path(tmp))
                before = run_key(repo).stdout
                write_file(repo, rel_path, new_content)
                run_git(repo, "add", rel_path)
                after = run_key(repo).stdout
                self.assertNotEqual(after, before, msg=f"{label} did not change key")

        # Changing a transitive registry crate's checksum or version in the closure must miss.
        for label, old, new in (
            ("direct registry checksum", "aaaaaaaa", "11111111"),
            ("transitive registry checksum", "bbbbbbbb", "22222222"),
            ("transitive registry version", 'version = "2.0.0"', 'version = "2.0.1"'),
        ):
            with self.subTest(label), tempfile.TemporaryDirectory() as tmp:
                repo = init_fixture_repo(Path(tmp))
                before = run_key(repo).stdout
                lock_path = repo / "Cargo.lock"
                lock_path.write_text(
                    lock_path.read_text(encoding="utf-8").replace(old, new, 1),
                    encoding="utf-8",
                )
                run_git(repo, "add", "Cargo.lock")
                after = run_key(repo).stdout
                self.assertNotEqual(after, before, msg=f"{label} did not change key")

    def test_unaccounted_lock_dependency_fails_loudly(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = init_fixture_repo(Path(tmp))
            lock_path = repo / "Cargo.lock"
            lock_path.write_text(
                lock_path.read_text(encoding="utf-8").replace(
                    '"target-dev-only",',
                    '"target-dev-only",\n    "unrelated",',
                ),
                encoding="utf-8",
            )
            run_git(repo, "add", "Cargo.lock")
            proc = run_key(repo)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("not declared", proc.stderr)

    def test_sparse_checkout_without_nested_manifests_on_disk(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = init_fixture_repo(Path(tmp))
            expected = run_key(repo)
            self.assertEqual(expected.returncode, 0, expected.stderr)
            # Simulate a sparse checkout that omits nested Cargo.toml files on disk.
            (repo / "sdk/bittensor-core/Cargo.toml").unlink()
            (repo / "sdk/bittensor-core-py/Cargo.toml").unlink()
            sparse = run_key(repo)
            self.assertEqual(sparse.returncode, 0, sparse.stderr)
            self.assertEqual(sparse.stdout, expected.stdout)


if __name__ == "__main__":
    unittest.main()
