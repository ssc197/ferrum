#!/usr/bin/env bash
# Check the licences of the third-party crates against scripts/licenses-allowed.txt.
#
# Usage: scripts/check-licenses.sh [-p PACKAGE]... [--list] [--components DIR]
#   (no -p)       every crate of Cargo.lock (all platforms, normal, build and dev dependencies)
#   -p PACKAGE    only the crates this workspace package ships with or builds with: its normal
#                 and build dependencies, transitively (repeatable)
#   --list        also print every crate with the licence it passes under
#   --components DIR
#                 check a components directory as scripts/release-components.sh writes it (it
#                 holds components.tsv) instead of the crates of Cargo.lock: every component
#                 must have its licences, checked per component. symbols-font: the file in DIR
#                 is byte for byte the font the [assets] section lists, whose five licence files
#                 (SymbolsNerdFont-*.txt) exist, name its licences and are the texts those need
#                 (the packages put those files with the font: the .deb of the font in
#                 /usr/share/doc/ferrum-symbols-font/, the tar.gz in licenses/, the portable zip in
#                 components\symbols-font\, the MSI in its install folder). In DIR they must be
#                 beside the font, and in a ferrum-components-*.zip there. server-*: the crates the
#                 server (package ferrum-server) is built from pass the crate check. grammars-<group>:
#                 the grammar crates of that group pass the crate check; the group's crates are the
#                 `dep:` entries of the feature <group> of package ferrum-grammar-pack (read from
#                 cargo metadata, so no list is kept here). lsp-<server>-<platform>: a language
#                 server, passed on as its project built it. scripts/lsp-servers.tsv must pass
#                 scripts/check-lsp-pins.sh (the server's licence is one that allows it), the file
#                 must be named for the server's version in that list, and
#                 ferrum-language-servers-NOTICES.txt must be beside it with that server's version,
#                 licence and licence text(s). A component
#                 with no rule here fails: a new component needs its rule before it is released.
#
# A crate passes when its SPDX expression can be satisfied with the allowed licences ("A
# OR B": one side; "A AND B": both; "A WITH exception": A; the legacy "A/B" is "A OR B").
# Bundled assets (fonts) are listed in the allow-list's [assets] section with their licence
# expression and licence files; the check fails when a file or a licence file is missing,
# when a licence file is not the text of a licence it names, when the expression needs a
# licence that neither the crate list nor [asset-licenses] allows, or when a font file in a
# listed directory is not listed.
# Third-party notices (scripts/third-party-notices.sh): without -p and --components, the file
# THIRD-PARTY-NOTICES.txt at the root must be what the script writes now (regenerate and commit it when
# Cargo.lock changes). With --components DIR holding grammar libraries, ferrum-grammars-NOTICES.txt must
# be beside them and in every ferrum-components-*.zip of DIR, and be what the script writes with
# --grammars. The allow-list check is unchanged: a crate with a licence outside it still fails.
# A crate with no licence field (only a licence file) fails until it is listed. Prints the
# failing crates and exits 1 if there is any; never changes a crate. Needs cargo and
# python3; reads Cargo.lock as is (--locked). FERRUM_LICENSES_ALLOWED names another allow-list file.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
ALLOWED="${FERRUM_LICENSES_ALLOWED:-$REPO/scripts/licenses-allowed.txt}"
ROOTS=()
COMPONENTS=""
LIST=0
while [ $# -gt 0 ]; do
  case "$1" in
    -p) [ $# -ge 2 ] || { echo "-p needs a package" >&2; exit 2; }; ROOTS+=("$2"); shift 2;;
    --list) LIST=1; shift;;
    --components) [ $# -ge 2 ] && [ -n "$2" ] || { echo "--components needs a directory" >&2; exit 2; }; COMPONENTS="$2"; shift 2;;
    -h|--help) sed -n '2,/^set -euo/{/^set -euo/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) echo "unknown argument: $1" >&2; exit 2;;
  esac
done

if [ -n "$COMPONENTS" ]; then
  [ -d "$COMPONENTS" ] || { echo "--components: $COMPONENTS is not a directory" >&2; exit 2; }
  [ -s "$COMPONENTS/components.tsv" ] || { echo "--components: $COMPONENTS/components.tsv is missing or empty (the output of scripts/release-components.sh)" >&2; exit 2; }
  COMPONENTS="$(cd "$COMPONENTS" && pwd -P)"
