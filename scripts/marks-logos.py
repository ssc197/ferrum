#!/usr/bin/env python3
"""Rasterise the two vendor logos of the agent marks.

Usage: python3 -I scripts/marks-logos.py [--codex-tile auto|remove|keep] [--preview DIR]

Reads the files supplied by the vendors, as data only, from assets/marks/:
  claude.svg        the Claude Code logo (one rectilinear path)
  codex-color.png   the Codex logo
and writes straight-alpha RGBA8 files (no header, row by row) to assets/marks/rgba/, at the
pixel widths in SIZES. The app embeds them with `include_bytes!` (crates/ferrum/src/mark.rs);
it needs neither Python nor PIL. Replacing a logo is one step: put the new file in place
under the same name and run this script, then commit what it wrote.

claude.svg: checked first (only the elements svg, title, g, path; plain attributes; path data
of absolute M, L, H, V and Z only), then rasterised at 16 x 16 samples per pixel from its path
data (even-odd rule) and reduced with a box filter (the exact covered area of each pixel). The
256 x 161 figure keeps its aspect ratio: an image `n` pixels wide is round(n * 161 / 256)
pixels tall; Ferrum centres it in the square slot. The colour is the file's own fill.

codex-color.png: the mark is the cloud WITHOUT the
supplied file's opaque white rounded tile. That is the one change made to it: the white
region connected to the tile (a flood from inside the tile's corner) becomes transparent; the
white `>_` inside the cloud is not connected to it and stays. The cloud's antialiased rim
(a blend of the cloud's colour and the tile's white) gets its straight alpha back: alpha from
how far the pixel is from white relative to the cloud's colour just inside, the colour that
cloud colour. Every pixel more than RIM px from the removed tile is checked to be byte for
byte the source's. Then the cloud is cropped to its box, centred in a square and reduced
with LANCZOS (on premultiplied colour). `--codex-tile auto` (the default) removes the tile
only when the content's corner is opaque white (a file supplied without the tile is used as
it is); `remove` / `keep` force it.
"""

import argparse
import os
import re
import sys
import xml.etree.ElementTree as ET
from collections import deque

from PIL import Image

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(REPO, "assets", "marks")
OUT = os.path.join(SRC, "rgba")
# Physical pixel widths: 14 and 18 px logical at scale 1, 1.25, 1.5 and 3 exactly (14, 18, 21,
# 23 -> 25, 27 -> 28, 42, 54), the rest (zoom, 1.75, 2 at 18 px) from the next larger one.
SIZES = [14, 18, 21, 25, 28, 36, 42, 54]
SUPER = 16
RIM = 3


def die(msg):
    print("marks-logos: " + msg, file=sys.stderr)
    sys.exit(1)


# ---- Claude Code ---------------------------------------------------------------------------

ALLOWED = {
    "svg": {"viewBox", "version", "xmlns", "xmlns:xlink", "preserveAspectRatio", "width", "height"},
    "title": set(),
    "g": set(),
    "path": {"d", "fill"},
}


def local(tag):
    return tag.split("}", 1)[1] if tag.startswith("{") else tag


def check_svg(raw):
    text = raw.decode("utf-8")
    if re.search(r"<!DOCTYPE|<!ENTITY|<\?xml-stylesheet|<script|href|url\(|javascript:", text, re.I):
        die("claude.svg: a DOCTYPE, entity, script, link or url() is not allowed")
    root = ET.fromstring(text)
    paths = []
    for el in root.iter():
        name = local(el.tag)
        if name not in ALLOWED:
            die("claude.svg: element <%s> is not allowed" % name)
        for k, v in el.attrib.items():
            k = local(k) if not k.startswith("{http://www.w3.org/2000/xmlns") else k
            plain = k.replace("{http://www.w3.org/XML/1998/namespace}", "xml:")
            if plain not in ALLOWED[name] and not (name == "svg" and plain.startswith("xmlns")):
                die("claude.svg: attribute %s on <%s> is not allowed" % (plain, name))
            if name == "path" and plain == "fill" and not re.fullmatch(r"#[0-9A-Fa-f]{6}", v):
                die("claude.svg: fill %r is not a plain colour" % v)
        if name == "path":
            paths.append(el)
        if name == "title" and len(el):
            die("claude.svg: <title> has children")
    if local(root.tag) != "svg" or len(paths) != 1:
        die("claude.svg: one <svg> with exactly one <path> expected")
    vb = [float(x) for x in root.attrib["viewBox"].split()]
    if len(vb) != 4 or vb[0] != 0 or vb[1] != 0:
        die("claude.svg: viewBox 0 0 W H expected")
    return vb[2], vb[3], paths[0].attrib["d"], paths[0].attrib["fill"]


