#!/bin/sh
# Converts the Ferrum screenshots to AVIF and WebP at two widths (800, 1600), keeping a PNG fallback.
# Needs cwebp, avifenc and python3 with Pillow. SRC defaults to the Ferrum repository's assets folder.
set -eu
SRC=${SRC:-$HOME/ferrum-export/pub/assets}
OUT=public/img
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$OUT"
for name in editor editor-light chat chat-review agent-mode vault vault-locked terminal-chat; do
  cp "$SRC/screenshots/$name.png" "$OUT/$name.png"
  for w in 800 1600; do
    cwebp -quiet -q 80 -resize $w 0 "$SRC/screenshots/$name.png" -o "$OUT/$name-$w.webp"
    python3 -I -c 'import sys; from PIL import Image; im=Image.open(sys.argv[1]); h=round(im.height*int(sys.argv[2])/im.width); im.resize((int(sys.argv[2]),h), Image.LANCZOS).save(sys.argv[3])' \
      "$SRC/screenshots/$name.png" $w "$TMP/$name-$w.png"
    avifenc -q 60 -s 6 "$TMP/$name-$w.png" "$OUT/$name-$w.avif" >/dev/null
  done
done
rm -f "$OUT"/*[a-z].avif
cp "$SRC/brand/ferrum.svg" public/favicon.svg
cp "$SRC/brand/png/ferrum-32.png" public/favicon-32.png
cp "$SRC/brand/png/ferrum-256.png" public/apple-touch-icon.png
cp "$SRC/brand/png/ferrum-128.png" public/ferrum-128.png
cp "$SRC/brand/social-preview.png" public/social-preview.png
