#!/usr/bin/env python3
"""Unit tests for check-vendored-advisories.py (offline)."""

import contextlib
import importlib.util
import json
import io
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("checker", HERE / "check-vendored-advisories.py")
checker = importlib.util.module_from_spec(spec)
sys.modules["checker"] = checker
spec.loader.exec_module(checker)

# Synthetic repository advisory.
EXAMPLE_ADVISORY = {
    "ghsa_id": "GHSA-xxxx-xxxx-xxxx",
    "state": "published",
    "summary": "Synthetic advisory for example-crate",
    "severity": "critical",
    "identifiers": [{"type": "GHSA", "value": "GHSA-xxxx-xxxx-xxxx"}],
    "vulnerabilities": [
        {"package": {"ecosystem": "rust", "name": "example-crate"},
         "vulnerable_version_range": "< 3.2.0", "patched_versions": "3.2.0"},
        {"package": {"ecosystem": "rust", "name": "example-unused"},
         "vulnerable_version_range": "< 4.2.0", "patched_versions": "4.2.0"},
        {"package": {"ecosystem": "rust", "name": "example-other"},
         "vulnerable_version_range": "< 4.2.0", "patched_versions": "4.2.0"},
        {"package": {"ecosystem": "rust", "name": "example-locked"},
         "vulnerable_version_range": "< 3.0.7", "patched_versions": "3.0.7"},
    ],
}


class RangeTests(unittest.TestCase):
    def check(self, version, vrange, expected):
        self.assertEqual(checker.range_matches(version, vrange), expected, f"{version} in {vrange!r}")

    def test_example_advisory_ranges(self):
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
        self.check("0.25.2", "example-crate 0.3.1 .. 0.26.0", True)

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
    def crate(self, name, version, repo="example/project"):
        return checker.Crate(f"vendor/{name}", name, version, repo)

    def match(self, crates):
        unparsed = []
        found = checker.match_repo_advisories(crates, {"example/project": [EXAMPLE_ADVISORY]}, unparsed)
        return [(f.crate.name, f.crate.version, f.advisory, f.patched) for f in found], unparsed

    def test_vendored_3_1_0_is_flagged(self):
        found, unparsed = self.match([self.crate("example-crate", "3.1.0"),
                                      self.crate("example-unused", "4.1.0")])
        self.assertEqual(found, [
            ("example-crate", "3.1.0", "GHSA-xxxx-xxxx-xxxx", "3.2.0"),
            ("example-unused", "4.1.0", "GHSA-xxxx-xxxx-xxxx", "4.2.0"),
        ])
        self.assertEqual(unparsed, [])

    def test_fixed_3_2_0_is_not_flagged(self):
        found, _ = self.match([self.crate("example-crate", "3.2.0"),
                               self.crate("example-unused", "4.2.0")])
        self.assertEqual(found, [])

    def test_other_package_or_repo_is_not_flagged(self):
        found, _ = self.match([self.crate("example-zkp", "3.0.6"),
                               self.crate("example-crate", "3.1.0", repo="example/other")])
        self.assertEqual(found, [])

    def test_underscore_names_match(self):
        adv = dict(EXAMPLE_ADVISORY, vulnerabilities=[{"package": {"ecosystem": "rust", "name": "example_crate"},
                                                "vulnerable_version_range": "< 3.2.0", "patched_versions": "3.2.0"}])
        found = checker.match_repo_advisories([self.crate("example-crate", "3.1.0")], {"example/project": [adv]}, [])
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
        self.addCleanup(os.unlink, tmp.name)
        return Path(tmp.name)

    def entry(self, **overrides):
        values = {"id": "GHSA-1", "crate": "c", "version": "1.0.0", "reason": "accepted"}
        values.update(overrides)
        return self.write("[[ignore]]\n" + "".join(
            f'{k} = "{v}"\n' for k, v in values.items() if v is not None))

    def test_valid(self):
        entries = checker.load_ignores(self.entry())
        self.assertEqual(entries[0]["id"], "GHSA-1")

    def test_missing_required_fields_error(self):
        for key in ("id", "crate", "version", "reason"):
            with self.subTest(key=key), self.assertRaises(checker.SourceError):
                checker.load_ignores(self.entry(**{key: None}))

    def test_nonexact_version_errors(self):
        for version in ("*", "< 2.0.0", ">= 1.0.0"):
            with self.subTest(version=version), self.assertRaises(checker.SourceError):
                checker.load_ignores(self.entry(version=version))

    def test_unknown_key_errors(self):
        with self.assertRaises(checker.SourceError):
            checker.load_ignores(self.entry(why="z"))

    def test_ignore_matches_alias_and_crate(self):
        f = checker.Finding(checker.Crate("vendor/c", "c", "1.0.0", None), "OSV", "RUSTSEC-1", "", "", {"GHSA-1"})
        entries = checker.load_ignores(self.entry(crate="other"))
        checker.apply_ignores([f], entries)
        self.assertIsNone(f.ignored_by)
        self.assertFalse(entries[0]["used"])
        entries = checker.load_ignores(self.entry())
        checker.apply_ignores([f], entries)
        self.assertIsNotNone(f.ignored_by)
        self.assertTrue(entries[0]["used"])

    def test_ignore_matches_only_exact_version(self):
        findings = [checker.Finding(checker.Crate("vendor/c", "c", v, None), "OSV", "RUSTSEC-1", "", "", {"GHSA-1"})
                    for v in ("1.0.0", "1.0.1", "1.0", "1.0.0+build")]
        entries = checker.load_ignores(self.entry(version="1.0.0"))
        checker.apply_ignores(findings, entries)
        self.assertIsNotNone(findings[0].ignored_by)
        for f in findings[1:]:
            self.assertIsNone(f.ignored_by, f.crate.version)