def polygons(d):
    """Absolute M/L/H/V/Z path data as closed polygons; every edge horizontal or vertical."""
    toks = re.findall(r"[MLHVZmlhvz]|-?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?", d)
    if "".join(toks).replace(" ", "") == "" or re.sub(r"[MLHVZ0-9.,\s\-eE+]", "", d):
        die("claude.svg: path data may hold only absolute M, L, H, V and Z")
    polys, cur, x, y, i, cmd = [], [], 0.0, 0.0, 0, None
    while i < len(toks):
        t = toks[i]
        if t in "MLHVZ":
            cmd = t
            i += 1
            if cmd == "Z":
                if cur:
                    polys.append(cur)
                cur = []
            continue
        if cmd in ("M", "L"):
            x, y = float(toks[i]), float(toks[i + 1])
            i += 2
            if cmd == "M" and cur:
                polys.append(cur)
                cur = []
            cur.append((x, y))
            if cmd == "M":
                cmd = "L"
        elif cmd == "H":
            x = float(t)
            i += 1
            cur.append((x, y))
        elif cmd == "V":
            y = float(t)
            i += 1
            cur.append((x, y))
        else:
            die("claude.svg: unexpected path token %r" % t)
    if cur:
        polys.append(cur)
    for p in polys:
        for a, b in zip(p, p[1:] + p[:1]):
            if a[0] != b[0] and a[1] != b[1]:
                die("claude.svg: an edge is neither horizontal nor vertical: %r -> %r" % (a, b))
    return polys


def claude(n, vw, vh, polys, fill):
    h = round(n * vh / vw)
    s = n / vw
    oy = (h - vh * s) / 2
    W, H = n * SUPER, h * SUPER
    # vertical edges (x, y0, y1) in supersample units
    edges = []
    for p in polys:
        for a, b in zip(p, p[1:] + p[:1]):
            if a[0] == b[0] and a[1] != b[1]:
                edges.append((a[0] * s * SUPER, (min(a[1], b[1]) * s + oy) * SUPER, (max(a[1], b[1]) * s + oy) * SUPER))
    cov = bytearray(W * H)
    for row in range(H):
        yc = row + 0.5
        xs = sorted(e[0] for e in edges if e[1] <= yc < e[2])
        for x0, x1 in zip(xs[0::2], xs[1::2]):  # even-odd
            a, b = max(0, round(x0)), min(W, round(x1))
            if b > a:
                cov[row * W + a:row * W + b] = b"\xff" * (b - a)
    alpha = Image.frombytes("L", (W, H), bytes(cov)).resize((n, h), Image.BOX)
    r, g, b = int(fill[1:3], 16), int(fill[3:5], 16), int(fill[5:7], 16)
    out = bytearray()
    for a in alpha.tobytes():
        out += bytes((r, g, b, a)) if a else b"\0\0\0\0"
    return n, h, bytes(out)


# ---- Codex ---------------------------------------------------------------------------------

