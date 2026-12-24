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


if __name__ == "__main__":
    unittest.main()
