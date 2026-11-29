#!/usr/bin/env bash
# Generates book-out/sitemap.xml for the developer site.
# Run from the repository root after `mdbook build` and after the rustdoc output
# is copied to book-out/api. The sitemap lists every book page and the index page
# of each crate in the API documentation, not every rustdoc item page.
set -euo pipefail

base=https://pierrejochem.github.io/oxbloom
out=book-out

{
  echo '<?xml version="1.0" encoding="UTF-8"?>'
  echo '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'
  echo "  <url><loc>$base/</loc></url>"
  (cd "$out" && find . -path ./api -prune -o -name '*.html' -print) \
    | sed 's|^\./||' \
    | grep -vE '^(index|404|print|toc|google[0-9a-f]+)\.html$' \
    | LC_ALL=C sort \
    | while read -r page; do echo "  <url><loc>$base/$page</loc></url>"; done
  if [ -d "$out/api" ]; then
    (cd "$out/api" && find . -mindepth 2 -maxdepth 2 -name index.html -not -path './src/*' -print) \
      | sed 's|^\./||' \
      | LC_ALL=C sort \
      | while read -r page; do echo "  <url><loc>$base/api/$page</loc></url>"; done
  fi
  echo '</urlset>'
} > "$out/sitemap.xml"
