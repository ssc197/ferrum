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

claude.svg: checked first (only the elements svg, title, g, path; plain attributes; a view box
0 0 W H with W and H 1 to 4096; path data of absolute M, L, H, V and Z only, finite numbers),
then rasterised at 16 x 16 samples per pixel from its path data (SVG's nonzero rule, checked
to give the same figure as even-odd) and reduced with a box filter (the exact covered area of each pixel). The
256 x 161 figure keeps its aspect ratio: an image `n` pixels wide is round(n * 161 / 256)
pixels tall; Ferrum centres it in the square slot. The colour is the file's own fill.

codex-color.png: the mark is the cloud WITHOUT the
supplied file's opaque white rounded tile. The white region connected to the tile (a flood
from inside the tile's corner) becomes transparent; the white `>_` inside the cloud is not
connected to it and stays (the script stops if the flood reaches any white the cloud
surrounds). The cloud's antialiased edge (a blend of the cloud's colour and the tile's white)
is re-derived without the white: alpha from how far the pixel is from white relative to the
cloud's colour just inside, the colour that cloud colour. Pixels more than RIM px from the
removed tile are left as they are (a check of the code's own reach). Then the cloud is
cropped to its box, centred in a square and reduced with LANCZOS (on premultiplied colour). `--codex-tile auto` (the default) removes the tile
only when the content's corner is opaque white (a file supplied without the tile is used as
it is); `remove` / `keep` force it.
"""

import argparse
import math
import os
import re
import sys
import xml.etree.ElementTree as ET
from collections import deque

from PIL import Image

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(REPO, "assets", "marks")
OUT = os.path.join(SRC, "rgba")
# the largest view box side accepted (the supplied file's is 256 x 161)
MAX_VIEWBOX = 4096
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
    try:
        vb = [float(x) for x in root.attrib.get("viewBox", "").split()]
    except ValueError:
        die("claude.svg: viewBox is not four numbers")
    if len(vb) != 4 or not all(math.isfinite(v) for v in vb) or vb[0] != 0 or vb[1] != 0:
        die("claude.svg: viewBox 0 0 W H expected (finite numbers)")
    if not (1 <= vb[2] <= MAX_VIEWBOX and 1 <= vb[3] <= MAX_VIEWBOX):
        die("claude.svg: viewBox width and height must be 1 to %d" % MAX_VIEWBOX)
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
    if not all(math.isfinite(v) for p in polys for pt in p for v in pt):
        die("claude.svg: path data holds a number that is not finite")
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
    # vertical edges (x, y0, y1, winding) in supersample units
    edges = []
    for p in polys:
        for a, b in zip(p, p[1:] + p[:1]):
            if a[0] == b[0] and a[1] != b[1]:
                edges.append((a[0] * s * SUPER, (min(a[1], b[1]) * s + oy) * SUPER, (max(a[1], b[1]) * s + oy) * SUPER, 1 if b[1] > a[1] else -1))
    cov = bytearray(W * H)
    for row in range(H):
        yc = row + 0.5
        xs = sorted((e[0], e[3]) for e in edges if e[1] <= yc < e[2])
        # SVG's own rule (nonzero; the file sets no fill-rule) and even-odd must agree, so the
        # figure is the one the file shows whichever a renderer used
        nonzero, evenodd, wind = [], [], 0
        for i, (x, d) in enumerate(xs[:-1]):
            wind += d
            if x < xs[i + 1][0]:
                if wind != 0:
                    nonzero.append((x, xs[i + 1][0]))
                if i % 2 == 0:
                    evenodd.append((x, xs[i + 1][0]))
        merge = lambda spans: [sp for sp in spans if sp[1] > sp[0]]
        if merge(nonzero) != merge(evenodd):
            die("claude.svg: the nonzero and even-odd fill rules give different figures (row %d at %d px)" % (row, n))
        for x0, x1 in nonzero:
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

def tile_seed(im):
    """Inside the tile's top left corner: 1/16 of the content's box in from its corner."""
    bb = im.getchannel("A").getbbox()
    if not bb:
        return None
    return (bb[0] + round((bb[2] - bb[0]) * 0.0625), bb[1] + round((bb[3] - bb[1]) * 0.0625))


def cloud_px(p):
    """A pixel of the cloud (or its rim): opaque or partly so, and not the tile's white."""
    return p[3] > 0 and not (p[0] == p[1] == p[2] == 255)


# 16 directions for the enclosure test
RAYS = [(math.cos(k * math.pi / 8), math.sin(k * math.pi / 8)) for k in range(16)]