def osv_detail(events=None):
    if events is None:
        events = [{"introduced": "0"}, {"fixed": "9.0.0"}]
    return {"summary": "test advisory", "database_specific": {"severity": "HIGH"}, "affected": [
        {"package": {"name": "example-crate", "ecosystem": "crates.io"},
         "ranges": [{"type": "SEMVER", "events": events}]}]}


class RunTests(unittest.TestCase):
    def run_checker(self, version, yanked=True, osv_hit=False, advisory=None, detail=None,
                    lock_vendor=True, workflow=None, audit_config=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / "vendor" / "example-crate"
            crate.mkdir(parents=True)
            (crate / "Cargo.toml").write_text(
                f'[package]\nname = "example-crate"\nversion = "{version}"\n'
                'repository = "https://github.com/example/project"\n'
                '[dependencies]\nregistry-dep = "1.0"\n')
            unused = root / "vendor" / "unused"
            unused.mkdir()
            (unused / "Cargo.toml").write_text(
                '[package]\nname = "example-unused"\nversion = "4.1.0"\n'
                'repository = "https://github.com/example/project"\n')
            lock = ''
            if lock_vendor:
                lock += f'[[package]]\nname = "example-crate"\nversion = "{version}"\n'
            lock += (
                '[[package]]\nname = "registry-dep"\nversion = "1.0.0"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                '[[package]]\nname = "registry-dep"\nversion = "1.0.0"\n'
                'source = "git+https://github.com/example/registry-dep#abc"\n'
                '[[package]]\nname = "local-dep"\nversion = "0.1.0"\n'
                '[[package]]\nname = "example-locked"\nversion = "3.0.6"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n')
            (root / "Cargo.lock").write_text(lock)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / ".cargo").mkdir()
            (root / checker.AUDIT_WORKFLOW).write_text(
                workflow if workflow is not None else "      - name: cargo audit\n        run: cargo audit\n")
            (root / checker.AUDIT_CONFIG).write_text(
                audit_config if audit_config is not None else "[advisories]\nignore = []\n")
            ignore = root / "ignore.toml"
            ignore.write_text("# no ignored advisories\n")
            summary = root / "summary.md"
            queried = []
            yanked_queried = []

            def osv(pairs):
                queried.extend(pairs)
                return {("example-crate", version): ["RUSTSEC-2099-0001"]} if osv_hit else {}

            def crates_io(pairs):
                yanked_queried.extend(pairs)
                return {p: "yanked" if yanked else "ok" for p in pairs}

            out = io.StringIO()
            with mock.patch.object(checker, "fetch_repo_advisories", return_value=[advisory or EXAMPLE_ADVISORY]), \
                 mock.patch.object(checker, "osv_query", side_effect=osv), \
                 mock.patch.object(checker, "osv_details", return_value={
                     "RUSTSEC-2099-0001": detail if detail is not None else osv_detail()}), \
                 mock.patch.object(checker, "crates_io_status", side_effect=crates_io), \
                 mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}), \
                 contextlib.redirect_stdout(out):
                code = checker.run(root, ignore)
            expected = [("local-dep", "0.1.0"), ("registry-dep", "1.0.0"), ("example-locked", "3.0.6")]
            if lock_vendor:
                expected.append(("example-crate", version))
            self.assertEqual(sorted(queried), sorted(expected))
            self.assertEqual(yanked_queried, [("example-crate", version)] if lock_vendor else [])
            summary_text = summary.read_text().strip()
            self.assertEqual(out.getvalue().split("\n---\n")[0], summary_text.split("\n---\n")[0])
            self.assertIn("<details>", summary_text)
            self.summary = summary_text
            return code, out.getvalue()

    def test_yanked_version_is_only_a_warning(self):
        code, out = self.run_checker("3.2.0", yanked=True, advisory=dict(EXAMPLE_ADVISORY, vulnerabilities=[]))
        self.assertEqual(code, 0)
        self.assertIn("- Warning: example-crate 3.2.0 (vendor/example-crate): yanked on crates.io.", out)
        self.assertEqual(out.splitlines()[0], "PASS: no Critical/High advisories")

    def test_advisories_fail_with_or_without_yank(self):
        no_repo = dict(EXAMPLE_ADVISORY, vulnerabilities=[])
        for yanked in (False, True):
            code, out = self.run_checker("3.1.0", yanked=yanked)
            self.assertEqual(code, 1)
            self.assertIn("FAIL: 2 Critical/High advisories", out)  # vendored example-crate and locked example-locked
            code, out = self.run_checker("3.2.0", yanked=yanked, osv_hit=True, advisory=no_repo)
            self.assertEqual(code, 1)
            self.assertIn("RUSTSEC-2099-0001", out)

    def test_unused_vendored_crate_is_skipped(self):
        code, out = self.run_checker("3.2.0", yanked=False)
        self.assertIn("Skipped 1 vendored crates not in Cargo.lock.", out)
        self.assertNotIn("example-unused", out)
        code, out = self.run_checker("3.1.0", yanked=False, lock_vendor=False)
        self.assertIn("Skipped 2 vendored crates not in Cargo.lock.", out)
        self.assertNotIn("| example-crate |", out)

    def test_unparsed_repository_range_fails(self):
        for bad in ("< commit 0822030", ">= 1.0, nonsense", "* || bogus"):
            advisory = dict(EXAMPLE_ADVISORY, vulnerabilities=[{
                "package": {"ecosystem": "rust", "name": "example-crate"},
                "vulnerable_version_range": bad, "patched_versions": ""}])
            with self.subTest(bad=bad):
                code, out = self.run_checker("3.2.0", yanked=False, advisory=advisory)
                self.assertEqual(code, 2)
                self.assertIn("## Errors (check failed)", out)
                self.assertIn("unparseable advisory range: example-crate 3.2.0", out)
                self.assertIn("GHSA-xxxx-xxxx-xxxx", out)

    def test_unparsed_osv_range_fails(self):
        no_repo = dict(EXAMPLE_ADVISORY, vulnerabilities=[])
        for events in ([], [{"introduced": "0"}, {"fixed": "unknown"}],
                       [{"introduced": "0"}, {"unexpected": "1.0.0"}],
                       [{"introduced": "0", "fixed": "1.0.0"}]):
            with self.subTest(events=events):
                code, out = self.run_checker("3.2.0", yanked=False, osv_hit=True,
                                             advisory=no_repo, detail=osv_detail(events))
                self.assertEqual(code, 2)
                self.assertIn("unparseable advisory range", out)
                self.assertIn("OSV RUSTSEC-2099-0001", out)

    def test_osv_querybatch_chunks_at_1000(self):
        pairs = [(f"crate-{i}", "1.0.0") for i in range(2001)]
        sizes = []

        def http(url, *, data=None, headers=None):
            queries = json.loads(data)["queries"]
            sizes.append(len(queries))
            return 200, {"results": [{} for _ in queries]}, {}

        with mock.patch.object(checker, "http", side_effect=http):
            self.assertEqual(checker.osv_query(pairs), {})
        self.assertEqual(sizes, [1000, 1000, 1])

    def audit_workflow(self, *args):
        lines = ["      - name: cargo audit", "        run: |",
                 "          # cargo audit --ignore RUSTSEC-2099-9999",
                 "          cargo audit \\"]
        for n, arg in enumerate(args):
            lines.append("                      " + arg + (" \\" if n + 1 < len(args) else ""))
        if not args:
            lines[2] = "          cargo audit"
            lines = lines[:3]
        return "\n".join(lines) + "\n"

    def test_cargo_audit_accepts_osv_and_repo_findings_by_alias(self):
        advisory = dict(EXAMPLE_ADVISORY, vulnerabilities=[EXAMPLE_ADVISORY["vulnerabilities"][0]])
        detail = osv_detail()
        detail["aliases"] = [EXAMPLE_ADVISORY["ghsa_id"]]
        workflow = self.audit_workflow("--ignore RUSTSEC-2099-0001")
        code, out = self.run_checker("3.1.0", yanked=False, osv_hit=True, advisory=advisory,
                                     detail=detail, workflow=workflow)
        self.assertEqual(code, 0, out)
        self.assertIn("## Accepted by cargo-audit: 2", out)
        self.assertNotIn("FAIL:", out)

        # The accepted ID can also be the other record's alias, from .cargo/audit.toml.
        detail = osv_detail()
        detail["aliases"] = ["RUSTSEC-2099-0002"]
        code, out = self.run_checker("3.2.0", yanked=False, osv_hit=True,
                                     advisory=dict(EXAMPLE_ADVISORY, vulnerabilities=[]), detail=detail,
                                     audit_config='[advisories]\nignore = ["RUSTSEC-2099-0002"]\n')
        self.assertEqual(code, 0, out)
        self.assertIn("## Accepted by cargo-audit: 1", out)

        # A commented-out ID does not accept anything.
        code, out = self.run_checker("3.2.0", yanked=False, osv_hit=True,
                                     advisory=dict(EXAMPLE_ADVISORY, vulnerabilities=[]),
                                     workflow="# cargo audit --ignore RUSTSEC-2099-0001\ncargo audit\n")
        self.assertEqual(code, 1, out)

    def test_unrelated_advisory_is_not_accepted_by_cargo_audit(self):
        code, out = self.run_checker("3.2.0", yanked=False, osv_hit=True,
                                     advisory=dict(EXAMPLE_ADVISORY, vulnerabilities=[]),
                                     workflow="cargo audit --ignore RUSTSEC-2099-0002\n")
        self.assertEqual(code, 1, out)
        self.assertIn("FAIL: 1 Critical/High advisories", out)

    def test_informational_rustsec_is_a_warning(self):
        no_repo = dict(EXAMPLE_ADVISORY, vulnerabilities=[])
        for category in ("unmaintained", "unsound", "notice"):
            for top_level in (False, True):
                with self.subTest(category=category, top_level=top_level):
                    detail = osv_detail()
                    target = detail if top_level else detail["affected"][0]
                    target["database_specific"] = {"informational": category}
                    code, out = self.run_checker("3.2.0", yanked=False, osv_hit=True,
                                                 advisory=no_repo, detail=detail)
                    self.assertEqual(code, 0, out)
                    self.assertIn("| Informational RustSec advisories | 1 |", out)

    def test_ghsa_and_repo_advisories_are_never_informational(self):
        c = checker.Crate("vendor/example-crate", "example-crate", "3.1.0", None)
        detail = osv_detail()
        detail["database_specific"] = {"informational": "unmaintained"}
        self.assertIsNone(checker.osv_informational(detail, c, "GHSA-yyyy-yyyy-yyyy"))
        detail["aliases"] = [EXAMPLE_ADVISORY["ghsa_id"]]
        advisory = dict(EXAMPLE_ADVISORY, vulnerabilities=[EXAMPLE_ADVISORY["vulnerabilities"][0]])
        code, out = self.run_checker("3.1.0", yanked=False, osv_hit=True, advisory=advisory, detail=detail)
        self.assertEqual(code, 1, out)
        self.assertIn("FAIL: 1 Critical/High advisories", out)
        self.assertIn("| Informational RustSec advisories | 1 |", out)

    def test_cargo_audit_deny_does_not_change_severity_policy(self):
        detail = osv_detail()
        detail["affected"][0]["database_specific"] = {"informational": "unmaintained"}
        code, out = self.run_checker("3.2.0", yanked=False, osv_hit=True,
                                     advisory=dict(EXAMPLE_ADVISORY, vulnerabilities=[]), detail=detail,
                                     workflow="cargo audit -D warnings\n")
        self.assertEqual(code, 0, out)

    def test_malformed_cargo_audit_configuration_fails(self):
        cases = [
            {"workflow": "jobs: {}\n"},
            {"workflow": "cargo audit --ignore\n"},
            {"workflow": "cargo audit --ignore '$DYNAMIC'\n"},
            {"workflow": 'cargo audit --ignore "RUSTSEC-2099-0001\n'},
            {"workflow": "cargo audit \\\n"},
            {"audit_config": "[advisories\nignore = []"},
            {"audit_config": "[other]\nx = 1\n"},
            {"audit_config": '[advisories]\nignore = "RUSTSEC-2099-0001"\n'},
            {"audit_config": "[advisories]\nignore = [1]\n"},
        ]
        for case in cases:
            with self.subTest(case=case), self.assertRaises(checker.SourceError):
                self.run_checker("3.2.0", **case)

    def test_missing_cargo_audit_files_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(checker.SourceError):
                checker.load_cargo_audit(root)

    def severity_run(self, detail=None, advisory=None):
        if advisory is not None:
            return self.run_checker("3.1.0", yanked=False, advisory=advisory)
        return self.run_checker("3.2.0", yanked=False, osv_hit=True,
                                advisory=dict(EXAMPLE_ADVISORY, vulnerabilities=[]), detail=detail)

    def test_high_cvss_vector_blocks(self):
        vector = "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H"
        detail = osv_detail()
        detail.pop("database_specific")
        detail["severity"] = [{"type": "CVSS_V3", "score": vector}]
        code, out = self.severity_run(detail=detail)
        self.assertEqual(code, 1, out)
        self.assertIn("high (OSV RUSTSEC-2099-0001", out)
        self.assertIn("7.5", out)

        advisory = dict(EXAMPLE_ADVISORY, cvss={"vector_string": vector})
        advisory.pop("severity")
        code, out = self.severity_run(advisory=advisory)
        self.assertEqual(code, 1, out)
        self.assertIn("7.5", out)

    def test_medium_cvss_vector_warns(self):
        vector = "CVSS:3.0/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:L/A:N"
        detail = osv_detail()
        detail.pop("database_specific")
        detail["severity"] = [{"type": "CVSS_V3", "score": vector}]
        code, out = self.severity_run(detail=detail)
        self.assertEqual(code, 0, out)
        self.assertIn("- Warning: example-crate", out)
        self.assertIn("5.3", out)
        advisory = dict(EXAMPLE_ADVISORY, cvss_severities={"cvss_v3": {"vector_string": vector}})
        advisory.pop("severity")
        code, out = self.severity_run(advisory=advisory)
        self.assertEqual(code, 0, out)
        self.assertNotIn("FAIL:", out)
        self.assertIn("- Warning: example-crate", out)

    def test_label_only_severity(self):
        for label, expected in (("CRITICAL", 1), ("HIGH", 1), ("MODERATE", 0), ("LOW", 0)):
            with self.subTest(label=label):
                detail = osv_detail()
                detail["database_specific"] = {"severity": label}
                code, out = self.severity_run(detail=detail)
                self.assertEqual(code, expected, out)
                code, out = self.severity_run(advisory=dict(EXAMPLE_ADVISORY, severity=label.lower()))
                self.assertEqual(code, expected, out)

    def test_no_severity_data_warns(self):
        detail = osv_detail()
        detail.pop("database_specific")
        code, out = self.severity_run(detail=detail)
        self.assertEqual(code, 0, out)
        self.assertEqual(out.splitlines()[0], "PASS: no Critical/High advisories")
        self.assertIn("unrated (no severity data)", out)
        self.assertIn("| Unrated advisories | 1 |", out)
        advisory = dict(EXAMPLE_ADVISORY)
        advisory.pop("severity")
        code, out = self.severity_run(advisory=advisory)
        self.assertEqual(code, 0, out)
        self.assertIn("unrated (no severity data)", out)

    def test_unparseable_cvss_vector_without_label_fails(self):
        for kind, vector in (("CVSS_V3", "garbage"),
                             ("CVSS_V3", "CVSS:3.1/AV:N/AC:L"),
                             ("CVSS_V3", "CVSS:3.1/AV:X/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H"),
                             ("CVSS_V3", "CVSS:3.1/AV:N/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H"),
                             ("CVSS_V4", "CVSS:4.0/AV:N")):
            with self.subTest(vector=vector):
                detail = osv_detail()
                detail.pop("database_specific")
                detail["severity"] = [{"type": kind, "score": vector}]
                code, out = self.severity_run(detail=detail)
                self.assertEqual(code, 2, out)
                self.assertTrue(out.startswith("ERROR: "), out)
                self.assertIn("unparseable CVSS vector", out.splitlines()[0])
                advisory = dict(EXAMPLE_ADVISORY, cvss={"vector_string": vector})
                advisory.pop("severity")
                code, out = self.severity_run(advisory=advisory)
                self.assertEqual(code, 2, out)
                self.assertIn("unparseable CVSS vector", out.splitlines()[0])

    def test_unparseable_cvss_vector_with_label_uses_label(self):
        for label, expected in (("LOW", 0), ("HIGH", 1)):
            with self.subTest(label=label):
                detail = osv_detail()
                detail["severity"] = [{"type": "CVSS_V3", "score": "garbage"}]
                detail["database_specific"] = {"severity": label}
                code, out = self.severity_run(detail=detail)
                self.assertEqual(code, expected, out)
                advisory = dict(EXAMPLE_ADVISORY, severity=label.lower(), cvss={"vector_string": "garbage"})
                code, out = self.severity_run(advisory=advisory)
                self.assertEqual(code, expected, out)

    def test_cvss_v4_uses_label_or_warns(self):
        vector = "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:N/VI:N/VA:H/SC:N/SI:N/SA:N"
        for label, expected in (("HIGH", 1), ("MODERATE", 0), (None, 0)):
            with self.subTest(label=label):
                detail = osv_detail()
                detail.pop("database_specific")
                detail["severity"] = [{"type": "CVSS_V4", "score": vector}]
                if label:
                    detail["database_specific"] = {"severity": label}
                code, out = self.severity_run(detail=detail)
                self.assertEqual(code, expected, out)

    def test_verdict_and_blocking_table_format(self):
        advisory = dict(EXAMPLE_ADVISORY, vulnerabilities=[EXAMPLE_ADVISORY["vulnerabilities"][0]])
        code, out = self.run_checker("3.1.0", yanked=True, advisory=advisory)
        self.assertEqual(code, 1, out)
        expected = "\n".join([
            "FAIL: 1 Critical/High advisories",
            "",
            "| Crate | Version | Advisory | Severity | Fixed version |",
            "|---|---|---|---|---|",
            "| example-crate | 3.1.0 | GHSA-xxxx-xxxx-xxxx | Critical | 3.2.0 |",
            "",
            "---",
        ])
        self.assertTrue(out.startswith(expected + "\n"), out)
        self.assertTrue(self.summary.startswith(expected + "\n"), self.summary)
        below = self.summary.split("\n---\n", 1)[1].lstrip()
        self.assertTrue(below.startswith("<details>\n<summary>"), below)
        self.assertLess(below.index("## Counts"), below.index("## Warnings:"))
        self.assertTrue(self.summary.endswith("</details>"), self.summary)

        code, out = self.run_checker("3.2.0", yanked=False, advisory=advisory)
        self.assertEqual(code, 0, out)
        for text in (out, self.summary):
            self.assertEqual(text.splitlines()[0], "PASS: no Critical/High advisories")
            self.assertNotIn("| Crate | Version | Advisory | Severity | Fixed version |", text)

    def test_tool_errors_start_with_error_line(self):
        advisory = dict(EXAMPLE_ADVISORY, vulnerabilities=[{
            "package": {"ecosystem": "rust", "name": "example-crate"},
            "vulnerable_version_range": "unknown", "patched_versions": ""}])
        code, out = self.run_checker("3.1.0", yanked=False, advisory=advisory)
        self.assertEqual(code, 2, out)
        self.assertTrue(out.startswith("ERROR: unparseable advisory range:"), out)

        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / "summary.md"
            out = io.StringIO()
            with mock.patch.object(checker, "run", side_effect=checker.SourceError("OSV: source unreachable")), \
                 mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}), \
                 contextlib.redirect_stdout(out):
                code = checker.main(["--root", tmp])
            self.assertEqual(code, 2)
            self.assertEqual(out.getvalue(), "ERROR: OSV: source unreachable\n")
            self.assertEqual(summary.read_text(), out.getvalue())

    def test_cvss_v3_base_scores(self):
        cases = [
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", 9.8),
            ("CVSS:3.0/AV:N/AC:L/PR:L/UI:N/S:C/C:L/I:L/A:N", 6.4),
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H", 10.0),
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N", 0.0),
            ("CVSS:3.1/AV:L/AC:H/PR:L/UI:N/S:U/C:L/I:N/A:N", 2.5),
        ]
        for vector, expected in cases:
            with self.subTest(vector=vector):
                self.assertEqual(checker.parse_cvss(vector), expected)

    def test_missing_severity_uses_alias_severity(self):
        detail = osv_detail()
        detail.pop("database_specific")
        detail["aliases"] = [EXAMPLE_ADVISORY["ghsa_id"]]
        advisory = dict(EXAMPLE_ADVISORY, severity="medium",
                        vulnerabilities=[EXAMPLE_ADVISORY["vulnerabilities"][0]])
        code, out = self.run_checker("3.1.0", yanked=False, osv_hit=True,
                                     detail=detail, advisory=advisory)
        self.assertEqual(code, 0, out)
        advisory["severity"] = "critical"
        code, out = self.run_checker("3.1.0", yanked=False, osv_hit=True,
                                     detail=detail, advisory=advisory)
        self.assertEqual(code, 1, out)
        self.assertIn("FAIL: 2 Critical/High advisories", out)


if __name__ == "__main__":
    unittest.main()
