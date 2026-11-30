#!/usr/bin/env bash
# Check the licences of the third-party crates against scripts/licenses-allowed.txt.
#
# Usage: scripts/check-licenses.sh [-p PACKAGE]... [--list]
#   (no -p)       every crate of Cargo.lock (all platforms, normal, build and dev dependencies)
#   -p PACKAGE    only the crates this workspace package ships with or builds with: its normal
#                 and build dependencies, transitively (repeatable)
#   --list        also print every crate with the licence it passes under
#
# A crate passes when its SPDX expression can be satisfied with the allowed licences ("A
# OR B": one side; "A AND B": both; "A WITH exception": A; the legacy "A/B" is "A OR B").
# Bundled assets (fonts) are listed in the allow-list's [assets] section with their licence
# and licence file; the check fails when a file or its licence file is missing, or when a
# font file in a listed directory is not listed.
# A crate with no licence field (only a licence file) fails until it is listed. Prints the
# failing crates and exits 1 if there is any; never changes a crate. Needs cargo and
# python3; reads Cargo.lock as is (--locked). FERRUM_LICENSES_ALLOWED names another allow-list file.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
ALLOWED="${FERRUM_LICENSES_ALLOWED:-$REPO/scripts/licenses-allowed.txt}"
ROOTS=()
LIST=0
while [ $# -gt 0 ]; do
  case "$1" in
    -p) [ $# -ge 2 ] || { echo "-p needs a package" >&2; exit 2; }; ROOTS+=("$2"); shift 2;;
    --list) LIST=1; shift;;
    -h|--help) sed -n '2,17p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) echo "unknown argument: $1" >&2; exit 2;;
  esac
done

META="$(mktemp)"
trap 'rm -f "$META"' EXIT
cargo metadata --manifest-path "$REPO/Cargo.toml" --format-version 1 --locked > "$META"

python3 -I - "$META" "$ALLOWED" "$LIST" "${ROOTS[@]}" <<'PY'
import json, re, sys

meta_path, allowed_path, list_all, roots = sys.argv[1], sys.argv[2], sys.argv[3] == "1", sys.argv[4:]
allowed = {}  # licence -> rank (its line in the file): "A OR B" reports the better ranked side
assets = []   # (path, licence, licence file) from the [assets] section
section = "crates"
for line in open(allowed_path, encoding="utf-8"):
    line = line.split("#", 1)[0].strip()
    if line == "[assets]":
        section = "assets"
    elif section == "assets" and line:
        assets.append(tuple(line.split()))
    elif line and line not in allowed:
        allowed[line] = len(allowed)
meta = json.load(open(meta_path, encoding="utf-8"))
pkgs = {p["id"]: p for p in meta["packages"]}

def tokens(expr):
    expr = expr.replace("/", " OR ")
    return re.findall(r"\(|\)|[A-Za-z0-9.+\-]+", expr)

class Bad(Exception):
    pass

def parse(toks):
    """SPDX expression -> nested tuples; precedence WITH > AND > OR."""
    pos = 0
    def peek():
        return toks[pos] if pos < len(toks) else None
    def take():
        nonlocal pos
        if pos >= len(toks):
            raise Bad("unexpected end")
        pos += 1
        return toks[pos - 1]
    def atom():
        t = take()
        if t == "(":
            e = disj()
            if take() != ")":
                raise Bad("missing )")
            return e
        if t in ("AND", "OR", "WITH", ")"):
            raise Bad("unexpected " + t)
        if peek() == "WITH":
            take()
            return ("WITH", t, take())
        return ("ID", t)
    def conj():
        e = atom()
        while peek() == "AND":
            take()
            e = ("AND", e, atom())
        return e
    def disj():
        e = conj()
        while peek() == "OR":
            take()
            e = ("OR", e, conj())
        return e
    e = disj()
    if pos != len(toks):
        raise Bad("trailing " + toks[pos])
    return e

def satisfy(e):
    """The licences used to satisfy `e`, or None."""
    k = e[0]
    if k == "ID":
        return [e[1]] if e[1] in allowed else None
    if k == "WITH":
        return [e[1] + " WITH " + e[2]] if e[1] in allowed else None
    a, b = satisfy(e[1]), satisfy(e[2])
    if k == "OR":
        if a is None or b is None:
            return a if a is not None else b
        return min(a, b, key=lambda used: max(allowed[u.split(" WITH ")[0]] for u in used))
    return a + b if a is not None and b is not None else None