fi
META="$(mktemp)"
trap 'rm -f "$META" "$META.notices"' EXIT
cargo metadata --manifest-path "$REPO/Cargo.toml" --format-version 1 --locked > "$META"

RC=0
python3 -I - "$META" "$ALLOWED" "$LIST" "$COMPONENTS" "${ROOTS[@]}" <<'PY' || RC=$?
import hashlib, json, os, re, sys

meta_path, allowed_path, list_all, comp_dir, roots = sys.argv[1], sys.argv[2], sys.argv[3] == "1", sys.argv[4], sys.argv[5:]
allowed = {}  # licence -> rank (its line in the file): "A OR B" reports the better ranked side
asset_allowed = []  # licences allowed for bundled assets only ([asset-licenses])
assets = []   # (path, licence expression, [licence files]) from the [assets] section
section = "crates"
for line in open(allowed_path, encoding="utf-8"):
    line = line.split("#", 1)[0].strip()
    if line in ("[assets]", "[asset-licenses]"):
        section = line[1:-1]
    elif not line:
        continue
    elif section == "assets":
        toks = line.split()
        files = [t for t in toks[1:] if "/" in t]
        expr = " ".join(t for t in toks[1:] if "/" not in t)
        assets.append((toks[0], expr, files) if expr and files and "/" in toks[-1] else None)
    elif section == "asset-licenses":
        asset_allowed.append(line)
    elif line not in allowed:
        allowed[line] = len(allowed)
meta = json.load(open(meta_path, encoding="utf-8"))
pkgs = {p["id"]: p for p in meta["packages"]}

# --components: which components the directory holds (components.tsv: id, file, size, sha256).
comp_failed = []
pack_checked = False
grammar_crates = set()  # crate names of the grammar groups in the directory
comp_files = {}  # id -> file name
if comp_dir:
    for n, line in enumerate(open(os.path.join(comp_dir, "components.tsv"), encoding="utf-8"), 1):
        line = line.rstrip("\r\n")
        if not line.strip() or line.startswith("#"):
            continue
        cols = line.split("\t")
        if len(cols) < 4:
            comp_failed.append("components.tsv line %d: want id, file, size, sha256" % n)
            continue
        comp_files[cols[0].strip()] = cols[1].strip()
    if not comp_files and not comp_failed:
        comp_failed.append("components.tsv lists no component")
    if any(i.startswith("server-") for i in comp_files):
        roots = sorted(set(roots) | {"ferrum-server"})
    for i in comp_files:
        if i.startswith("grammars-"):
            pack = [p for p in meta["packages"] if p["name"] == "ferrum-grammar-pack" and p["source"] is None]
            deps = [f[4:] for f in pack[0]["features"].get(i[len("grammars-"):], []) if f.startswith("dep:")] if pack else []
            if not deps:
                comp_failed.append("%s: package ferrum-grammar-pack has no feature %s naming grammar crates" % (i, i[len("grammars-"):]))
            grammar_crates.update(deps)
            if pack and not pack_checked:
                # an optional dependency in no group feature would ship in no library: refuse
                pack_checked = True
                in_groups = set()
                for g in ("web", "systems", "scripting", "data"):
                    in_groups.update(f[4:] for f in pack[0]["features"].get(g, []) if f.startswith("dep:"))
                stray = sorted(d["name"] for d in pack[0]["dependencies"] if d.get("optional") and d.get("kind") is None and d["name"] not in in_groups)
                if stray:
                    comp_failed.append("ferrum-grammar-pack: optional dependencies in no group feature: " + ", ".join(stray))
        elif i.startswith("lsp-"):
            pass  # the language servers: checked against scripts/lsp-servers.tsv below
        elif i != "symbols-font" and not i.startswith("server-"):
            comp_failed.append("%s: no licence rule for this component (add one to scripts/check-licenses.sh --components)" % i)
    for i, f in comp_files.items():
        if not os.path.isfile(os.path.join(comp_dir, f)):
            comp_failed.append("%s: %s is listed in components.tsv but missing from %s" % (i, f, comp_dir))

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
if roots or grammar_crates:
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
    for name in sorted(grammar_crates):
        found = [p["id"] for p in meta["packages"] if p["name"] == name]
        if not found:
            comp_failed.append("grammar crate %s is not in Cargo.lock" % name)
        todo.extend(found)
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        todo.extend(deps.get(i, []))
    ids = seen
elif comp_dir:
    ids = set()  # no server component: no crate belongs to the components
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

