"""Fail if any page in the built site links to a local file that doesn't exist.

    python3 web/scripts/check-links.py web/_site

Checks relative and root-absolute href/src values and in-page #anchors.
404.html is skipped: hosts serve it at arbitrary paths, so it only uses
absolute URLs.
"""
import os
import re
import sys
from urllib.parse import urldefrag

root = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "web/_site")
bad = []
for dirpath, _, files in os.walk(root):
    for name in files:
        if not name.endswith(".html") or name == "404.html":
            continue
        page = os.path.join(dirpath, name)
        html = open(page, encoding="utf-8").read()
        ids = set(re.findall(r'\bid="([^"]+)"', html))
        for url in re.findall(r'\b(?:href|src)="([^"]+)"', html):
            if re.match(r"^[a-z]+:|^//", url):
                continue  # external (https:, mailto:, data:)
            path, frag = urldefrag(url)
            path = path.split("?", 1)[0]  # cache-busting ?v=… isn't part of the file name
            if not path:
                if frag and frag not in ids:
                    bad.append(f"{os.path.relpath(page, root)}: #{frag}")
                continue
            base = root if path.startswith("/") else dirpath
            target = os.path.normpath(os.path.join(base, path.lstrip("/")))
            if os.path.isdir(target):
                target = os.path.join(target, "index.html")
            if not os.path.exists(target):
                bad.append(f"{os.path.relpath(page, root)}: {url}")
print("\n".join(bad) or "All internal links resolve")
sys.exit(1 if bad else 0)
