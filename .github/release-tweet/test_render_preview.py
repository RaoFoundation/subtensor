import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SOURCE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("render_preview", SOURCE / "render-preview.py")
PREVIEW = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PREVIEW)


class RenderPreviewTest(unittest.TestCase):
    def test_escapes_text_and_linkifies_only_urls(self):
        page = PREVIEW.render([
            '<script>alert("x")</script> https://example.com/?a=1&b="two"',
            '<img src=x onerror=alert(1)>',
        ], title='Preview <unsafe>')
        self.assertEqual(page.count('<article class="tweet'), 2)
        self.assertNotIn("<script>", page)
        self.assertNotIn("<img src=x", page)
        self.assertIn("&lt;script&gt;", page)
        self.assertIn("Preview &lt;unsafe&gt;", page)
        self.assertIn('href="https://example.com/?a=1&amp;b=&quot;two&quot;"', page)
        self.assertNotIn("target=", page)
        self.assertIn('http-equiv="Content-Security-Policy"', page)

    def test_cards_labels_counts_and_reply_lines(self):
        page = PREVIEW.render(["First", "Second"])
        self.assertEqual(page.count('<article class="tweet'), 2)
        self.assertEqual(page.count('<div class="line"></div>'), 1)
        self.assertEqual(page.count('Replying to @bittensor'), 1)
        self.assertIn("Tweet 1 of 2", page)
        self.assertIn("Tweet 2 of 2", page)
        self.assertIn("5 / 280", page)

    def test_near_limit_and_over_limit_coloring(self):
        page = PREVIEW.render(["a" * 270, "a" * 281])
        self.assertIn('<span class="count warn">270 / 280</span>', page)
        self.assertIn('<span class="count over">281 / 280</span>', page)
        self.assertIn('<i class="over" style="width:100%">', page)
        self.assertIn("A tweet is over the limit", page)

    def test_cli_writes_nonempty_array_only(self):
        with tempfile.TemporaryDirectory() as tempdir:
            root = Path(tempdir)
            tweets = root / "tweets.json"
            output = root / "preview.html"
            tweets.write_text(json.dumps(["One", "Two"]))
            subprocess.run([
                sys.executable, str(SOURCE / "render-preview.py"),
                "--tweets", str(tweets), "--output", str(output),
            ], check=True, capture_output=True)
            self.assertEqual(output.read_text().count('<article class="tweet'), 2)
            tweets.write_text("[]")
            result = subprocess.run([
                sys.executable, str(SOURCE / "render-preview.py"),
                "--tweets", str(tweets), "--output", str(output),
            ], capture_output=True)
            self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
