#!/usr/bin/env python3
"""Render the release thread template and split it into X-sized tweets."""

import argparse
import json
import re
import sys
import unicodedata
from pathlib import Path

URL_RE = re.compile(r"https?://\S+")
URL_WEIGHT = 23
MAX_TWEET_WEIGHT = 280
MAX_THREAD_TWEETS = 25


def weight(codepoint):
    return (
        1
        if 0 <= codepoint <= 4351
        or 8192 <= codepoint <= 8205
        or 8208 <= codepoint <= 8223
        or 8242 <= codepoint <= 8247
        else 2
    )


def weighted_length(text):
    total = 0

    def _count_url(_):
        nonlocal total
        total += URL_WEIGHT
        return ""

    stripped = URL_RE.sub(_count_url, text)
    for char in unicodedata.normalize("NFC", stripped):
        total += weight(ord(char))
    return total


def fit_words(sentence):
    tokens = re.findall(r"https?://\S+|\S+", sentence)
    tweets = []
    current = ""
    for token in tokens:
        if weighted_length(token) > MAX_TWEET_WEIGHT:
            raise ValueError(f"a single token exceeds 280 X-weighted characters: {token}")
        candidate = f"{current} {token}".strip()
        if weighted_length(candidate) <= MAX_TWEET_WEIGHT:
            current = candidate
        else:
            tweets.append(current)
            current = token
    if current:
        tweets.append(current)
    return tweets


def fit_paragraph(paragraph):
    """Fit text at sentence, then word boundaries; URLs are atomic tokens."""
    # A single newline is just a wrapped line; keep its text instead of dropping unpunctuated lines.
    paragraph = re.sub(r"\s*\n\s*", " ", paragraph)
    sentences = re.findall(r"\S.*?(?:[.!?](?=\s|$)|$)", paragraph)
    tweets = []
    current = ""
    for sentence in sentences:
        if weighted_length(sentence) > MAX_TWEET_WEIGHT:
            if current:
                tweets.append(current)
                current = ""
            tweets.extend(fit_words(sentence))
        elif weighted_length(f"{current} {sentence}".strip()) <= MAX_TWEET_WEIGHT:
            current = f"{current} {sentence}".strip()
        else:
            tweets.append(current)
            current = sentence
    if current:
        tweets.append(current)
    return tweets


def render_section(section):
    tweets = []
    for paragraph in re.split(r"\n\s*\n", section.strip()):
        if paragraph.strip():
            tweets.extend(fit_paragraph(paragraph.strip()))
    return tweets


def build_thread(template, values):
    missing = sorted({key for key in values if values[key] is None})
    if missing:
        raise ValueError(f"missing values: {', '.join(missing)}")
    rendered = template
    for key, value in values.items():
        rendered = rendered.replace("{{" + key + "}}", str(value or ""))
    unresolved = re.findall(r"{{[^}]+}}", rendered)
    if unresolved:
        raise ValueError(f"unknown placeholders: {', '.join(unresolved)}")
    parts = re.split(r"(?m)^##\s+", rendered)
    tweets = []
    for part in parts:
        if not part.strip():
            continue
        _, _, body = part.partition("\n")
        tweets.extend(render_section(body))
    if not tweets:
        raise ValueError("the rendered thread is empty")
    if len(tweets) > MAX_THREAD_TWEETS:
        raise ValueError(f"thread has {len(tweets)} tweets; maximum is {MAX_THREAD_TWEETS}")
    return tweets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--template", type=Path, default=Path(__file__).with_name("template.md"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--spec-version", default="")
    parser.add_argument("--release-url", required=True)
    parser.add_argument("--summary-file", type=Path, required=True)
    parser.add_argument("--notes-url", default="")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    values = {
        "version": args.version,
        "spec_version": args.spec_version,
        "release_url": args.release_url,
        "summary": args.summary_file.read_text(encoding="utf-8").strip(),
        "notes_url": args.notes_url,
    }
    tweets = build_thread(args.template.read_text(encoding="utf-8"), values)
    payload = json.dumps(tweets, ensure_ascii=False, indent=2) + "\n"
    if args.output:
        args.output.write_text(payload, encoding="utf-8")
    else:
        sys.stdout.write(payload)


if __name__ == "__main__":
    main()
