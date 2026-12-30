#!/usr/bin/env python3
"""Unit tests for check-vendored-advisories.py (offline)."""

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("checker", HERE / "check-vendored-advisories.py")
checker = importlib.util.module_from_spec(spec)
sys.modules["checker"] = checker
spec.loader.exec_module(checker)

# Repository advisory GHSA-2hwm-f3w3-mqh4 as published on risc0/risc0.
GHSA_2HWM = {
    "ghsa_id": "GHSA-2hwm-f3w3-mqh4",
    "state": "published",
    "summary": "Forged receipts in RISC Zero zkVM",
    "identifiers": [{"type": "GHSA", "value": "GHSA-2hwm-f3w3-mqh4"}],
    "vulnerabilities": [
        {"package": {"ecosystem": "rust", "name": "risc0-zkvm"},
         "vulnerable_version_range": "< 3.2.0", "patched_versions": "3.2.0"},
        {"package": {"ecosystem": "rust", "name": "risc0-circuit-rv32im"},
         "vulnerable_version_range": "< 4.2.0", "patched_versions": "4.2.0"},
        {"package": {"ecosystem": "rust", "name": "risc0-circuit-recursion"},
         "vulnerable_version_range": "< 4.2.0", "patched_versions": "4.2.0"},
        {"package": {"ecosystem": "rust", "name": "risc0-groth16"},
         "vulnerable_version_range": "< 3.0.7", "patched_versions": "3.0.7"},
    ],
}


class RangeTests(unittest.TestCase):
    def check(self, version, vrange, expected):
        self.assertEqual(checker.range_matches(version, vrange), expected, f"{version} in {vrange!r}")

    def test_risc0_advisory_ranges(self):
        self.check("3.1.0", "< 3.2.0", True)
        self.check("3.2.0", "< 3.2.0", False)
        self.check("3.2.1", "< 3.2.0", False)
        self.check("4.1.0", "< 4.2.0", True)
        self.check("4.2.0", "< 4.2.0", False)
        self.check("3.0.6", "< 3.0.7", True)
        self.check("3.0.7", "< 3.0.7", False)

    def test_comma_and(self):
        self.check("1.5.0", ">= 1.0, < 3.2.0", True)
        self.check("0.9.0", ">= 1.0, < 3.2.0", False)
        self.check("3.2.0", ">= 1.0, < 3.2.0", False)
        self.check("2.0.5", ">= 2.0.0, < 2.1.0", True)
        self.check("2.1.0", ">= 2.0.0, < 2.1.0", False)
        self.check("2.1.9", ">= 2.0, < 2.2", True)

    def test_or_forms(self):
        self.check("1.2.0", "< 1.0.0 || >= 1.1.0, < 1.3.0", True)
        self.check("1.0.5", "< 1.0.0 || >= 1.1.0, < 1.3.0", False)
        self.check("0.24.1", "0.1, 0.24.0, 0.24.1, 0.24.2, 0.25.1, 0.25.2", True)
        self.check("0.24.3", "0.1, 0.24.0, 0.24.1, 0.24.2, 0.25.1, 0.25.2", False)

    def test_inclusive_bounds_and_exact(self):
        self.check("0.26.3", "<= 0.26.3", True)
        self.check("0.26.4", "<=0.26.3", False)
        self.check("1.0.0", "= 1.0.0", True)
        self.check("1.0.1", "= 1.0.0", False)
        self.check("0.0.1", "> 0", True)
        self.check("9.9.9", "*", True)
        self.check("9.9.9", None, True)

    def test_dotdot_ranges(self):
        self.check("0.24.4", "0.24.0 .. 0.26.1", True)
        self.check("0.26.1", "0.24.0 .. 0.26.1", True)
        self.check("0.26.2", "0.24.0 .. 0.26.1", False)
        self.check("0.23.0", "v0.20.1 .. v0.26.1", True)
        self.check("0.25.2", "0.25.0-alpha.3 ... 0.25.2", False)
        self.check("0.25.1", "0.25.0-alpha.3 ... 0.25.2", True)
        self.check("0.25.2", "hickory-proto 0.3.1 .. 0.26.0", True)

    def test_prereleases(self):
        self.check("0.26.0-alpha.1", "<= 0.26.0-alpha.1", True)
        self.check("0.26.0-beta.1", "<= 0.26.0-alpha.1", False)
        self.check("0.26.0", ">= 0.26.0-beta.1", True)
        self.check("0.25.2", ">= 0.26.0-beta.1", False)
        self.check("0.26.0-alpha.2", "0.26.0-alpha.1+", True)

    def test_partial_versions(self):
        self.check("0.25.0", ">= 0.18", True)
        self.check("0.25.5", "0.25 .. 0.26.0-alpha.1", True)

    def test_unparsed_range_raises(self):
        with self.assertRaises(checker.UnparsedRange):
            checker.range_matches("1.0.0", "< commit 0822030")