scope = ("crates reachable from " + ", ".join(roots + sorted(grammar_crates))) if roots or grammar_crates else "crates of Cargo.lock"
print("%d third-party %s checked against %s" % (checked, scope, allowed_path))
for g in sorted(used):
    names = sorted(set(used[g]))
    print("  %-34s %4d  %s" % (g, len(names), ", ".join(names[:6]) + (", ..." if len(names) > 6 else "")))
# Bundled assets: each listed file and its licence files exist, the expression is allowed
# (crate licences plus [asset-licenses]), every licence it names whose text is known is in
# one of the licence files, and no font file in a listed directory is missing from the list.
repo = os.path.dirname(os.path.abspath(allowed_path)) + "/.."
asset_failed = []
LICENCE_TEXT = {
    "OFL-1.1": "SIL OPEN FONT LICENSE Version 1.1",
    "MIT": "Permission is hereby granted, free of charge, to any person obtaining a copy",
    "Apache-2.0": "Apache License\n                           Version 2.0, January 2004",
    "CC-BY-4.0": "Attribution 4.0 International",
    "Unlicense": "This is free and unencumbered software released into the public domain.",
}
crate_allowed = dict(allowed)
for a in asset_allowed:
    allowed.setdefault(a, len(allowed))
if comp_dir:
    # Only the assets that are components: the file name in components.tsv names the [assets] entry.
    wanted = set(comp_files.values())
    asset_entries = [e for e in assets if e is not None and os.path.basename(e[0]) in wanted]
    for i, f in comp_files.items():
        if not i.startswith("server-") and i == "symbols-font" and not any(os.path.basename(e[0]) == f for e in asset_entries):
            comp_failed.append("%s: %s is not listed under [assets] (no licence is recorded for it)" % (i, f))
    assets = asset_entries
listed = set()
for entry in assets:
    if entry is None:
        asset_failed.append("malformed [assets] line (want: path, licence expression, licence file...)")
        continue
    path, expr, lic_files = entry
    listed.add(os.path.normpath(path))
    if not os.path.isfile(os.path.join(repo, path)):
        asset_failed.append("%s: listed but missing" % path)
    try:
        tree = parse(tokens(expr))
    except Bad as ex:
        asset_failed.append("%s: unreadable licence expression %r (%s)" % (path, expr, ex))
        continue
    if satisfy(tree) is None:
        asset_failed.append("%s: %s is not allowed (crate licences + [asset-licenses])" % (path, expr))
    texts = []
    for lic_file in lic_files:
        lf = os.path.join(repo, lic_file)
        if not os.path.isfile(lf):
            asset_failed.append("%s: licence file %s missing" % (path, lic_file))
        else:
            texts.append(open(lf, encoding="utf-8", errors="replace").read())
    for lic in sorted(set(re.findall(r"[A-Za-z0-9.+\-]+", expr)) - {"AND", "OR", "WITH"}):
        if lic in LICENCE_TEXT and texts and not any(LICENCE_TEXT[lic] in t for t in texts):
            asset_failed.append("%s: no licence file (%s) has the %s text" % (path, ", ".join(lic_files), lic))
allowed.clear()
allowed.update(crate_allowed)
for d in sorted({os.path.dirname(p) for p in listed} if not comp_dir else ()):
    for f in sorted(os.listdir(os.path.join(repo, d))):
        rel = os.path.normpath(os.path.join(d, f))
        if f.lower().endswith((".ttf", ".otf", ".ttc", ".woff", ".woff2")) and rel not in listed:
            asset_failed.append("%s: bundled but not listed under [assets]" % rel)
