#!/usr/bin/env python3
"""Targeted unit tests for publish-ts-npm.cjs dist.integrity verification (H-1)."""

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


class PublishTsIntegrityTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.dist_dir = self.root / "dist"
        self.entries, self.sris = make_fixture_dist(self.dist_dir)
        self.first = self.entries[0]

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_publish(
        self, npm_bin: str | Path, *extra: str, env: dict[str, str] | None = None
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
                *extra,
            ],
            env=env,
            capture_output=True,
            text=True,
        )

    def test_skips_matching_integrity(self) -> None:
        log = self.root / "calls.log"
        meta = json.dumps(
            {
                "name": self.first["name"],
                "version": "0.1.0",
                "dist": {"integrity": self.sris[self.first["name"]]},
            }
        )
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

    def test_fails_closed_on_mismatch_or_missing_integrity(self) -> None:
        bad_sri = "sha512-" + base64.b64encode(b"\x00" * 64).decode("ascii")
        cases = (
            (
                "mismatch",
                json.dumps(
                    {"name": self.first["name"], "version": "0.1.0", "dist": {"integrity": bad_sri}}
                ),
                "mismatched dist.integrity",
            ),
            (
                "missing",
                json.dumps({"name": self.first["name"], "version": "0.1.0", "dist": {}}),
                "missing sha512 dist.integrity",
            ),
            ("bare_version", "0.1.0", "non-JSON"),
        )
        for label, payload, expected_err in cases:
            with self.subTest(label=label):
                mock = write_mock_npm(
                    self.root,
                    f"[ \"$1\" = \"view\" ] && {{ printf '%s\\n' '{payload}'; exit 0; }}\nexit 2\n",
                )
                res = self.run_publish(mock)
                self.assertNotEqual(res.returncode, 0)
                self.assertIn(expected_err, res.stderr)

    def test_publish_conflict_race_and_non_conflict_errors(self) -> None:
        state = self.root / "raced"
        match_meta = json.dumps(
            {
                "name": self.first["name"],
                "version": "0.1.0",
                "dist": {"integrity": self.sris[self.first["name"]]},
            }
        )
        bad_meta = json.dumps(
            {
                "name": self.first["name"],
                "version": "0.1.0",
                "dist": {"integrity": "sha512-" + base64.b64encode(b"\xff" * 64).decode("ascii")},
            }
        )
        for label, view_meta, pub_err, expect_ok in (
            (
                "race_match",
                match_meta,
                "npm error 403 You cannot publish over the previously published versions: 0.1.0.",
                True,
            ),
            ("race_mismatch", bad_meta, "npm error code EPUBLISHCONFLICT", False),
            (
                "auth_403",
                match_meta,
                "npm error 403 Forbidden - trusted publisher not configured",
                False,
            ),
        ):
            with self.subTest(label=label):
                state.unlink(missing_ok=True)
                mock = write_mock_npm(
                    self.root,
                    'if [ "$1" = "view" ]; then\n'
                    f'  if [ "$2" = "{self.first["name"]}@0.1.0" ] && [ -f "{state}" ]; then\n'
                    f"    printf '%s\\n' '{view_meta}'; exit 0\n"
                    "  fi\n"
                    '  echo "npm error code E404" >&2; exit 1\nfi\n'
                    'if [ "$1" = "publish" ]; then\n'
                    f'  if [[ "$2" == *"{self.first["filename"]}" ]]; then\n'
                    f'    touch "{state}"; echo "{pub_err}" >&2; exit 1\n'
                    "  fi\n"
                    "  exit 0\nfi\nexit 2\n",
                )
                res = self.run_publish(mock)
                if expect_ok:
                    self.assertEqual(res.returncode, 0, res.stderr)
                    self.assertIn(
                        "published concurrently with verified matching dist.integrity", res.stdout
                    )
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
                        "dist": {
                            "integrity": self.sris[e["name"]],
                            "tarball": f"http://127.0.0.1/{e['filename']}",
                        },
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
            env = dict(
                os.environ,
                npm_config_registry=f"http://127.0.0.1:{server.server_address[1]}",
                npm_config_fetch_retries="0",
            )
            ok = self.run_publish("npm", "--allow-old-npm", env=env)
            self.assertEqual(ok.returncode, 0, ok.stderr)
            self.assertEqual(ok.stdout.count("matching dist.integrity"), 5)

            docs[self.first["name"]]["versions"]["0.1.0"]["dist"]["integrity"] = (
                "sha512-" + base64.b64encode(b"\x11" * 64).decode("ascii")
            )
            self.assertNotEqual(self.run_publish("npm", "--allow-old-npm", env=env).returncode, 0)

            del docs[self.first["name"]]["versions"]["0.1.0"]["dist"]["integrity"]
            self.assertNotEqual(self.run_publish("npm", "--allow-old-npm", env=env).returncode, 0)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)


if __name__ == "__main__":
    unittest.main()
