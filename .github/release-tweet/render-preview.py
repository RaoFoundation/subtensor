#!/usr/bin/env python3
"""Render tweet JSON as a self-contained, X-styled static HTML preview."""
import argparse
import html
import importlib.util
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("build_thread", HERE / "build-thread.py")
_build = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_build)
weighted_length = _build.weighted_length

LIMIT = 280
URL_RE = re.compile(r"https?://[^\s]+")

CSS = """
:root{color-scheme:dark}
*{box-sizing:border-box}
body{margin:0;background:#000;color:#e7e9ea;font:15px/1.4 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Helvetica,Arial,sans-serif}
main{max-width:600px;margin:0 auto;border-left:1px solid #2f3336;border-right:1px solid #2f3336;min-height:100vh}
header.banner{padding:16px;border-bottom:1px solid #2f3336}
header.banner h1{margin:0;font-size:20px}
header.banner p{margin:4px 0 0;color:#71767b;font-size:13px}
.tag{display:inline-block;margin-left:6px;padding:1px 8px;border-radius:9999px;background:#1d9bf0;color:#fff;font-size:12px;vertical-align:middle}
.tweet{display:flex;gap:12px;padding:12px 16px 0;border-bottom:1px solid #2f3336}
.tweet.last{padding-bottom:12px}
.rail{display:flex;flex-direction:column;align-items:center;flex:none}
.avatar{width:40px;height:40px;border-radius:50%;background:#fff;color:#000;display:flex;align-items:center;justify-content:center;font-weight:800;font-size:20px;flex:none}
.line{width:2px;flex:1;background:#333639;margin-top:4px}
.body{flex:1;min-width:0;padding-bottom:12px}
.who{display:flex;gap:4px;align-items:baseline;flex-wrap:wrap}
.who b{color:#e7e9ea}.who span{color:#71767b}
.text{margin:2px 0 0;white-space:pre-wrap;overflow-wrap:anywhere;font-size:15px}
.text a{color:#1d9bf0;text-decoration:none}
.reply{color:#71767b;font-size:13px;margin-top:2px}
.meta{display:flex;justify-content:space-between;align-items:center;margin-top:10px;color:#71767b;font-size:13px}
.count{font-variant-numeric:tabular-nums;padding:1px 8px;border-radius:9999px;border:1px solid #2f3336}
.count.warn{color:#ffd400;border-color:#ffd400}
.count.over{color:#f4212e;border-color:#f4212e;font-weight:700}
.bar{height:3px;background:#2f3336;border-radius:2px;margin-top:6px;overflow:hidden}
.bar i{display:block;height:100%;background:#1d9bf0}
.bar i.warn{background:#ffd400}.bar i.over{background:#f4212e}
footer{padding:16px;color:#71767b;font-size:13px}
"""


def linkify(text):
    out, last = [], 0
    for match in URL_RE.finditer(text):
        out.append(html.escape(text[last:match.start()]))
        url = match.group(0)
        out.append('<a href="%s" rel="noopener noreferrer">%s</a>' % (
            html.escape(url, quote=True), html.escape(url)))
        last = match.end()
    out.append(html.escape(text[last:]))
    return "".join(out)


def render(tweets, title="Release thread preview", handle="bittensor", name="Bittensor"):
    cards = []
    over_any = False
    total = len(tweets)
    for i, text in enumerate(tweets):
        count = weighted_length(text)
        cls = "over" if count > LIMIT else "warn" if count > LIMIT - 20 else ""
        over_any = over_any or count > LIMIT
        pct = min(100, round(100 * count / LIMIT))
        is_last = i == total - 1
        cards.append(
            '<article class="tweet%s">'
            '<div class="rail"><div class="avatar">τ</div>%s</div>'
            '<div class="body">'
            '<div class="who"><b>%s</b><span>@%s · now</span></div>%s'
            '<p class="text">%s</p>'
            '<div class="bar"><i class="%s" style="width:%d%%"></i></div>'
            '<div class="meta"><span>Tweet %d of %d</span><span class="count %s">%d / %d</span></div>'
            "</div></article>" % (
                " last" if is_last else "",
                "" if is_last else '<div class="line"></div>',
                html.escape(name), html.escape(handle),
                "" if i == 0 else '<div class="reply">Replying to @%s</div>' % html.escape(handle),
                linkify(text), cls, pct, i + 1, total, cls, count, LIMIT,
            )
        )
    status = "A tweet is over the limit" if over_any else "All tweets fit"
    return (
        '<!doctype html><html lang="en"><head><meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width,initial-scale=1">'
        '<meta name="robots" content="noindex">'
        '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\'; base-uri \'none\'; form-action \'none\'">'
        "<title>%s</title><style>%s</style></head><body><main>"
        '<header class="banner"><h1>%s<span class="tag">preview</span></h1>'
        "<p>%d tweets as a reply chain from @%s. %s. Nothing has been posted.</p></header>%s"
        "<footer>Each URL counts as 23 characters, as on X. Edit .github/release-tweet/template.md to change the wording.</footer>"
        "</main></body></html>"
    ) % (html.escape(title), CSS, html.escape(title), total, html.escape(handle), status, "".join(cards))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tweets", type=Path, required=True, help="JSON array of tweet strings")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--title", default="Release thread preview")
    args = parser.parse_args()
    tweets = json.loads(args.tweets.read_text(encoding="utf-8"))
    if not isinstance(tweets, list) or not all(isinstance(tweet, str) for tweet in tweets) or not tweets:
        sys.exit("tweets file must be a non-empty JSON array of strings")
    args.output.write_text(render(tweets, title=args.title), encoding="utf-8")
    print("wrote %s (%d tweets)" % (args.output, len(tweets)))


if __name__ == "__main__":
    main()
