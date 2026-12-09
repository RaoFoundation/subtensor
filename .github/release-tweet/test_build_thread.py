import importlib.util
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("build-thread.py")
SPEC = importlib.util.spec_from_file_location("build_thread", SCRIPT)
build_thread = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(build_thread)


class WeightedLengthTests(unittest.TestCase):
    def test_ascii(self):
        self.assertEqual(build_thread.weighted_length("hello"), 5)

    def test_urls_count_as_23(self):
        self.assertEqual(
            build_thread.weighted_length("see https://example.com/a/very/long/path?x=1 ok"),
            30,
        )

    def test_emoji_counts_as_two(self):
        self.assertEqual(build_thread.weighted_length("🚀"), 2)

    def test_nfc_normalization(self):
        self.assertEqual(build_thread.weighted_length("é"), 1)


class ThreadTests(unittest.TestCase):
    def render(self, template, **values):
        defaults = {
            "version": "v499",
            "spec_version": "499",
            "release_url": "https://example.com/release",
            "summary": "A summary.",
            "notes_url": "https://example.com/notes",
        }
        defaults.update(values)
        return build_thread.build_thread(template, defaults)

    def test_each_section_starts_a_new_tweet(self):
        template = "## 1. Announce\n\nOne.\n\n## 2. Explanation\n\nTwo.\n\n## 3. Notes\n\nThree."
        self.assertEqual(self.render(template), ["One.", "Two.", "Three."])

    def test_paragraphs_and_sentences_split(self):
        summary = "A" * 279 + ". Short."
        tweets = self.render("## 1. Test\n\n{{summary}}", summary=summary)
        self.assertEqual(tweets, ["A" * 279 + ".", "Short."])
        self.assertTrue(all(build_thread.weighted_length(t) <= 280 for t in tweets))

    def test_words_split_without_mid_url(self):
        url = "https://example.com/" + "a" * 350
        tweets = self.render("## 1. Test\n\n{{summary}}", summary=("word " * 70) + url)
        self.assertGreater(len(tweets), 1)
        self.assertIn(url, tweets[-1])
        self.assertEqual(build_thread.weighted_length(url), 23)

    def test_single_newlines_keep_every_line(self):
        tweets = self.render("## 1. Test\n\n{{summary}}", summary="First line\nSecond line.")
        self.assertEqual(tweets, ["First line Second line."])

    def test_too_long_token_fails(self):
        with self.assertRaisesRegex(ValueError, "single token"):
            self.render("## 1. Test\n\n{{summary}}", summary="a" * 281)

    def test_no_numbering_by_default(self):
        self.assertEqual(self.render("## 1. Test\n\nHello.")[0], "Hello.")

    def test_unknown_placeholder_fails(self):
        with self.assertRaisesRegex(ValueError, "unknown placeholders"):
            self.render("## 1. Test\n\n{{unknown}}")

    def test_maximum_tweet_count(self):
        summary = "\n\n".join(["word"] * 26)
        with self.assertRaisesRegex(ValueError, "maximum is 25"):
            self.render("## 1. Test\n\n{{summary}}", summary=summary)


if __name__ == "__main__":
    unittest.main()