def enclosed(src, w, h, pixels):
    """The pixels of `pixels` the cloud surrounds: every ray of 16 from it meets a cloud pixel
    before the image's edge (the white `>_` inside the cloud is; the tile, also in the wedges
    between the cloud's lobes, is not)."""
    rows = {}
    cols = {}
    for y in range(h):
        for x in range(w):
            if cloud_px(src[x, y]):
                r = rows.setdefault(y, [x, x])
                r[0], r[1] = min(r[0], x), max(r[1], x)
                c = cols.setdefault(x, [y, y])
                c[0], c[1] = min(c[0], y), max(c[1], y)
    out = []
    for x, y in pixels:
        r, c = rows.get(y), cols.get(x)
        # outside the cloud's extent in its row or column: a straight ray escapes
        if not r or not c or x < r[0] or x > r[1] or y < c[0] or y > c[1]:
            continue
        free = False
        for dx, dy in RAYS:
            fx, fy = x + 0.5, y + 0.5
            while True:
                fx += dx
                fy += dy
                ix, iy = int(math.floor(fx)), int(math.floor(fy))
                if not (0 <= ix < w and 0 <= iy < h):
                    free = True
                    break
                if cloud_px(src[ix, iy]):
                    break
            if free:
                break
        if not free:
            out.append((x, y))
    return out


def remove_tile(im):
    """The white tile around the cloud made transparent, the cloud's rim un-blended from white.
    Returns the new image and (changed rim pixels, pixels past the rim checked unchanged)."""
    w, h = im.size
    src = im.load()
    out = im.copy()
    px = out.load()
    seed = tile_seed(im)
    if seed is None or src[seed] != (255, 255, 255, 255):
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
    # the flood must take the tile only: no white the cloud surrounds (its `>_`), which a
    # replacement file could join to the tile through a gap of a pixel
    inside = enclosed(src, w, h, region)
    if inside:
        die("codex-color.png: the tile's flood reached %d white pixels inside the cloud (first %r): the "
            "white inside the cloud touches the tile; fix the file or pass --codex-tile keep" % (len(inside), inside[0]))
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
    # a check of this function's own reach: nothing more than RIM px from the removed tile was
    # written (it does not judge what the flood took: `enclosed` above does)
    checked = 0
    for y in range(h):
        for x in range(w):
            if dist[y][x] > RIM:
                if px[x, y] != src[x, y]:
                    die("codex-color.png: interior pixel %r changed" % ((x, y),))
                checked += 1
    return out, changed, checked


def has_tile(im):
    seed = tile_seed(im)
    return seed is not None and im.getpixel(seed) == (255, 255, 255, 255)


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
    ap.add_argument("--src", default=SRC, help=argparse.SUPPRESS)  # another source folder (checks of this script)
    ap.add_argument("--out", default=OUT, help=argparse.SUPPRESS)  # another output folder (checks of this script)
    args = ap.parse_args()
    src_dir, out_dir = args.src, args.out
    os.makedirs(out_dir, exist_ok=True)
    for f in os.listdir(out_dir):
        if f.endswith(".rgba"):
            os.remove(os.path.join(out_dir, f))
    written = 0

    vw, vh, d, fill = check_svg(open(os.path.join(src_dir, "claude.svg"), "rb").read())
    polys = polygons(d)
    for n in SIZES:
        w, h, data = claude(n, vw, vh, polys, fill)
        open(os.path.join(out_dir, "claude-%dx%d.rgba" % (w, h)), "wb").write(data)
        written += len(data)
        if args.preview:
            Image.frombytes("RGBA", (w, h), data).save(os.path.join(args.preview, "claude-%dx%d.png" % (w, h)))

    im = Image.open(os.path.join(src_dir, "codex-color.png"))
    im.load()
    im = im.convert("RGBA")
    if args.codex_tile == "remove" or (args.codex_tile == "auto" and has_tile(im)):
        im, changed, checked = remove_tile(im)
        print("codex: tile removed; %d edge pixels re-derived without the white; %d pixels past the edge unchanged" % (changed, checked))
    else:
        print("codex: used as supplied (no tile removed)")
    sq = square(im)
    print("codex: cloud %dx%d" % sq.size)
    if args.preview:
        sq.save(os.path.join(args.preview, "codex-full.png"))
    for n in SIZES:
        small = sq.resize((n, n), Image.LANCZOS)
        data = straight(small)
        open(os.path.join(out_dir, "codex-%d.rgba" % n), "wb").write(data)
        written += len(data)
        if args.preview:
            small.save(os.path.join(args.preview, "codex-%d.png" % n))
    print("%d bytes written to %s" % (written, out_dir))


if __name__ == "__main__":
    main()
