#!/usr/bin/env python3
"""Unit tests for .github/scripts/check-vendored-advisories.py (all network mocked)."""

from __future__ import annotations

import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest
import urllib.error
from datetime import datetime, timedelta, timezone
from email.utils import format_datetime
from pathlib import Path
from unittest import mock

SCRIPT_PATH = Path(__file__).resolve().parent / "check-vendored-advisories.py"
SPEC = importlib.util.spec_from_file_location("check_vendored_advisories", SCRIPT_PATH)
MOD = importlib.util.module_from_spec(SPEC)
sys.modules["check_vendored_advisories"] = MOD
SPEC.loader.exec_module(MOD)


class SemverRangeTests(unittest.TestCase):
    def test_inclusive_triple_dot_and_double_dot_eq(self):
        # H-2: "..." and "..=" are inclusive; "..<" is exclusive.
        self.assertTrue(MOD.range_matches("0.2.0", "0.1.0...0.2.0"))
        self.assertTrue(MOD.range_matches("0.1.0", "0.1.0...0.2.0"))
        self.assertFalse(MOD.range_matches("0.2.1", "0.1.0...0.2.0"))
        self.assertFalse(MOD.range_matches("0.2.0", "0.1.0..<0.2.0"))
        self.assertTrue(MOD.range_matches("0.1.9", "0.1.0..<0.2.0"))

    def test_comma_mixed_operators_not_wrongly_anded(self):
        # H-3: mixed operator lists group pairs and OR disjoint clauses.
        self.assertTrue(MOD.range_matches("0.1.2", "< 0.1.5, >= 0.2.0, < 0.2.3"))
        self.assertTrue(MOD.range_matches("0.2.1", "< 0.1.5, >= 0.2.0, < 0.2.3"))
        self.assertFalse(MOD.range_matches("0.1.9", "< 0.1.5, >= 0.2.0, < 0.2.3"))
        self.assertTrue(MOD.range_matches("1.0.0", "= 1.0.0, >= 2.0.0, < 2.5.0"))
        self.assertTrue(MOD.range_matches("2.3.0", "= 1.0.0, >= 2.0.0, < 2.5.0"))
        self.assertFalse(MOD.range_matches("1.5.0", "= 1.0.0, >= 2.0.0, < 2.5.0"))
        self.assertTrue(MOD.range_matches("1.5.0", ">= 1.0.0, < 2.0.0"))
        self.assertFalse(MOD.range_matches("2.0.0", ">= 1.0.0, < 2.0.0"))
        self.assertTrue(MOD.range_matches("0.22.0", "<=0.21.0, ==0.22.0, ==0.23.0"))
        self.assertFalse(MOD.range_matches("0.43.0", "<=0.21.0, ==0.22.0, ==0.23.0"))

    def test_partial_versions_caret_tilde_and_trailing_plus(self):
        # H-4: partial versions, prerelease upper bounds, trailing +.
        self.assertTrue(MOD.range_matches("1.2.9", "<= 1.2"))
        self.assertFalse(MOD.range_matches("1.3.0-alpha.1", "<= 1.2"))
        self.assertFalse(MOD.range_matches("1.2.9", "> 1.2"))
        self.assertTrue(MOD.range_matches("1.3.0", "> 1.2"))
        self.assertTrue(MOD.range_matches("1.2.5", "= 1.2"))
        self.assertFalse(MOD.range_matches("1.3.0", "= 1.2"))
        self.assertTrue(MOD.range_matches("1.9.9", "^1.2.3"))
        self.assertFalse(MOD.range_matches("2.0.0-alpha.1", "^1.2.3"))
        self.assertTrue(MOD.range_matches("0.2.9", "^0.2.3"))
        self.assertFalse(MOD.range_matches("0.3.0-alpha.1", "^0.2.3"))
        self.assertTrue(MOD.range_matches("1.2.9", "~1.2.3"))
        self.assertFalse(MOD.range_matches("1.3.0-alpha.1", "~1.2.3"))
        self.assertTrue(MOD.range_matches("1.2.3", "1.2.3+"))
        self.assertTrue(MOD.range_matches("2.0.0", "1.2.3+"))
        self.assertFalse(MOD.range_matches("1.2.2", "1.2.3+"))
        self.assertTrue(MOD.range_matches("1.2.3", "= 1.2.3+build.1"))