# Which packages to check.
if roots:
    by_name = {}
    for p in meta["packages"]:
        if p["source"] is None:
            by_name[p["name"]] = p["id"]
    missing = [r for r in roots if r not in by_name]
    if missing:
        print("not a workspace package: " + ", ".join(missing), file=sys.stderr)
        sys.exit(2)
    # Normal and build edges only: what ships with the package or builds it.
    deps = {
        n["id"]: [d["pkg"] for d in n["deps"] if any(k.get("kind") != "dev" for k in d.get("dep_kinds", [{}]))]
        for n in meta["resolve"]["nodes"]
    }
    seen, todo = set(), [by_name[r] for r in roots]
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        todo.extend(deps.get(i, []))
    ids = seen
else:
    ids = set(pkgs)

checked, failed, used = 0, [], {}
for i in sorted(ids, key=lambda i: (pkgs[i]["name"], pkgs[i]["version"])):
    p = pkgs[i]
    if p["source"] is None:
        continue  # workspace crates: the project's own licence
    checked += 1
    lic = p.get("license")
    who = "%s %s" % (p["name"], p["version"])
    if not lic:
        failed.append("%s: no licence field (licence file: %s)" % (who, p.get("license_file")))
        continue
    try:
        got = satisfy(parse(tokens(lic)))
    except Bad as ex:
        failed.append("%s: unreadable licence expression %r (%s)" % (who, lic, ex))
        continue
    if got is None:
        failed.append("%s: %s" % (who, lic))
        continue
    for g in got:
        used.setdefault(g, []).append(p["name"])
    if list_all:
        print("ok  %-40s %-50s -> %s" % (who, lic, " + ".join(got)))

scope = ("crates reachable from " + ", ".join(roots)) if roots else "crates of Cargo.lock"
print("%d third-party %s checked against %s" % (checked, scope, allowed_path))
for g in sorted(used):
    names = sorted(set(used[g]))
    print("  %-34s %4d  %s" % (g, len(names), ", ".join(names[:6]) + (", ..." if len(names) > 6 else "")))
# Bundled assets: each listed file and its licence file exist, the licence file is the
# licence named, and no font file in a listed directory is missing from the list.
import os
repo = os.path.dirname(os.path.abspath(allowed_path)) + "/.."
asset_failed = []
LICENCE_TEXT = {"OFL-1.1": "SIL OPEN FONT LICENSE Version 1.1"}
listed = set()
for entry in assets:
    if len(entry) != 3:
        asset_failed.append("malformed [assets] line: %s" % " ".join(entry))
        continue
    path, lic, lic_file = entry
    listed.add(os.path.normpath(path))
    if not os.path.isfile(os.path.join(repo, path)):
        asset_failed.append("%s: listed but missing" % path)
    lf = os.path.join(repo, lic_file)
    if not os.path.isfile(lf):
        asset_failed.append("%s: licence file %s missing" % (path, lic_file))
    elif lic in LICENCE_TEXT and LICENCE_TEXT[lic] not in open(lf, encoding="utf-8", errors="replace").read():
        asset_failed.append("%s: %s is not the %s text" % (path, lic_file, lic))
for d in sorted({os.path.dirname(p) for p in listed}):
    for f in sorted(os.listdir(os.path.join(repo, d))):
        rel = os.path.normpath(os.path.join(d, f))
        if f.lower().endswith((".ttf", ".otf", ".ttc", ".woff", ".woff2")) and rel not in listed:
            asset_failed.append("%s: bundled but not listed under [assets]" % rel)
print("%d bundled asset(s) checked: %s" % (len(assets), ", ".join(sorted({e[1] for e in assets if len(e) == 3})) or "none"))
if asset_failed:
    print("%d asset problem(s):" % len(asset_failed))
    for f in asset_failed:
        print("  " + f)
if failed:
    print("%d crate(s) outside the allowed licences:" % len(failed))
    for f in failed:
        print("  " + f)
    sys.exit(1)
if asset_failed:
    sys.exit(1)
print("all allowed")
PY
