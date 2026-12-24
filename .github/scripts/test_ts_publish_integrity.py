#!/usr/bin/env python3
"""Targeted unit tests for publish-ts-npm.cjs already-published provenance verification (H-02)."""

from __future__ import annotations

import base64
import hashlib
import http.server
import io
import json
import os
import stat
import subprocess
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path
from urllib.parse import unquote

SCRIPTS_DIR = Path(__file__).resolve().parent
PACKAGES = (
    "@bittensor/sdk-linux-x64-gnu",
    "@bittensor/sdk-linux-arm64-gnu",
    "@bittensor/sdk-darwin-arm64",
    "@bittensor/sdk-darwin-x64",
    "@bittensor/sdk",
)


def make_fixture_dist(dist_dir: Path, version: str = "0.1.0") -> tuple[list[dict], dict[str, str]]:
    dist_dir.mkdir(parents=True, exist_ok=True)
    entries, sris = [], {}
    for name in PACKAGES:
        slug = name.lstrip("@").replace("/", "-")
        filename = f"{slug}-{version}.tgz"
        pkg_json: dict = {"name": name, "version": version, "publishConfig": {"access": "public"}}
        if name == "@bittensor/sdk":
            pkg_json["optionalDependencies"] = {p: version for p in PACKAGES[:-1]}
        raw = json.dumps(pkg_json).encode()
        tgz = dist_dir / filename
        with tarfile.open(tgz, "w:gz") as tf:
            info = tarfile.TarInfo("package/package.json")
            info.size = len(raw)
            tf.addfile(info, io.BytesIO(raw))
        data = tgz.read_bytes()
        sris[name] = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode("ascii")
        entries.append(
            {
                "name": name,
                "version": version,
                "filename": filename,
                "sha256": hashlib.sha256(data).hexdigest(),
            }
        )
    (dist_dir / "manifest.json").write_text(
        json.dumps({"schema": 1, "version": version, "packages": entries})
    )
    return entries, sris


def write_mock_npm(root: Path, body: str) -> Path:
    mock = root / "mock-npm"
    header = (
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        '[ "$1" != "--version" ] || { echo "11.5.1"; exit 0; }\n'
    )
    mock.write_text(header + body)
    mock.chmod(mock.stat().st_mode | stat.S_IXUSR)
    return mock


def write_mock_check(root: Path, name: str, body: str) -> Path:
    mock = root / name
    mock.write_text("#!/usr/bin/env bash\nset -euo pipefail\n" + body)
    mock.chmod(mock.stat().st_mode | stat.S_IXUSR)
    return mock


class PublishTsIntegrityTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.dist_dir = self.root / "dist"
        self.entries, self.sris = make_fixture_dist(self.dist_dir)
        self.first = self.entries[0]
        self.other_sri = "sha512-" + base64.b64encode(b"\xab" * 64).decode("ascii")
        self.check_ok = write_mock_check(self.root, "check-ok", "exit 0\n")
        self.check_fail = write_mock_check(self.root, "check-fail", 'echo "bad provenance" >&2\nexit 1\n')

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_publish(
        self, npm_bin: str | Path, *extra: str, check_bin: str | Path | None = None, env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess:
        return subprocess.run(
            [
                "node",
                str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                "--dist-dir",
                str(self.dist_dir),
                "--expected-version",
                "0.1.0",
                "--npm-bin",
                str(npm_bin),
                "--check-bin",
                str(check_bin or self.check_ok),
                *extra,
            ],
            env=env,
            capture_output=True,
            text=True,
        )

    def test_skips_valid_provenance_when_tarball_differs(self) -> None:
        log = self.root / "calls.log"
        # Different dist.integrity simulates a non-reproducible native .node rebuild.
        meta = json.dumps({"name": self.first["name"], "version": "0.1.0", "dist": {"integrity": self.other_sri}})
        mock = write_mock_npm(
            self.root,
            f'echo "$*" >> "{log}"\n'
            'if [ "$1" = "view" ]; then\n'
            f'  if [ "$2" = "{self.first["name"]}@0.1.0" ]; then\n'
            f"    printf '%s\\n' '{meta}'; exit 0\n"
            "  fi\n"
            '  echo "npm error code E404" >&2; exit 1\nfi\n'
            '[ "$1" = "publish" ] && exit 0\nexit 2\n',
        )
        res = self.run_publish(mock)
        self.assertEqual(res.returncode, 0, res.stderr)
        publishes = [line for line in log.read_text().splitlines() if line.startswith("publish ")]
        self.assertEqual(len(publishes), 4)
        self.assertFalse(any(self.first["filename"] in line for line in publishes))

    def test_fails_closed_on_invalid_provenance_or_bad_metadata(self) -> None:
        valid_meta = json.dumps({"name": self.first["name"], "version": "0.1.0", "dist": {"integrity": self.other_sri}})
        for label, payload, check_bin, expected_err in (
            ("invalid_provenance", valid_meta, self.check_fail, "failed provenance verification"),
            ("bare_version", "0.1.0", self.check_ok, "non-JSON"),
        ):
            with self.subTest(label=label):
                mock = write_mock_npm(
                    self.root,
                    f"[ \"$1\" = \"view\" ] && {{ printf '%s\\n' '{payload}'; exit 0; }}\nexit 2\n",
                )
                res = self.run_publish(mock, check_bin=check_bin)
                self.assertNotEqual(res.returncode, 0)
                self.assertIn(expected_err, res.stderr)

    def test_publish_conflict_race_and_non_conflict_errors(self) -> None:
        state = self.root / "raced"
        raced_meta = json.dumps({"name": self.first["name"], "version": "0.1.0", "dist": {"integrity": self.other_sri}})
        for label, check_bin, pub_err, expect_ok in (
            ("race_valid", self.check_ok, "npm error 403 You cannot publish over the previously published versions: 0.1.0.", True),
            ("race_invalid", self.check_fail, "npm error code EPUBLISHCONFLICT", False),
            ("auth_403", self.check_ok, "npm error 403 Forbidden - trusted publisher not configured", False),
        ):
            with self.subTest(label=label):
                state.unlink(missing_ok=True)
                mock = write_mock_npm(
                    self.root,
                    'if [ "$1" = "view" ]; then\n'
                    f'  if [ "$2" = "{self.first["name"]}@0.1.0" ] && [ -f "{state}" ]; then\n'
                    f"    printf '%s\\n' '{raced_meta}'; exit 0\n"
                    "  fi\n"
                    '  echo "npm error code E404" >&2; exit 1\nfi\n'
                    'if [ "$1" = "publish" ]; then\n'
                    f'  if [[ "$2" == *"{self.first["filename"]}" ]]; then\n'
                    f'    touch "{state}"; echo "{pub_err}" >&2; exit 1\n'
                    "  fi\n"
                    "  exit 0\nfi\nexit 2\n",
                )
                res = self.run_publish(mock, check_bin=check_bin)
                if expect_ok:
                    self.assertEqual(res.returncode, 0, res.stderr)
                    self.assertIn("published concurrently with verified provenance", res.stdout)
                else:
                    self.assertNotEqual(res.returncode, 0)

    def test_real_npm_cli_against_local_registry(self) -> None:
        docs = {
            e["name"]: {
                "name": e["name"],
                "dist-tags": {"latest": "0.1.0"},
                "versions": {
                    "0.1.0": {
                        "name": e["name"],
                        "version": "0.1.0",
                        "dist": {"integrity": self.other_sri, "tarball": f"http://127.0.0.1/{e['filename']}"},
                    }
                },
            }
            for e in self.entries
        }

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                doc = docs.get(unquote(self.path.lstrip("/")))
                body = json.dumps(doc or {"error": "Not found"}).encode()
                self.send_response(200 if doc else 404)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_: object) -> None:
                return

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            env = dict(os.environ, npm_config_registry=f"http://127.0.0.1:{server.server_address[1]}", npm_config_fetch_retries="0")
            ok = self.run_publish("npm", "--allow-old-npm", env=env)
            self.assertEqual(ok.returncode, 0, ok.stderr)
            self.assertEqual(ok.stdout.count("verified provenance"), 5)

            bad = self.run_publish("npm", "--allow-old-npm", check_bin=self.check_fail, env=env)
            self.assertNotEqual(bad.returncode, 0)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)


    def test_strips_oidc_and_token_env_for_provenance_checker(self) -> None:
        leaked = self.root / "env-check.txt"
        inspector = write_mock_check(
            self.root,
            "inspect-env",
            f'printf "%s|%s|%s|%s\\n" "${{ACTIONS_ID_TOKEN_REQUEST_URL:-}}" "${{ACTIONS_ID_TOKEN_REQUEST_TOKEN:-}}" "${{NPM_TOKEN:-}}" "${{GITHUB_TOKEN:-}}" > "{leaked}"\nexit 0\n',
        )
        meta = json.dumps({"name": self.first["name"], "version": "0.1.0"})
        mock_npm = write_mock_npm(
            self.root,
            f'if [ "$1" = "view" ] && [ "$2" = "{self.first["name"]}@0.1.0" ]; then\n'
            f"  printf '%s\\n' '{meta}'; exit 0\n"
            'elif [ "$1" = "view" ]; then\n'
            '  echo "npm error code E404" >&2; exit 1\n'
            'elif [ "$1" = "publish" ]; then\n'
            '  exit 0\nfi\nexit 2\n',
        )
        env = dict(
            os.environ,
            ACTIONS_ID_TOKEN_REQUEST_URL="https://oidc.example/token",
            ACTIONS_ID_TOKEN_REQUEST_TOKEN="secret-oidc-token",
            NPM_TOKEN="secret-npm-token",
            GITHUB_TOKEN="secret-gh-token",
        )
        res = self.run_publish(mock_npm, check_bin=inspector, env=env)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(leaked.read_text().strip(), "|||")

    def test_conflict_race_retries_with_backoff_until_provenance_visible(self) -> None:
        counter = self.root / "view-count"
        raced_meta = json.dumps({"name": self.first["name"], "version": "0.1.0"})
        mock_npm = write_mock_npm(
            self.root,
            'if [ "$1" = "view" ]; then\n'
            f'  if [ "$2" = "{self.first["name"]}@0.1.0" ] && [ -f "{counter}" ]; then\n'
            f'    n=$(cat "{counter}")\n'
            f'    echo $((n + 1)) > "{counter}"\n'
            '    if [ "$n" -ge 2 ]; then\n'
            f"      printf '%s\\n' '{raced_meta}'; exit 0\n"
            '    fi\n'
            '  fi\n'
            '  echo "npm error code E404" >&2; exit 1\nfi\n'
            'if [ "$1" = "publish" ]; then\n'
            f'  if [[ "$2" == *"{self.first["filename"]}" ]]; then\n'
            f'    echo 0 > "{counter}"; echo "npm error code EPUBLISHCONFLICT" >&2; exit 1\n'
            '  fi\n'
            '  exit 0\nfi\nexit 2\n',
        )
        res = self.run_publish(mock_npm, "--conflict-retry-delay-ms", "1")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("published concurrently with verified provenance", res.stdout)

    def test_rejects_mismatched_git_head_on_expected_commit(self) -> None:
        commit_a = "a" * 40
        commit_b = "b" * 40
        dist2 = self.root / "dist-commit"
        dist2.mkdir()
        entries = []
        for name in PACKAGES:
            slug = name.lstrip("@").replace("/", "-")
            filename = f"{slug}-0.1.0.tgz"
            pkg_json: dict = {"name": name, "version": "0.1.0", "gitHead": commit_a, "publishConfig": {"access": "public"}}
            if name == "@bittensor/sdk":
                pkg_json["optionalDependencies"] = {p: "0.1.0" for p in PACKAGES[:-1]}
            raw = json.dumps(pkg_json).encode()
            tgz = dist2 / filename
            with tarfile.open(tgz, "w:gz") as tf:
                info = tarfile.TarInfo("package/package.json")
                info.size = len(raw)
                tf.addfile(info, io.BytesIO(raw))
            entries.append({"name": name, "version": "0.1.0", "filename": filename, "sha256": hashlib.sha256(tgz.read_bytes()).hexdigest()})
        (dist2 / "manifest.json").write_text(json.dumps({"schema": 1, "version": "0.1.0", "commit": commit_a, "packages": entries}))
        wrong_meta = json.dumps({"name": PACKAGES[0], "version": "0.1.0", "gitHead": commit_b})
        mock_npm = write_mock_npm(
            self.root,
            f'if [ "$1" = "view" ] && [ "$2" = "{PACKAGES[0]}@0.1.0" ]; then\n'
            f"  printf '%s\\n' '{wrong_meta}'; exit 0\n"
            'fi\necho "npm error code E404" >&2; exit 1\n',
        )
        res = subprocess.run(
            [
                "node",
                str(SCRIPTS_DIR / "publish-ts-npm.cjs"),
                "--dist-dir",
                str(dist2),
                "--expected-version",
                "0.1.0",
                "--expected-commit",
                commit_a,
                "--npm-bin",
                str(mock_npm),
                "--check-bin",
                str(self.check_ok),
            ],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("does not match expected commit", res.stderr)

if __name__ == "__main__":
    unittest.main()