if comp_dir:
    # The licences are those of the very file in the directory, and every one of the five ships with it.
    for e in assets:
        shipped = os.path.join(comp_dir, os.path.basename(e[0]))
        if os.path.isfile(shipped):
            sha = lambda q: hashlib.sha256(open(q, "rb").read()).hexdigest()
            if sha(shipped) != sha(os.path.join(repo, e[0])):
                comp_failed.append("%s: the file in %s is not the font %s that the licences are recorded for" % (os.path.basename(e[0]), comp_dir, e[0]))
        fonts_dir = os.path.join(repo, os.path.dirname(e[0]))
        ship = sorted(f for f in os.listdir(fonts_dir) if f.startswith("SymbolsNerdFont-") and f.endswith(".txt"))
        have = sorted(os.path.basename(x) for x in e[2])
        if len(ship) != 5 or ship != have:
            comp_failed.append("%s: its licence files in [assets] (%s) are not the five SymbolsNerdFont-*.txt of the font directory (%s)" % (e[0], ", ".join(have), ", ".join(ship)))
        for f in ship:
            if os.path.getsize(os.path.join(fonts_dir, f)) == 0:
                comp_failed.append("%s is empty" % f)
            # beside the font in DIR: present, and the repository's text
            beside = os.path.join(comp_dir, f)
            if not os.path.isfile(beside):
                comp_failed.append("%s: %s is not beside the font in %s" % (e[0], f, comp_dir))
            elif open(beside, "rb").read() != open(os.path.join(fonts_dir, f), "rb").read():
                comp_failed.append("%s: %s in %s is not the repository's licence text" % (e[0], f, comp_dir))
        # an offline zip in DIR carries the font and the licences too
        import glob, zipfile
        for zp in sorted(glob.glob(os.path.join(comp_dir, "ferrum-components-*.zip"))):
            zn = os.path.basename(zp)
            try:
                with zipfile.ZipFile(zp) as zf:
                    names = set(zf.namelist())
                    for f in ship + [os.path.basename(e[0])]:
                        if f not in names:
                            comp_failed.append("%s: %s is not in the zip" % (zn, f))
                        elif zf.getinfo(f).file_size == 0:
                            comp_failed.append("%s: %s is empty in the zip" % (zn, f))
            except zipfile.BadZipFile:
                comp_failed.append("%s is not a readable zip" % zn)
    print("%d component(s) checked: %s" % (len(comp_files), ", ".join(sorted(comp_files)) or "none"))
    for f in comp_failed:
        asset_failed.append(f)
print("%d bundled asset(s) checked: %s" % (len(assets), "; ".join(sorted({e[1] for e in assets if e})) or "none"))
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

# ---- the third-party notices (scripts/third-party-notices.sh) -------------------------------------
# Default mode (every crate, no -p): THIRD-PARTY-NOTICES.txt at the root is what the script writes now.
# --components DIR holding grammar libraries: ferrum-grammars-NOTICES.txt beside them and in each offline
# zip, and it is what the script writes now. (Not checked with -p: that is a partial run.)
NOTICE_PROBLEMS=()
if [ -z "$COMPONENTS" ] && [ "${#ROOTS[@]}" = 0 ]; then
  if [ ! -f "$REPO/THIRD-PARTY-NOTICES.txt" ]; then
    NOTICE_PROBLEMS+=("THIRD-PARTY-NOTICES.txt is missing: run scripts/third-party-notices.sh --out THIRD-PARTY-NOTICES.txt")
  else
    bash "$REPO/scripts/third-party-notices.sh" --out "$META.notices" || NOTICE_PROBLEMS+=("scripts/third-party-notices.sh failed (see above)")
    if [ -f "$META.notices" ] && ! cmp -s "$META.notices" "$REPO/THIRD-PARTY-NOTICES.txt"; then
      NOTICE_PROBLEMS+=("THIRD-PARTY-NOTICES.txt is out of date (a dependency changed): run scripts/third-party-notices.sh --out THIRD-PARTY-NOTICES.txt and commit it")
    fi
  fi
elif [ -n "$COMPONENTS" ] && grep -q '^grammars-' "$COMPONENTS/components.tsv"; then
  NOTE="ferrum-grammars-NOTICES.txt"
  bash "$REPO/scripts/third-party-notices.sh" --grammars --out "$META.notices" || NOTICE_PROBLEMS+=("scripts/third-party-notices.sh --grammars failed (see above)")
  if [ -f "$META.notices" ]; then
    if [ ! -s "$COMPONENTS/$NOTE" ]; then
      NOTICE_PROBLEMS+=("$NOTE is not beside the grammar libraries in $COMPONENTS (release-components.sh writes it)")
    elif ! cmp -s "$META.notices" "$COMPONENTS/$NOTE"; then
      NOTICE_PROBLEMS+=("$NOTE in $COMPONENTS is not what scripts/third-party-notices.sh --grammars writes now")
    fi
    for zp in "$COMPONENTS"/ferrum-components-*.zip; do
      [ -f "$zp" ] || continue
      ZR="$(python3 -I -c '
import sys, zipfile
try:
    with zipfile.ZipFile(sys.argv[1]) as z:
        try:
            data = z.read(sys.argv[2])
        except KeyError:
            print("missing"); sys.exit(0)
    print("same" if data == open(sys.argv[3], "rb").read() else "different")