class UrlAndHttpTests(unittest.TestCase):
    def test_github_repo_anchored(self):
        # L-1: reject lookalike hosts.
        self.assertEqual(MOD.github_repo("https://github.com/org/repo.git"), "org/repo")
        self.assertEqual(MOD.github_repo("git@github.com:org/repo.git"), "org/repo")
        self.assertIsNone(MOD.github_repo("https://evilgithub.com/org/repo"))
        self.assertIsNone(MOD.github_repo("https://github.com.evil.example/org/repo"))

    def test_retry_after_http_date_and_seconds(self):
        # L-5: handle both numeric seconds and HTTP-date.
        self.assertEqual(MOD.parse_retry_after("12"), 12.0)
        future = datetime.now(timezone.utc) + timedelta(seconds=15)
        parsed = MOD.parse_retry_after(format_datetime(future, usegmt=True))
        self.assertIsNotNone(parsed)
        self.assertGreaterEqual(parsed, 1.0)
        self.assertLessEqual(parsed, 60.0)
        self.assertIsNone(MOD.parse_retry_after("not-a-date"))

    def test_next_link_rfc8288(self):
        # M-2: RFC 8288 Link header parsing.
        hdr = '<https://api.github.com/repos/o/r/security-advisories?page=2>; foo="bar"; rel=next, <https://example.com>; rel="last"'
        self.assertEqual(MOD._next_link(hdr), "https://api.github.com/repos/o/r/security-advisories?page=2")
        self.assertIsNone(MOD._next_link('<https://example.com>; rel="prev"'))

    def test_403_rate_limit_not_treated_as_unauth_fallback(self):
        # M-1: 403 rate limit must not fall back to unauthenticated requests.
        err = MOD.HttpError("https://api.github.com/x", 403, "HTTP 403",
                            headers={"X-RateLimit-Remaining": "0"}, body="API rate limit exceeded")
        with mock.patch.dict(os.environ, {"GITHUB_TOKEN": "tok"}):
            with mock.patch.object(MOD, "_fetch_repo_advisories", side_effect=err) as fn:
                with self.assertRaises(MOD.HttpError):
                    MOD.fetch_repo_advisories("org/repo")
                self.assertEqual(fn.call_count, 1)

    def test_missing_vulnerabilities_key_raises(self):
        # M-2: missing vulnerabilities key must raise SourceError, not default to [].
        with mock.patch.object(MOD, "http", return_value=(200, [{"ghsa_id": "GHSA-2222-3333-4444", "state": "published"}], {})):
            with self.assertRaises(MOD.SourceError):
                MOD._fetch_repo_advisories("org/repo", {})


class OsvAndSparseIndexTests(unittest.TestCase):
    def test_osv_querybatch_pagination_and_validation(self):
        # H-7: next_page_token goes back to /v1/querybatch, not /v1/query.
        calls = []
        def fake_http(url, *, data=None, headers=None, **kw):
            calls.append((url, json.loads(data.decode())))
            if len(calls) == 1:
                return 200, {"results": [{"vulns": [{"id": "GHSA-2222-3333-4444"}], "next_page_token": "tok2"}]}, {}
            return 200, {"results": [{"vulns": [{"id": "RUSTSEC-2099-0001"}]}]}, {}

        with mock.patch.object(MOD, "http", side_effect=fake_http):
            res = MOD.osv_query([("example-crate", "1.0.0")])
        self.assertEqual(res, {("example-crate", "1.0.0"): ["GHSA-2222-3333-4444", "RUSTSEC-2099-0001"]})
        self.assertEqual(len(calls), 2)
        self.assertTrue(calls[1][0].endswith("/v1/querybatch"))
        self.assertEqual(calls[1][1]["queries"][0]["page_token"], "tok2")

    def test_osv_fixed_filters_by_ecosystem(self):
        # M-3: ignore non-crates.io affected entries.
        detail = {
            "affected": [
                {"package": {"name": "example-crate", "ecosystem": "PyPI"},
                 "ranges": [{"type": "ECOSYSTEM", "events": [{"fixed": "9.9.9"}]}]},
                {"package": {"name": "example-crate", "ecosystem": "crates.io"},
                 "ranges": [{"type": "SEMVER", "events": [{"fixed": "1.2.4"}]}]},
            ]
        }
        self.assertEqual(MOD.osv_fixed(detail, "example-crate"), "1.2.4")

    def test_sparse_index_yanked_and_non_bool_rejected(self):
        # C-2, L-2, M-6: sparse index paths, 404 -> not-published, strict bool check.
        self.assertEqual(MOD.sparse_index_path("a"), "1/a")
        self.assertEqual(MOD.sparse_index_path("ab"), "2/ab")
        self.assertEqual(MOD.sparse_index_path("abc"), "3/a/abc")
        self.assertEqual(MOD.sparse_index_path("example-crate"), "ex/am/example-crate")

        def fake_http(url, *, allow_404=False, parse_json=True, **kw):
            if url.endswith("/ex/am/example-crate"):
                body = (
                    json.dumps({"name": "example-crate", "vers": "1.0.0", "yanked": True}) + "\n"
                    + json.dumps({"name": "example-crate", "vers": "1.0.1", "yanked": False}) + "\n"
                )
                return 200, body, {}
            return 404, None, {}

        with mock.patch.object(MOD, "http", side_effect=fake_http):
            st = MOD.crates_io_status([
                ("example-crate", "1.0.0"),
                ("example-crate", "1.0.1"),
                ("private-crate", "0.1.0"),
            ])
        self.assertEqual(st[("example-crate", "1.0.0")], "yanked")
        self.assertEqual(st[("example-crate", "1.0.1")], "ok")
        self.assertEqual(st[("private-crate", "0.1.0")], "not-published")

        with mock.patch.object(MOD, "http", return_value=(200, json.dumps({"vers": "1.0.0", "yanked": "yes"}), {})):
            with self.assertRaises(MOD.SourceError):
                MOD.crates_io_status([("example-crate", "1.0.0")])