def remove_tile(im):
    """The white tile around the cloud made transparent, the cloud's rim un-blended from white.
    Returns the new image and (changed rim pixels, checked interior pixels)."""
    w, h = im.size
    src = im.load()
    out = im.copy()
    px = out.load()
    seed = (round(w * 0.0625), round(h * 0.0625))
    if src[seed] != (255, 255, 255, 255):
        die("codex-color.png: no opaque white tile at %r to remove" % (seed,))
    tile = lambda p: p[3] == 0 or (p[0] == p[1] == p[2] == 255)
    dist = [[-1] * w for _ in range(h)]
    q = deque([seed])
    dist[seed[1]][seed[0]] = 0
    region = []
    while q:
        x, y = q.popleft()
        region.append((x, y))
        for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1)):
            nx, ny = x + dx, y + dy
            if 0 <= nx < w and 0 <= ny < h and dist[ny][nx] < 0 and tile(src[nx, ny]):
                dist[ny][nx] = 0
                q.append((nx, ny))
    for x, y in region:
        px[x, y] = (0, 0, 0, 0)
    # distance (8-neighbour steps) of every other pixel from the removed region
    q = deque(region)
    while q:
        x, y = q.popleft()
        d = dist[y][x]
        for dx in (-1, 0, 1):
            for dy in (-1, 0, 1):
                nx, ny = x + dx, y + dy
                if 0 <= nx < w and 0 <= ny < h and dist[ny][nx] < 0:
                    dist[ny][nx] = d + 1
                    q.append((nx, ny))
    changed = 0
    for y in range(h):
        for x in range(w):
            d = dist[y][x]
            if not 1 <= d <= RIM:
                continue
            p = src[x, y]
            # the cloud's colour just inside: the nearest pixel past the rim
            best = None
            for r in range(1, 3 * RIM):
                for yy in range(max(0, y - r), min(h, y + r + 1)):
                    for xx in range(max(0, x - r), min(w, x + r + 1)):
                        if dist[yy][xx] > RIM:
                            k = (xx - x) ** 2 + (yy - y) ** 2
                            if best is None or k < best[0]:
                                best = (k, src[xx, yy])
                if best:
                    break
            if best is None:
                # no cloud near: a near-white speck of the tile's own edge (the file's palette)
                px[x, y] = (0, 0, 0, 0)
                changed += 1
                continue
            c = best[1]
            room = (255 - c[0]) + (255 - c[1]) + (255 - c[2])
            a = ((255 - p[0]) + (255 - p[1]) + (255 - p[2])) / room if room else 1.0
            a *= p[3] / 255
            if a >= 0.995:
                continue  # a cloud pixel, not a blend: unchanged
            px[x, y] = (c[0], c[1], c[2], max(0, min(255, round(a * 255))))
            changed += 1
    # the cloud itself is the source's, byte for byte
    checked = 0
    for y in range(h):
        for x in range(w):
            if dist[y][x] > RIM:
                if px[x, y] != src[x, y]:
                    die("codex-color.png: interior pixel %r changed" % ((x, y),))
                checked += 1
    return out, changed, checked


def has_tile(im):
    bb = im.getchannel("A").getbbox()
    if not bb:
        return False
    x = bb[0] + round((bb[2] - bb[0]) * 0.0625)
    y = bb[1] + round((bb[3] - bb[1]) * 0.0625)
    return im.getpixel((x, y)) == (255, 255, 255, 255)


def square(im):
    bb = im.getchannel("A").getbbox()
    im = im.crop(bb)
    side = max(im.size)
    sq = Image.new("RGBA", (side, side), (0, 0, 0, 0))
    sq.paste(im, ((side - im.size[0]) // 2, (side - im.size[1]) // 2))
    return sq


def straight(im):
    raw = im.tobytes()
    out = bytearray(raw)
    for i in range(0, len(raw), 4):
        if raw[i + 3] == 0:
            out[i:i + 4] = b"\0\0\0\0"
    return bytes(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--codex-tile", choices=("auto", "remove", "keep"), default="auto")
    ap.add_argument("--preview", help="also write PNG previews of every size to this folder")
    args = ap.parse_args()
    os.makedirs(OUT, exist_ok=True)
    for f in os.listdir(OUT):
        if f.endswith(".rgba"):
            os.remove(os.path.join(OUT, f))
    written = 0

    vw, vh, d, fill = check_svg(open(os.path.join(SRC, "claude.svg"), "rb").read())
    polys = polygons(d)
    for n in SIZES:
        w, h, data = claude(n, vw, vh, polys, fill)
        open(os.path.join(OUT, "claude-%dx%d.rgba" % (w, h)), "wb").write(data)
        written += len(data)
        if args.preview:
            Image.frombytes("RGBA", (w, h), data).save(os.path.join(args.preview, "claude-%dx%d.png" % (w, h)))

    im = Image.open(os.path.join(SRC, "codex-color.png"))
    im.load()
    im = im.convert("RGBA")
    if args.codex_tile == "remove" or (args.codex_tile == "auto" and has_tile(im)):
        im, changed, checked = remove_tile(im)
        print("codex: tile removed; %d rim pixels un-blended; %d cloud pixels checked identical to the source" % (changed, checked))
    else:
        print("codex: used as supplied (no tile removed)")
    sq = square(im)
    print("codex: cloud %dx%d" % sq.size)
    if args.preview:
        sq.save(os.path.join(args.preview, "codex-full.png"))
    for n in SIZES:
        small = sq.resize((n, n), Image.LANCZOS)
        data = straight(small)
        open(os.path.join(OUT, "codex-%d.rgba" % n), "wb").write(data)
        written += len(data)
        if args.preview:
            small.save(os.path.join(args.preview, "codex-%d.png" % n))
    print("%d bytes written to %s" % (written, os.path.relpath(OUT, REPO)))


if __name__ == "__main__":
    main()