class AdvisoryMatchTests(unittest.TestCase):
    def crate(self, name, version, repo="risc0/risc0"):
        return checker.Crate(f"vendor/{name}", name, version, repo)

    def match(self, crates):
        unparsed = []
        found = checker.match_repo_advisories(crates, {"risc0/risc0": [GHSA_2HWM]}, unparsed)
        return [(f.crate.name, f.crate.version, f.advisory, f.patched) for f in found], unparsed

    def test_vendored_3_1_0_is_flagged(self):
        found, unparsed = self.match([self.crate("risc0-zkvm", "3.1.0"),
                                      self.crate("risc0-circuit-rv32im", "4.1.0")])
        self.assertEqual(found, [
            ("risc0-zkvm", "3.1.0", "GHSA-2hwm-f3w3-mqh4", "3.2.0"),
            ("risc0-circuit-rv32im", "4.1.0", "GHSA-2hwm-f3w3-mqh4", "4.2.0"),
        ])
        self.assertEqual(unparsed, [])

    def test_fixed_3_2_0_is_not_flagged(self):
        found, _ = self.match([self.crate("risc0-zkvm", "3.2.0"),
                               self.crate("risc0-circuit-rv32im", "4.2.0")])
        self.assertEqual(found, [])

    def test_other_package_or_repo_is_not_flagged(self):
        found, _ = self.match([self.crate("risc0-zkp", "3.0.6"),
                               self.crate("risc0-zkvm", "3.1.0", repo="example/other")])
        self.assertEqual(found, [])

    def test_underscore_names_match(self):
        adv = dict(GHSA_2HWM, vulnerabilities=[{"package": {"ecosystem": "rust", "name": "risc0_zkvm"},
                                                "vulnerable_version_range": "< 3.2.0", "patched_versions": "3.2.0"}])
        found = checker.match_repo_advisories([self.crate("risc0-zkvm", "3.1.0")], {"risc0/risc0": [adv]}, [])
        self.assertEqual(len(found), 1)


class EnumerationTests(unittest.TestCase):
    def test_workspace_inheritance_and_missing_repository(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ws = root / "vendor" / "sdk"
            (ws / "a").mkdir(parents=True)
            (ws / "b").mkdir()
            (root / "vendor" / "solo").mkdir()
            (ws / "Cargo.toml").write_text('[workspace]\nmembers = ["a", "b"]\n[workspace.package]\n'
                                           'version = "1.2.3"\nrepository = "https://github.com/Example/SDK.git"\n')
            (ws / "a" / "Cargo.toml").write_text('[package]\nname = "a"\nversion.workspace = true\n'
                                                 'repository.workspace = true\n')
            (ws / "b" / "Cargo.toml").write_text('[package]\nname = "b"\nversion = "0.1.0"\n')
            (root / "vendor" / "solo" / "Cargo.toml").write_text(
                '[package]\nname = "solo"\nversion = "2.0.0"\nrepository = "https://github.com/o/solo/"\n')
            crates = {c.name: c for c in checker.enumerate_crates(root)}
            self.assertEqual((crates["a"].version, crates["a"].repo), ("1.2.3", "Example/SDK"))
            self.assertIsNone(crates["b"].repo)
            self.assertEqual(crates["b"].repo_note, "no repository field")
            self.assertEqual(crates["solo"].repo, "o/solo")
            self.assertNotIn("sdk", crates)


class IgnoreListTests(unittest.TestCase):
    def write(self, text):
        tmp = tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False)
        tmp.write(text)
        tmp.close()
        return Path(tmp.name)

    def test_valid(self):
        entries = checker.load_ignores(self.write('[[ignore]]\nid = "GHSA-x"\nreason = "accepted"\ncrate = "c"\n'))
        self.assertEqual(entries[0]["id"], "GHSA-x")

    def test_missing_reason_errors(self):
        with self.assertRaises(checker.SourceError):
            checker.load_ignores(self.write('[[ignore]]\nid = "GHSA-x"\n'))

    def test_unknown_key_errors(self):
        with self.assertRaises(checker.SourceError):
            checker.load_ignores(self.write('[[ignore]]\nid = "GHSA-x"\nreason = "r"\nwhy = "z"\n'))

    def test_ignore_matches_alias_and_crate(self):
        c = checker.Crate("vendor/c", "c", "1.0.0", None)
        f = checker.Finding(c, "OSV", "RUSTSEC-1", "", "", {"GHSA-1"})
        entries = checker.load_ignores(self.write('[[ignore]]\nid = "GHSA-1"\nreason = "r"\ncrate = "other"\n'))
        checker.apply_ignores([f], entries)
        self.assertIsNone(f.ignored_by)
        self.assertFalse(entries[0]["used"])
        entries = checker.load_ignores(self.write('[[ignore]]\nid = "GHSA-1"\nreason = "r"\n'))
        checker.apply_ignores([f], entries)
        self.assertIsNotNone(f.ignored_by)
        self.assertTrue(entries[0]["used"])


if __name__ == "__main__":
    unittest.main()