class EnumerationAndWorkspaceTests(unittest.TestCase):
    def test_workspace_repo_fallback_and_no_symlink_traversal(self):
        # H-5, M-6, L-3: workspace repository fallback + skip symlinks.
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            ws = root / "vendor" / "upstream-ws"
            sub = ws / "crates" / "inner-crate"
            sub.mkdir(parents=True)
            (ws / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/*"]\n'
                '[workspace.package]\nversion = "0.5.0"\nrepository = "https://github.com/org/upstream-ws"\n',
                encoding="utf-8",
            )
            (sub / "Cargo.toml").write_text(
                '[package]\nname = "inner-crate"\nversion.workspace = true\n',
                encoding="utf-8",
            )
            outside = root / "outside-crate"
            outside.mkdir()
            (outside / "Cargo.toml").write_text(
                '[package]\nname = "evil-symlink"\nversion = "1.0.0"\n',
                encoding="utf-8",
            )
            os.symlink(outside, root / "vendor" / "linked-crate")

            crates = MOD.enumerate_crates(root)
            self.assertEqual(len(crates), 1)
            self.assertEqual(crates[0].name, "inner-crate")
            self.assertEqual(crates[0].version, "0.5.0")
            self.assertEqual(crates[0].repo, "org/upstream-ws")


class AuditorAndPipelineTests(unittest.TestCase):
    def test_dedupe_candidates_and_cargo_audit_sync(self):
        c1 = MOD.Crate("vendor/example", "example-crate", "1.0.0", "org/example")
        c2 = MOD.Crate("Cargo.lock", "example-crate", "1.0.0", None)
        h1 = MOD.RawHit(c1, "repo advisory (org/example)", "GHSA-2222-3333-4444", "sum1", "det1", "1.0.1",
                        aliases={"CVE-2099-0001"}, upstream_severity=["repo_label=medium", "cvss_v4=8.7 (CVSS:4.0/...)"])
        h2 = MOD.RawHit(c2, "OSV", "RUSTSEC-2099-0001", "sum2", "det2", "1.0.1",
                        aliases={"GHSA-2222-3333-4444"}, upstream_severity=["CVSS_V4=CVSS:4.0/..."])
        cands = MOD.dedupe_candidates([h1, h2], accepted={"RUSTSEC-2099-0001"})
        self.assertEqual(len(cands), 1)
        self.assertEqual(cands[0].advisory, "GHSA-2222-3333-4444")
        self.assertEqual(cands[0].crate.path, "vendor/example")
        self.assertEqual(cands[0].cargo_audit_id, "RUSTSEC-2099-0001")
        self.assertIn("cvss_v4=8.7 (CVSS:4.0/...)", cands[0].upstream_severity)

    def test_dependency_path_classification(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["runtime", "node", "sdk/py"]\n', encoding="utf-8"
            )
            for rel, pkg, dep_sec in [
                ("runtime", "subtensor-runtime", '[dependencies]\nexample-crate = "1.0"\n'),
                ("node", "node-subtensor", '[build-dependencies]\nbuild-helper = "1.0"\n'),
                ("sdk/py", "subtensor-sdk", '[dependencies]\nexample-crate = "1.0"\n'),
            ]:
                (root / rel).mkdir(parents=True)
                (root / rel / "Cargo.toml").write_text(
                    f'[package]\nname = "{pkg}"\nversion = "0.1.0"\n{dep_sec}', encoding="utf-8"
                )
            lock_pkgs = [
                {"name": "subtensor-runtime", "version": "0.1.0", "dependencies": ["example-crate 1.0.0"]},
                {"name": "node-subtensor", "version": "0.1.0", "dependencies": ["build-helper 1.0.0"]},
                {"name": "subtensor-sdk", "version": "0.1.0", "dependencies": ["example-crate 1.0.0"]},
                {"name": "build-helper", "version": "1.0.0", "dependencies": ["leaf-build 0.2.0"]},
                {"name": "example-crate", "version": "1.0.0"},
                {"name": "leaf-build", "version": "0.2.0"},
            ]
            ctx = MOD.RepoContext(root, lock_pkgs)
            p_ex = ctx.dependency_paths("example-crate", "1.0.0")
            roles = {p["role"] for p in p_ex}
            self.assertEqual(roles, {"runtime wasm", "SDK"})
            p_leaf = ctx.dependency_paths("leaf-build", "0.2.0")
            self.assertEqual(p_leaf[0]["role"], "build-dep")

    def test_cache_key_and_verdict_validation_fail_closed(self):
        c = MOD.Crate("Cargo.lock", "example-crate", "1.0.0", None)
        cand = MOD.Candidate(c, "GHSA-2222-3333-4444", ["GHSA-2222-3333-4444"], ["OSV"], "s", "d", "1.0.1", [], {})
        k1 = MOD.cache_key(cand, "gpt-6.3-astra", "v1")
        k2 = MOD.cache_key(cand, "gpt-6.3-astra", "v2")
        self.assertNotEqual(k1, k2)

        good = MOD.validate_verdict({
            "verdict": "blocking",
            "severity_for_subtensor": "high",
            "reachable": "unknown",
            "rationale": "Reachability cannot be ruled out and impact is high.",
            "evidence": ["runtime/Cargo.toml:10"],
        })
        self.assertEqual(good["verdict"], "blocking")

        with self.assertRaises(MOD.AuditorError):
            MOD.validate_verdict({
                "verdict": "non_blocking",
                "severity_for_subtensor": "critical",
                "reachable": "unknown",
                "rationale": "Should have been blocking.",
                "evidence": [],
            })
        with self.assertRaises(MOD.AuditorError):
            MOD.validate_verdict({"verdict": "blocking"})

    def _fixture(self, root: Path):
        (root / ".github" / "workflows").mkdir(parents=True)
        (root / ".cargo").mkdir()
        (root / ".github" / "workflows" / "cargo-audit.yml").write_text(
            "      - run: cargo audit --ignore RUSTSEC-2099-9999\n", encoding="utf-8"
        )
        (root / ".cargo" / "audit.toml").write_text("[advisories]\nignore = []\n", encoding="utf-8")
        (root / "Cargo.toml").write_text('[workspace]\nmembers = []\n', encoding="utf-8")
        (root / "Cargo.lock").write_text(
            '[[package]]\nname = "example-crate"\nversion = "1.0.0"\n', encoding="utf-8"
        )

    def _detail(self, adv_id: str) -> dict:
        return {
            "id": adv_id,
            "summary": "Example bug",
            "details": "Details",
            "affected": [{
                "package": {"name": "example-crate", "ecosystem": "crates.io"},
                "ranges": [{"type": "SEMVER", "events": [{"introduced": "0"}, {"fixed": "1.0.1"}]}],
            }],
        }

    def _run_mocked(self, root: Path, ids: list[str], env_extra: dict | None = None) -> tuple[int, str]:
        details = {i: self._detail(i) for i in ids}
        buf = io.StringIO()
        env = {k: v for k, v in os.environ.items()
               if k not in ("OPENAI_API_KEY", "GITHUB_STEP_SUMMARY", "ADVISORY_AUDITOR_NO_KEY")}
        env.update(env_extra or {})
        with mock.patch.dict(os.environ, env, clear=True):
            with mock.patch.object(MOD, "osv_query", return_value={("example-crate", "1.0.0"): ids}):
                with mock.patch.object(MOD, "osv_details", return_value=details):
                    with mock.patch.object(MOD, "crates_io_status", return_value={}):
                        with mock.patch.object(MOD, "call_llm_auditor", side_effect=AssertionError("LLM must not be called")):
                            with mock.patch("sys.stdout", buf):
                                rc = MOD.run(root, cache_dir=root / ".cache")
        return rc, buf.getvalue()

    def _cache_verdict(self, root: Path, adv_id: str, verdict: str, severity: str, reachable: str):
        crate = MOD.Crate("Cargo.lock", "example-crate", "1.0.0", None)
        cand = MOD.Candidate(crate, adv_id, [adv_id], ["OSV"], "s", "d", "1.0.1", [], {})
        cache = root / ".cache"
        cache.mkdir(exist_ok=True)
        (cache / f"{MOD.cache_key(cand, MOD.DEFAULT_MODEL)}.json").write_text(json.dumps({
            "verdict": verdict, "severity_for_subtensor": severity, "reachable": reachable,
            "rationale": "Cached verdict.", "evidence": [],
        }), encoding="utf-8")
        return cache / f"{MOD.cache_key(cand, MOD.DEFAULT_MODEL)}.json"

    def test_no_key_all_cached_uses_cached_verdicts(self):
        for verdict, severity, reachable, rc, first in [
            ("blocking", "high", "yes", 1, "FAIL: 1 blocking advisories"),
            ("non_blocking", "low", "no", 0, "PASS: no blocking advisories"),
        ]:
            with self.subTest(verdict=verdict):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    self._fixture(root)
                    self._cache_verdict(root, "GHSA-2222-3333-4444", verdict, severity, reachable)
                    code, out = self._run_mocked(root, ["GHSA-2222-3333-4444"],
                                                 {"OPENAI_API_KEY": "present", "ADVISORY_AUDITOR_NO_KEY": "1"})
                    self.assertEqual(code, rc, out)
                    self.assertEqual(out.splitlines()[0], first)
                    self.assertIn("| Auditor cache hits / misses | 1 / 0 |", out)

    def test_no_key_uncached_candidate_needs_maintainer_rerun(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self._fixture(root)
            self._cache_verdict(root, "GHSA-2222-3333-4444", "blocking", "high", "yes")
            code, out = self._run_mocked(root, ["GHSA-2222-3333-4444", "GHSA-5555-6666-7777"])
            self.assertEqual(code, 3, out)
            lines = out.splitlines()
            self.assertEqual(lines[0], "NEEDS MAINTAINER RE-RUN: 1 uncached candidate(s) and OPENAI_API_KEY unavailable")
            self.assertIn("example-crate 1.0.0 (Cargo.lock): GHSA-5555-6666-7777", out)
            self.assertIn("| example-crate | 1.0.0 | GHSA-2222-3333-4444 |", out)
            self.assertIn("::error::NEEDS MAINTAINER RE-RUN", out)
            self.assertNotIn("ERROR:", lines[0])

    def test_corrupt_or_mismatched_cache_fails_closed(self):
        for content in ["{not json", json.dumps({"verdict": "maybe"}), json.dumps(["blocking"])]:
            with self.subTest(content=content):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    self._fixture(root)
                    cfile = self._cache_verdict(root, "GHSA-2222-3333-4444", "blocking", "high", "yes")
                    cfile.write_text(content, encoding="utf-8")
                    code, out = self._run_mocked(root, ["GHSA-2222-3333-4444"], {"OPENAI_API_KEY": "present"})
                    self.assertEqual(code, 2, out)
                    self.assertTrue(out.splitlines()[0].startswith("ERROR: auditor corrupt cached verdict"), out)

    def test_report_format_and_yanked_warning(self):
        c1 = MOD.Crate("vendor/example", "example-crate", "1.0.0", "org/example")
        cand_b = MOD.Candidate(
            c1, "GHSA-2222-3333-4444", ["GHSA-2222-3333-4444"], ["OSV"], "s", "d", "1.0.1", [], {},
            verdict={"verdict": "blocking", "severity_for_subtensor": "critical", "reachable": "yes",
                     "rationale": "Reachable in runtime.", "evidence": ["runtime/Cargo.toml:5"]},
        )
        cand_nb = MOD.Candidate(
            c1, "GHSA-5555-6666-7777", ["GHSA-5555-6666-7777"], ["OSV"], "s", "d", "1.0.1", [], {},
            verdict={"verdict": "non_blocking", "severity_for_subtensor": "none", "reachable": "no",
                     "rationale": "Feature disabled.", "evidence": ["node/Cargo.toml:9"]},
        )
        report = MOD.build_report([c1], [cand_b, cand_nb], [], [], [], [c1], 1, [], 1, 1)
        lines = report.splitlines()
        self.assertEqual(lines[0], "FAIL: 1 blocking advisories")
        self.assertIn("| Crate | Version | Advisory | Severity for subtensor | Rationale | Evidence |", report)
        self.assertIn(MOD.DIVIDER, lines)
        self.assertIn("yanked on crates.io", report)


if __name__ == "__main__":
    unittest.main()
