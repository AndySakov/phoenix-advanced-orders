#!/usr/bin/env python3
"""Stamp asset URLs with a content hash: assets/x?v=<hash>. Idempotent; run before each commit."""
import hashlib, pathlib, re

root = pathlib.Path(__file__).parent
h = lambda p: hashlib.sha256((root / p).read_bytes()).hexdigest()[:10]

def stamp(text, base, exts):
    def sub(m):
        url = m.group(2)
        return m.group(1) + url + "?v=" + h(base + url) + m.group(3)
    return re.sub(r'((?:href|src|url\()=?"?)([\w./-]+\.(?:' + exts + r'))(?:\?v=\w+)?("|\))', sub, text)

css = root / "assets/site.css"
css.write_text(stamp(css.read_text(), "assets/", "woff2"))
html = root / "index.html"
html.write_text(stamp(html.read_text(), "", "css|js|woff2"))
