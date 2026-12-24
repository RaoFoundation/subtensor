"""Regression checks for the release PR's published-source comparison."""

import hashlib
import io
import runpy
import subprocess
import sys
import tarfile
import tempfile
import unittest
from contextlib import chdir
from pathlib import Path
from unittest.mock import patch

if str(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, str(Path(__file__).resolve().parent))

checks = runpy.run_path(Path(__file__).with_name("check-python-release.py"))


class ReleaseSourceTests(unittest.TestCase):
    def test_source_changed_before_the_spec_bump(self):
        filename = "bittensor-1.2.3.tar.gz"
        manifest = b'[project]\nversion = "1.2.3"\n[tool.hatch]\n'
        source = b"VALUE = 1\n"
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w:gz") as archive:
            for path, content in {
                "pyproject.toml": manifest,
                "bittensor/__init__.py": source,
            }.items():
                entry = tarfile.TarInfo(f"bittensor-1.2.3/{path}")
                entry.size = len(content)
                archive.addfile(entry, io.BytesIO(content))

        with tempfile.TemporaryDirectory() as root, chdir(root):
            sdk = Path("sdk/python")
            module = sdk / "bittensor/__init__.py"
            module.parent.mkdir(parents=True)
            (sdk / "pyproject.toml").write_bytes(
                manifest.replace(b'1.2.3"', b'1.2.3.dev0"')
            )
            module.write_bytes(source)
            subprocess.run(["git", "init", "-q"], check=True)
            subprocess.run(["git", "add", "sdk"], check=True)
            self.assertTrue(
                checks["source_matches"](data.getvalue(), filename, sdk=True)
            )

            module.write_text("VALUE = 2\n")
            subprocess.run(["git", "add", "sdk"], check=True)
            subprocess.run(
                [
                    "git",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "-qm",
                    "SDK change merged before the release",
                ],
                check=True,
            )
            self.assertEqual(
                subprocess.check_output(["git", "diff", "HEAD", "--", "sdk"]), b""
            )
            self.assertFalse(
                checks["source_matches"](data.getvalue(), filename, sdk=True)
            )

    def test_fresh_pair_or_both_published_not_mixed(self):
        check = checks["check_source"]
        args = dict(
            sdk_version="1.2.3",
            core_version="1.2.3",
            repository="org/repo",
            workflows=(),
            environment="mainnet",
            base_url="https://pypi.org",
        )
        with patch.dict(check.__globals__, fetch_json=lambda _: None):
            self.assertIn("available", check(**args))
        with patch.dict(
            check.__globals__,
            fetch_json=lambda url: {} if "bittensor-core" in url else None,
        ):
            with self.assertRaisesRegex(
                checks["IncompleteRelease"], "one is already on PyPI"
            ):
                check(**args)

    def test_sdist_has_separate_limit_and_requires_matching_digest(self):
        download = checks["download_sdist"]
        data = b"archive"
        entry = {
            "url": "https://files.pythonhosted.org/core.tar.gz",
            "digests": {"sha256": hashlib.sha256(data).hexdigest()},
        }
        with patch.dict(
            download.__globals__,
            MAX_RESPONSE_SIZE=3,
            MAX_SDIST_SIZE=len(data),
            _OPENER=type(
                "_FakeOpener",
                (),
                {"open": staticmethod(lambda *args, **kwargs: io.BytesIO(data))},
            )(),
        ):
            self.assertEqual(download(entry), data)
            with patch.dict(download.__globals__, MAX_SDIST_SIZE=len(data) - 1):
                with self.assertRaises(checks["ApiError"]):
                    download(entry)
            entry["digests"]["sha256"] = "0" * 64
            with self.assertRaises(checks["ApiError"]):
                download(entry)

    def test_core_targets_are_relative_to_the_packaged_crate(self):
        cargo = b'[package]\nname = "core"\ninclude = ["src/**"]\n'
        target = b'[[test]]\nname = "e2e"\npath = "tests/e2e.rs"\n'
        files = {
            "pyproject.toml": b"[tool.maturin]\n",
            "sdk/bittensor-core-py/Cargo.toml": b'[package]\nname = "bindings"\n',
            "sdk/bittensor-core/Cargo.toml": cargo,
        }

        def matches():
            data = io.BytesIO()
            with tarfile.open(fileobj=data, mode="w:gz") as archive:
                for path, content in files.items():
                    entry = tarfile.TarInfo("core/" + path)
                    entry.size = len(content)
                    archive.addfile(entry, io.BytesIO(content))
            return checks["source_matches"](data.getvalue(), "core.tar.gz", sdk=False)

        with tempfile.TemporaryDirectory() as root, chdir(root):
            core = Path("sdk/bittensor-core")
            bindings = Path("sdk/bittensor-core-py")
            core.mkdir(parents=True)
            bindings.mkdir()
            (core / "Cargo.toml").write_bytes(cargo + target)
            (bindings / "Cargo.toml").write_bytes(files[str(bindings / "Cargo.toml")])
            (bindings / "pyproject.toml").write_bytes(files["pyproject.toml"])
            subprocess.run(["git", "init", "-q"], check=True)
            self.assertTrue(matches())
            files["sdk/bittensor-core/tests/e2e.rs"] = b""
            self.assertFalse(matches())
            files["sdk/bittensor-core/Cargo.toml"] = cargo + target
            self.assertTrue(matches())
            files["sdk/bittensor-core/Cargo.toml"] += b"test = false\n"
            self.assertFalse(matches())

    def test_source_matches_enforces_entry_and_decompressed_size_bounds(self):
        # L4: source_matches rejects tarballs exceeding MAX_ENTRIES or aggregate MAX_SDIST_SIZE.
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as archive:
            for i in range(5):
                entry = tarfile.TarInfo(f"bittensor-1.0.0/bittensor/m{i}.py")
                body = b"x" * 20
                entry.size = len(body)
                archive.addfile(entry, io.BytesIO(body))
        archive_bytes = buf.getvalue()
        with tempfile.TemporaryDirectory() as root, chdir(root):
            (Path("sdk/python/bittensor")).mkdir(parents=True)
            subprocess.run(["git", "init", "-q"], check=True)
            with patch.dict(checks["source_matches"].__globals__, MAX_ENTRIES=3):
                with self.assertRaisesRegex(checks["ApiError"], "entry/filename limits"):
                    checks["source_matches"](archive_bytes, "bittensor-1.0.0.tar.gz", sdk=True)
            with patch.dict(checks["source_matches"].__globals__, MAX_SDIST_SIZE=50):
                with self.assertRaisesRegex(checks["ApiError"], "invalid member"):
                    checks["source_matches"](archive_bytes, "bittensor-1.0.0.tar.gz", sdk=True)

    def test_source_matches_rejects_unexpected_extra_files_and_symlinks(self):
        # M8: sdist comparison must reject unexamined extra files and symlink members.
        manifest = b'[project]\nversion = "1.2.3"\n[tool.hatch]\n'
        source = b"VALUE = 1\n"

        def build_sdist(extra_files=None, symlink_member=None):
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as archive:
                items = {
                    "pyproject.toml": manifest,
                    "PKG-INFO": b"Metadata-Version: 2.1\nName: bittensor\nVersion: 1.2.3\n",
                    "bittensor/__init__.py": source,
                }
                if extra_files:
                    items.update(extra_files)
                for path, content in items.items():
                    entry = tarfile.TarInfo(f"bittensor-1.2.3/{path}")
                    entry.size = len(content)
                    archive.addfile(entry, io.BytesIO(content))
                if symlink_member:
                    link = tarfile.TarInfo(f"bittensor-1.2.3/{symlink_member}")
                    link.type = tarfile.SYMTYPE
                    link.linkname = "pyproject.toml"
                    archive.addfile(link)
            return buf.getvalue()

        with tempfile.TemporaryDirectory() as root, chdir(root):
            sdk = Path("sdk/python")
            (sdk / "bittensor").mkdir(parents=True)
            (sdk / "pyproject.toml").write_bytes(
                manifest.replace(b'1.2.3"', b'1.2.3.dev0"')
            )
            (sdk / "bittensor/__init__.py").write_bytes(source)
            subprocess.run(["git", "init", "-q"], check=True)
            subprocess.run(["git", "add", "sdk"], check=True)
            self.assertTrue(
                checks["source_matches"](build_sdist(), "bittensor-1.2.3.tar.gz", sdk=True)
            )
            self.assertFalse(
                checks["source_matches"](
                    build_sdist(extra_files={"evil.py": b"import os\n"}),
                    "bittensor-1.2.3.tar.gz",
                    sdk=True,
                )
            )
            self.assertFalse(
                checks["source_matches"](
                    build_sdist(extra_files={"uv.lock": b"version = 1\n"}),
                    "bittensor-1.2.3.tar.gz",
                    sdk=True,
                )
            )
            self.assertFalse(
                checks["source_matches"](
                    build_sdist(symlink_member="README.md"),
                    "bittensor-1.2.3.tar.gz",
                    sdk=True,
                )
            )

    def test_core_sdist_includes_seed_statement_and_fips205_sources(self):
        # H1 + H-2: real bittensor-core Cargo path dependencies (dependencies + build-dependencies),
        # embedded guest ELFs (`guests/**`), path-dep manifests, and resolved `Cargo.lock` closure
        # must all be compared, failing closed on malformed local Cargo.toml.
        core_cargo = (
            b'[package]\nname = "bittensor-core"\nversion = "0.1.0"\n'
            b'[dependencies]\n'
            b'fips205 = { path = "../../vendor/fips205" }\n'
            b'pq-seed-statement = { path = "../../tools/pq-migration-prover/seed-statement" }\n'
            b'[build-dependencies]\n'
            b'core-codegen = { path = "../../support/core-codegen" }\n'
        )
        bindings_cargo = (
            b'[package]\nname = "bittensor-core-py"\nversion = "0.1.0"\n'
            b'[dependencies]\n'
            b'bittensor-core = { path = "../bittensor-core" }\n'
        )
        pyproject = b"[tool.maturin]\n"
        seed_cargo = b'[package]\nname = "pq-seed-statement"\nversion = "0.1.0"\n'
        seed_rs = b"pub fn seed_stmt() -> u32 { 42 }\n"
        fips205_cargo = b'[package]\nname = "fips205"\nversion = "0.1.0"\n'
        fips205_rs = b"pub fn slh_dsa() -> u32 { 7 }\n"
        codegen_cargo = b'[package]\nname = "core-codegen"\nversion = "0.1.0"\n'
        codegen_rs = b"pub fn gen() -> u32 { 1 }\n"
        guest_elf = b"\x7fELFfake-guest"
        pruned_lock = (
            b'version = 3\n\n'
            b'[[package]]\nname = "bittensor-core-py"\nversion = "0.1.0"\ndependencies = ["bittensor-core"]\n\n'
            b'[[package]]\nname = "bittensor-core"\nversion = "0.1.0"\ndependencies = ["serde"]\n\n'
            b'[[package]]\nname = "serde"\nversion = "1.0.200"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "aaaa"\n'
        )
        full_lock = pruned_lock + (
            b'\n[[package]]\nname = "unrelated-workspace-crate"\nversion = "9.9.9"\n'
        )

        def build_core(overrides=None):
            items = {
                "pyproject.toml": pyproject,
                "Cargo.lock": pruned_lock,
                "sdk/bittensor-core-py/Cargo.toml": bindings_cargo,
                "sdk/bittensor-core/Cargo.toml": core_cargo,
                "sdk/bittensor-core/guests/pq-guest-r0.elf": guest_elf,
                "tools/pq-migration-prover/seed-statement/Cargo.toml": seed_cargo,
                "tools/pq-migration-prover/seed-statement/src/lib.rs": seed_rs,
                "vendor/fips205/Cargo.toml": fips205_cargo,
                "vendor/fips205/src/lib.rs": fips205_rs,
                "support/core-codegen/Cargo.toml": codegen_cargo,
                "support/core-codegen/src/lib.rs": codegen_rs,
            }
            if overrides:
                items.update(overrides)
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as archive:
                for dir_name in (
                    "core",
                    "core/tools",
                    "core/tools/pq-migration-prover",
                    "core/tools/pq-migration-prover/seed-statement",
                    "core/tools/pq-migration-prover/seed-statement/src",
                ):
                    d = tarfile.TarInfo(dir_name)
                    d.type = tarfile.DIRTYPE
                    d.size = 0
                    archive.addfile(d)
                for path, content in items.items():
                    if content is None:
                        continue
                    entry = tarfile.TarInfo(f"core/{path}")
                    entry.size = len(content)
                    archive.addfile(entry, io.BytesIO(content))
            return buf.getvalue()

        with tempfile.TemporaryDirectory() as root, chdir(root):
            for rel, body in {
                "Cargo.lock": full_lock,
                "sdk/bittensor-core/Cargo.toml": core_cargo,
                "sdk/bittensor-core/guests/pq-guest-r0.elf": guest_elf,
                "sdk/bittensor-core-py/Cargo.toml": bindings_cargo,
                "sdk/bittensor-core-py/pyproject.toml": pyproject,
                "tools/pq-migration-prover/seed-statement/Cargo.toml": seed_cargo,
                "tools/pq-migration-prover/seed-statement/src/lib.rs": seed_rs,
                "vendor/fips205/Cargo.toml": fips205_cargo,
                "vendor/fips205/src/lib.rs": fips205_rs,
                "support/core-codegen/Cargo.toml": codegen_cargo,
                "support/core-codegen/src/lib.rs": codegen_rs,
            }.items():
                p = Path(rel)
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(body)
            subprocess.run(["git", "init", "-q"], check=True)
            subprocess.run(["git", "add", "."], check=True)
            # Pruned workspace Cargo.lock in sdist matches full monorepo Cargo.lock on bittensor-core-py closure!
            self.assertTrue(checks["source_matches"](build_core(), "core.tar.gz", sdk=False))
            for label, override in (
                ("seed-statement src", {"tools/pq-migration-prover/seed-statement/src/lib.rs": b"pub fn seed_stmt() -> u32 { 99 }\n"}),
                ("fips205 src", {"vendor/fips205/src/lib.rs": b"pub fn slh_dsa() -> u32 { 8 }\n"}),
                ("embedded guest ELF", {"sdk/bittensor-core/guests/pq-guest-r0.elf": b"\x7fELFtampered-guest"}),
                ("path-dep manifest", {"tools/pq-migration-prover/seed-statement/Cargo.toml": b'[package]\nname = "pq-seed-statement"\nversion = "0.2.0"\n'}),
                ("build-dep src", {"support/core-codegen/src/lib.rs": b"pub fn gen() -> u32 { 2 }\n"}),
                ("build-dep manifest", {"support/core-codegen/Cargo.toml": b'[package]\nname = "core-codegen"\nversion = "0.2.0"\n'}),
                ("Cargo.lock dep version", {"Cargo.lock": pruned_lock.replace(b'1.0.200', b'1.0.201')}),
                ("missing Cargo.lock", {"Cargo.lock": None}),
            ):
                self.assertFalse(
                    checks["source_matches"](build_core(override), "core.tar.gz", sdk=False),
                    msg=f"H-2 must reject modified {label}",
                )
            # H-2: invalid TOML in a local Cargo.toml MUST fail closed as ApiError (never swallowed).
            Path("tools/pq-migration-prover/seed-statement/Cargo.toml").write_bytes(b"[package\nbroken")
            with self.assertRaises(checks["ApiError"]):
                checks["source_matches"](build_core(), "core.tar.gz", sdk=False)

    def test_source_matches_enforces_size_on_uncompared_members_dirs_and_completions(self):
        # H3 + L7: enforce member/aggregate size caps on ALL members (including tests/vendor),
        # reject non-zero-size DIRTYPE & unauthorized directories, and compare installed completions/.
        manifest = b'[project]\nversion = "1.2.3"\n[tool.hatch]\n'
        source = b"VALUE = 1\n"
        completion = b"# bash completion\n"

        def build_sdk_tar(*, extra=None, bad_dir=None, bad_dir_size=0):
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as archive:
                if bad_dir is not None:
                    d = tarfile.TarInfo(bad_dir)
                    d.type = tarfile.DIRTYPE
                    d.size = bad_dir_size
                    archive.addfile(d, io.BytesIO(b"x" * bad_dir_size) if bad_dir_size else None)
                items = {
                    "pyproject.toml": manifest,
                    "bittensor/__init__.py": source,
                    "completions/btcli.bash": completion,
                }
                if extra:
                    items.update(extra)
                for path, content in items.items():
                    entry = tarfile.TarInfo(f"bittensor-1.2.3/{path}")
                    entry.size = len(content)
                    archive.addfile(entry, io.BytesIO(content))
            return buf.getvalue()

        with tempfile.TemporaryDirectory() as root, chdir(root):
            sdk = Path("sdk/python")
            (sdk / "bittensor").mkdir(parents=True)
            (sdk / "completions").mkdir(parents=True)
            (sdk / "pyproject.toml").write_bytes(manifest.replace(b'1.2.3"', b'1.2.3.dev0"'))
            (sdk / "bittensor/__init__.py").write_bytes(source)
            (sdk / "completions/btcli.bash").write_bytes(completion)
            subprocess.run(["git", "init", "-q"], check=True)
            subprocess.run(["git", "add", "sdk"], check=True)

            self.assertTrue(checks["source_matches"](build_sdk_tar(), "bittensor-1.2.3.tar.gz", sdk=True))
            # Modified installed completion script MUST be caught!
            self.assertFalse(
                checks["source_matches"](
                    build_sdk_tar(extra={"completions/btcli.bash": b"# tampered\n"}),
                    "bittensor-1.2.3.tar.gz",
                    sdk=True,
                )
            )
            # Oversized allowed non-compared member (tests/bomb.txt) MUST raise ApiError before filtering!
            bomb_tar = build_sdk_tar(extra={"tests/bomb.txt": b"A" * 120})
            with patch.dict(checks["source_matches"].__globals__, MAX_SDIST_SIZE=100):
                with self.assertRaisesRegex(checks["ApiError"], "invalid member"):
                    checks["source_matches"](bomb_tar, "bittensor-1.2.3.tar.gz", sdk=True)
            # Unauthorized directory & directory outside root & non-zero-size DIRTYPE MUST be rejected!
            for bad_dir, sz in (
                ("bittensor-1.2.3/evil_dir", 0),
                ("other-root/bittensor", 0),
                ("bittensor-1.2.3/bittensor", 4),
            ):
                self.assertFalse(
                    checks["source_matches"](
                        build_sdk_tar(bad_dir=bad_dir, bad_dir_size=sz),
                        "bittensor-1.2.3.tar.gz",
                        sdk=True,
                    ),
                    msg=f"must reject dir {bad_dir!r} size={sz}",
                )

    def test_check_python_release_cli_honors_deadline(self):
        # M15: --deadline aborts cleanly with exit 2 when expired.
        script = Path(__file__).with_name("check-python-release.py")
        res = subprocess.run(
            [
                sys.executable,
                str(script),
                "--sdk-version",
                "1.2.3",
                "--core-version",
                "0.1.24",
                "--repository",
                "RaoFoundation/subtensor",
                "--deadline",
                "1",
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 2)
        self.assertIn("deadline reached", res.stderr)


if __name__ == "__main__":
    unittest.main()
