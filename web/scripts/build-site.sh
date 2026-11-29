#!/bin/sh
# Assemble the website into web/_site: the pages in web/site plus the shared
# brand assets in web/assets (the single source for the logo and app icons).
#
#   sh web/scripts/build-site.sh            # build
#   sh web/scripts/build-site.sh --serve    # build, then serve on http://localhost:8000
set -eu
web="$(cd "$(dirname "$0")/.." && pwd)"
out="$web/_site"

rm -rf "$out"
mkdir -p "$out/assets"
cp -R "$web/site/." "$out/"
# Only what the site uses: skip the screenshot notes and Android vector XML.
cp "$web"/assets/*.svg "$web"/assets/*.png "$out/assets/"
mkdir -p "$out/assets/mac" "$out/assets/android"
cp "$web"/assets/mac/*.png "$out/assets/mac/"
cp "$web"/assets/android/*.png "$out/assets/android/"
if [ -d "$web/assets/screenshots" ]; then
  find "$web/assets/screenshots" -name '*.png' | while read -r f; do
    rel="${f#"$web"/assets/}"
    mkdir -p "$out/assets/$(dirname "$rel")"
    cp "$f" "$out/assets/$rel"
  done
fi
# Give the stylesheet and script a new URL whenever they change, so browsers
# and Cloudflare (which caches them for hours) never pair new pages with old CSS.
v="$(cat "$out/css/site.css" "$out/js/site.js" | cksum | cut -d' ' -f1)"
find "$out" -name '*.html' -exec sed -i.bak -e "s|site\.css\"|site.css?v=$v\"|g" -e "s|site\.js\"|site.js?v=$v\"|g" {} +
find "$out" -name '*.html.bak' -delete
touch "$out/.nojekyll"
echo "Built site in $out"

if [ "${1:-}" = "--serve" ]; then
  cd "$out" && exec python3 -m http.server 8000
fi
