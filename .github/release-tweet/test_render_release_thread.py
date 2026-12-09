import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


SOURCE = Path(__file__).resolve().parent
SHA = "a" * 40


class RenderReleaseThreadTest(unittest.TestCase):
    def setUp(self):
        self.tempdir = tempfile.TemporaryDirectory()
        self.root = Path(self.tempdir.name)
        scripts = self.root / ".github/release-tweet"
        scripts.mkdir(parents=True)
        for name in ("build-thread.py", "template.md", "render-release-thread.sh"):
            shutil.copy(SOURCE / name, scripts / name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.gh_log = self.root / "gh-args.jsonl"
        self.git_log = self.root / "git-args.jsonl"
        self.write_mock("gh", """#!/usr/bin/env python3
import json, os, pathlib, sys
with open(os.environ['GH_LOG'], 'a') as f:
    f.write(json.dumps(sys.argv[1:]) + '\\n')
if '/git/ref/tags/' in sys.argv[2]:
    print(json.dumps({'object': {'type': 'commit', 'sha': 'a' * 40}}))
else:
    print(json.dumps(json.loads(os.environ['RELEASE_JSON'])))
""")
        self.write_mock("git", """#!/usr/bin/env python3
import json, os, sys
with open(os.environ['GIT_LOG'], 'a') as f:
    f.write(json.dumps(sys.argv[1:]) + '\\n')
if sys.argv[1] == 'show':
    print('{"summary": "Committed runtime summary."}')
""")
        self.release = {
            "tag_name": "v499",
            "target_commitish": SHA,
            "draft": False,
            "prerelease": False,
            "html_url": "https://github.com/RaoFoundation/subtensor/releases/tag/v499",
        }

    def tearDown(self):
        self.tempdir.cleanup()

    def write_mock(self, name, content):
        path = self.bin / name
        path.write_text(content)
        path.chmod(0o755)

    def render(self, expected_sha=None):
        env = os.environ.copy()
        env.update({
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "GH_TOKEN": "test-token",
            "GITHUB_REPOSITORY": "RaoFoundation/subtensor",
            "GH_LOG": str(self.gh_log),
            "GIT_LOG": str(self.git_log),
            "RELEASE_JSON": json.dumps(self.release),
        })
        env.pop("NOTES_URL", None)
        args = ["bash", str(self.root / ".github/release-tweet/render-release-thread.sh"), "499"]
        if expected_sha:
            args.append(expected_sha)
        return subprocess.run(args, cwd=self.root, env=env, capture_output=True, text=True)

    def test_dry_run_resolves_tag_and_renders_live_inputs(self):
        result = self.render()
        self.assertEqual(result.returncode, 0, result.stderr)
        tweets = json.loads((self.root / "tweets.json").read_text())
        self.assertIn("v499 (spec 499)", tweets[0])
        self.assertIn("Committed runtime summary.", "\n".join(tweets))
        self.assertIn("https://docs.bittensor.com/releases/v499-upgrade", "\n".join(tweets))
        calls = [json.loads(line)[1] for line in self.gh_log.read_text().splitlines()]
        self.assertEqual(calls, [
            "repos/RaoFoundation/subtensor/git/ref/tags/v499",
            "repos/RaoFoundation/subtensor/releases/tags/v499",
        ])
        self.assertEqual((self.root / "summary.txt").read_text().strip(), "Committed runtime summary.")

    def test_live_run_uses_expected_commit_without_resolving_moving_tag(self):
        result = self.render(SHA)
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line)[1] for line in self.gh_log.read_text().splitlines()]
        self.assertEqual(calls, ["repos/RaoFoundation/subtensor/releases/tags/v499"])

    def test_nonfinal_release_is_rejected_before_checkout(self):
        self.release["prerelease"] = True
        result = self.render()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.git_log.exists())

    def test_release_target_must_match_checked_commit(self):
        result = self.render("b" * 40)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.git_log.exists())




class RequireWorkerOriginTest(unittest.TestCase):
    def check(self, value):
        env = os.environ.copy()
        env["WORKER_URL"] = value
        return subprocess.run(
            ["bash", str(SOURCE / "require-worker-origin.sh")],
            env=env,
            capture_output=True,
            text=True,
        )

    def test_exact_documented_origin_is_accepted(self):
        self.assertEqual(
            self.check("https://bittensor-release-tweet.inti-gate.workers.dev").returncode,
            0,
        )

    def test_other_destinations_are_rejected_before_token_request(self):
        for value in (
            "",
            "http://bittensor-release-tweet.inti-gate.workers.dev",
            "https://example.com",
            "https://bittensor-release-tweet.inti-gate.workers.dev.example.com",
            "https://bittensor-release-tweet.inti-gate.workers.dev@example.com",
            "https://bittensor-release-tweet.inti-gate.workers.dev/other",
        ):
            with self.subTest(value=value):
                self.assertNotEqual(self.check(value).returncode, 0)


if __name__ == "__main__":
    unittest.main()
