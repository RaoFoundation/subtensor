#!/usr/bin/env python3

from __future__ import annotations

import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class PrepareSdkDistributionTests(unittest.TestCase):
    def test_stamps_stable_version_and_removes_monorepo_inputs(self) -> None:
        repository = Path(__file__).resolve().parents[2]
        script = Path(__file__).with_name("prepare-sdk-dist.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = root / "sdk/python"
            package.mkdir(parents=True)
            source_manifest = repository / "sdk/python/pyproject.toml"
            source_text = source_manifest.read_text()
            version = re.search(
                r'^version = "([0-9]+\.[0-9]+\.[0-9]+)\.dev0"$', source_text, flags=re.M
            )
            self.assertIsNotNone(version)
            shutil.copy(source_manifest, package / "pyproject.toml")
            shutil.copy(repository / "sdk/python/uv.lock", package / "uv.lock")
            subprocess.run(
                [sys.executable, str(script)],
                cwd=root,
                check=True,
            )

            manifest = (package / "pyproject.toml").read_text()
            self.assertIn(f'version = "{version.group(1)}"', manifest)
            self.assertNotIn("[tool.uv.sources]", manifest)
            self.assertFalse((package / "uv.lock").exists())

    def test_rc_version_pins_core_and_removes_monorepo_inputs(self) -> None:
        # M9: RC sdist preparation reuses prepare-sdk-dist.py instead of raw sed, pinning
        # exact bittensor-core==<rc>, stripping [tool.uv.sources] and uv.lock, and validating TOML.
        repository = Path(__file__).resolve().parents[2]
        script = Path(__file__).with_name("prepare-sdk-dist.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = root / "sdk/python"
            package.mkdir(parents=True)
            shutil.copy(repository / "sdk/python/pyproject.toml", package / "pyproject.toml")
            shutil.copy(repository / "sdk/python/uv.lock", package / "uv.lock")
            subprocess.run(
                [
                    sys.executable,
                    str(script),
                    "--sdk-version",
                    "0.1.2rc99",
                    "--core-version",
                    "0.2.3rc99",
                ],
                cwd=root,
                check=True,
            )

            manifest = (package / "pyproject.toml").read_text()
            self.assertIn('version = "0.1.2rc99"', manifest)
            self.assertIn('"bittensor-core==0.2.3rc99"', manifest)
            self.assertNotIn("[tool.uv.sources]", manifest)
            self.assertFalse((package / "uv.lock").exists())

    def test_structural_tomlkit_preserves_keywords_and_rejects_ambiguous_deps(self) -> None:
        # L-9: tomlkit + packaging.requirements.Requirement mutates ONLY [project].dependencies
        # (never matching keywords/other strings) and fails closed on duplicate/invalid requirements.
        script = Path(__file__).with_name("prepare-sdk-dist.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            package = root / "sdk/python"
            package.mkdir(parents=True)
            (package / "pyproject.toml").write_text(
                '[project]\n'
                'name = "bittensor"\n'
                'version = "1.2.3.dev0"\n'
                'keywords = ["bittensor-core>=0.1.0"]\n'
                'dependencies = ["Bittensor_Core>=0.1.0,<0.2.0"]\n'
                '\n[tool.uv.sources]\n'
                'bittensor-core = { path = "../bittensor-core-py" }\n',
                encoding="utf-8",
            )
            subprocess.run(
                [sys.executable, str(script), "--sdk-version", "1.2.3rc1", "--core-version", "0.1.9rc1"],
                cwd=root,
                check=True,
            )
            rewritten = (package / "pyproject.toml").read_text(encoding="utf-8")
            self.assertIn('keywords = ["bittensor-core>=0.1.0"]', rewritten)
            self.assertIn('dependencies = ["bittensor-core==0.1.9rc1"]', rewritten)
            self.assertNotIn("[tool.uv.sources]", rewritten)

            # Duplicate bittensor-core requirements (even with PEP 503 underscore/case variance) MUST fail closed.
            (package / "pyproject.toml").write_text(
                '[project]\n'
                'name = "bittensor"\n'
                'version = "1.2.3.dev0"\n'
                'dependencies = ["bittensor-core>=0.1.0", "Bittensor_Core<0.2.0"]\n'
                '\n[tool.uv.sources]\n'
                'bittensor-core = { path = "../bittensor-core-py" }\n',
                encoding="utf-8",
            )
            res = subprocess.run(
                [sys.executable, str(script), "--sdk-version", "1.2.3rc1", "--core-version", "0.1.9rc1"],
                cwd=root,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("expected exactly one bittensor-core dependency", res.stderr)


if __name__ == "__main__":
    unittest.main()