except zipfile.BadZipFile:
    print("unreadable")' "$zp" "$NOTE" "$META.notices")"
      case "$ZR" in
        same) ;;
        missing) NOTICE_PROBLEMS+=("$(basename "$zp"): $NOTE is not in the zip");;
        different) NOTICE_PROBLEMS+=("$(basename "$zp"): $NOTE in the zip is not what scripts/third-party-notices.sh --grammars writes now");;
        *) NOTICE_PROBLEMS+=("$(basename "$zp") is not a readable zip");;
      esac
    done
  fi
fi
# --components DIR holding language servers: the list they come from is in order, each file is the
# listed version's, and their notices are beside them with each server's section.
LSP_CHECKED=0
if [ -n "$COMPONENTS" ] && grep -q '^lsp-' "$COMPONENTS/components.tsv"; then
  LSP_CHECKED=1
  LSP_PINS="${FERRUM_TEST_LSP_PINS:-$REPO/scripts/lsp-servers.tsv}"
  LSP_NOTE="ferrum-language-servers-NOTICES.txt"
  LSP_SEVERAL=" $(sed -n 's/^pub const LSP_TREES: \[(&str, &str, &str); [0-9]*\] = \[\(.*\)\];$/\1/p' "$REPO/crates/ferrum-components/src/rules.rs" | tr -d '"() ' | awk -F, '{ for (i = 1; i + 2 <= NF; i += 3) printf "%s ", $i }')"
  if ! bash "$REPO/scripts/check-lsp-pins.sh" > /dev/null; then
    NOTICE_PROBLEMS+=("scripts/check-lsp-pins.sh failed (see above): the language servers' licences are not checked")
  else
    [ -s "$COMPONENTS/$LSP_NOTE" ] || NOTICE_PROBLEMS+=("$LSP_NOTE is not beside the language servers in $COMPONENTS (release-components.sh writes it)")
    while IFS=$'\t' read -r lid lfile _; do
      case "$lid" in lsp-*) ;; *) continue;; esac
      lfile="${lfile%$'\r'}"
      # the server of the id: the listed one whose name the id starts with and whose platform follows
      lfound=0
      while IFS=$'\t' read -r _ lname lversion lspdx _; do
        case "$lid" in "lsp-$lname-"*) ;; *) continue;; esac
        lplatform="${lid#"lsp-$lname-"}"
        lwant="ferrum-lsp-$lname-$lversion-$lplatform"
        case "$lplatform" in windows-*) lwant="$lwant.exe";; esac
        # a server of several files is one archive on every platform
        case "$LSP_SEVERAL" in *" $lname "*) lwant="ferrum-lsp-$lname-$lversion-$lplatform.tar.gz";; esac
        [ "$lfile" = "$lwant" ] || continue
        lfound=1
        if [ -s "$COMPONENTS/$LSP_NOTE" ]; then
          grep -qxF -- "$lname $lversion" "$COMPONENTS/$LSP_NOTE" && grep -qxF -- "Licence: $lspdx" "$COMPONENTS/$LSP_NOTE" && grep -qxF -- "  $lfile" "$COMPONENTS/$LSP_NOTE" && grep -q -- "^---- $lname: " "$COMPONENTS/$LSP_NOTE" \
            || NOTICE_PROBLEMS+=("$lid: $LSP_NOTE has no section for $lname $lversion with its licence ($lspdx), the file $lfile and a licence text")
        fi
      done < <(grep '^server'$'\t' "$LSP_PINS")
      [ "$lfound" = 1 ] || NOTICE_PROBLEMS+=("$lid: $lfile is not the file of a server and version in scripts/lsp-servers.tsv: its licence is not known")
    done < "$COMPONENTS/components.tsv"
  fi
fi
if [ "${#NOTICE_PROBLEMS[@]}" -gt 0 ]; then
  echo "${#NOTICE_PROBLEMS[@]} notice problem(s):"
  printf '  %s\n' "${NOTICE_PROBLEMS[@]}"
  exit 1
elif [ -z "$COMPONENTS" ] && [ "${#ROOTS[@]}" = 0 ]; then
  echo "THIRD-PARTY-NOTICES.txt is current"
elif [ -n "$COMPONENTS" ] && grep -q '^grammars-' "$COMPONENTS/components.tsv"; then
  echo "ferrum-grammars-NOTICES.txt is beside the grammar libraries and in every zip, and current"
fi
[ "$LSP_CHECKED" = 0 ] || echo "ferrum-language-servers-NOTICES.txt is beside the language servers and names each one's version, licence and licence text"
exit "$RC"
