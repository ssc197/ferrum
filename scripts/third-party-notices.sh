#!/usr/bin/env bash
# Write the third-party licence notices of what Ferrum ships (THIRD-PARTY-NOTICES.txt).
#
# Usage: scripts/third-party-notices.sh [--out FILE] [--grammars]
#   --out FILE    write FILE (default: standard output)
#   --grammars    the notice of the four grammar libraries only (ferrum-grammars-NOTICES.txt): the
#                 grammar crates of the groups web, systems, scripting and data (the `dep:` entries of
#                 the group features of package ferrum-grammar-pack, read from cargo metadata, so no
#                 list is kept here), what they are built from, and the Rust standard library.
#                 Without it: every crate of the editor (package ferrum) and the remote server
#                 (package ferrum-server) with the default features (a superset of every shipped
#                 build: the Windows build has the grammars inside, the Linux build loads them as
#                 components), the grammar crates, and the Rust standard library.
#
# One section per crate: name, version, licence expression, where it comes from, then each licence
# file the crate ships (LICENSE*, LICENCE*, COPYING*, NOTICE*, UNLICENSE*, COPYRIGHT*, also in a folder
# named licenses). A crate that ships none gets its SPDX expression and the standard text of that
# licence (with the crate's authors as the copyright holders). A text of over 4 KB that is byte for
# byte the same as an earlier one (the Apache-2.0 text) is printed once and referred to afterwards.
# The Rust standard library has a section of its own (MIT OR Apache-2.0).
# Not here: the language servers Ferrum can install. They are not built from this workspace; their
# notices (ferrum-language-servers-NOTICES.txt) are written by scripts/fetch-lsp-servers.sh from
# scripts/lsp-servers.tsv, and the header of this file's output names that file.
# Which crates: the normal (not build, not dev) dependencies of the roots, transitively, for every
# platform; the workspace's own crates (the project's licence) are not listed.
# The output depends only on Cargo.lock and the downloaded sources: stable order, no paths of this
# machine, no date. It works offline from the registry sources cargo already downloaded and fails,
# naming the crate, when a crate's source is not there (run `cargo fetch`) or when a crate with no
# licence file has a licence this script has no standard text for. Needs cargo and python3.
# The texts committed under packaging/licenses must be for the versions in use: a crate's
# <crate>-<version>-LICENSE.txt for the version in Cargo.lock, musl-<version>-COPYRIGHT.txt for the
# musl of the toolchain's x86_64-unknown-linux-musl target (its self-contained libc.a); any other
# version fails the script, naming the file. Without that target installed the musl version is not
# compared (a note says so). For this script's own tests only: FERRUM_TEST_NOTICES_LICENSES (another
# folder of licence texts) and FERRUM_TEST_NOTICES_MUSL_LIBC (another libc.a).
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT=""
GRAMMARS=0
while [ $# -gt 0 ]; do
  case "$1" in
    --out) [ $# -ge 2 ] && [ -n "$2" ] || { echo "--out needs a file" >&2; exit 2; }; OUT="$2"; shift 2;;
    --grammars) GRAMMARS=1; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) echo "unknown argument: $1" >&2; exit 2;;
  esac
done
if ! command -v cargo >/dev/null 2>&1 && [ -x "${CARGO_HOME:-$HOME/.cargo}/bin/cargo" ]; then
  PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"; export PATH
fi
command -v cargo >/dev/null 2>&1 || { echo "third-party-notices: cargo is not installed" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "third-party-notices: python3 is not installed" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-notices.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
( cd "$REPO" && cargo metadata --format-version 1 --locked --offline > "$TMP/meta.json" ) \
  || { echo "third-party-notices: cargo metadata failed (offline, --locked): are the dependencies downloaded (cargo fetch) and Cargo.lock current?" >&2; exit 1; }

LICENSE_TEXTS="${FERRUM_TEST_NOTICES_LICENSES:-$REPO/packaging/licenses}"
MUSL_LIBC="${FERRUM_TEST_NOTICES_MUSL_LIBC:-}"
if [ -z "$MUSL_LIBC" ]; then
  MUSL_LIBC="$( (cd "$REPO" && rustc --print sysroot) 2>/dev/null || true)/lib/rustlib/x86_64-unknown-linux-musl/lib/self-contained/libc.a"
fi

python3 -I - "$TMP/meta.json" "$GRAMMARS" "$REPO/crates/ferrum-gfx/fonts/SymbolsNerdFont-Apache-2.0.txt" "$LICENSE_TEXTS" "$MUSL_LIBC" > "$TMP/out.txt" <<'PY'
import json, os, re, sys

meta_path, grammars, apache_path, lic_dir, musl_libc = sys.argv[1], sys.argv[2] == "1", sys.argv[3], sys.argv[4], sys.argv[5]
meta = json.load(open(meta_path, encoding="utf-8"))
pkgs = {p["id"]: p for p in meta["packages"]}
# the musl whose COPYRIGHT is committed and printed (the static ferrum-server links it)
MUSL = "1.2.5"


def die(msg):
    print("third-party-notices: " + msg, file=sys.stderr)
    sys.exit(1)


# ---- the committed licence texts are for the versions in use -------------------------------------
locked = {}
for p in meta["packages"]:
    locked.setdefault(p["name"], set()).add(p["version"])
for fn in sorted(os.listdir(lic_dir)):
    if fn == "SOURCES.txt":
        continue
    m = re.match(r"^musl-(.+)-COPYRIGHT\.txt$", fn)
    if m:
        if m.group(1) != MUSL:
            die("packaging/licenses/%s is for musl %s, but this script prints musl %s: update the text and MUSL together" % (fn, m.group(1), MUSL))
        continue
    m = re.match(r"^(.+?)-(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]*)?)-LICENSE\.txt$", fn)
    if not m:
        die("packaging/licenses/%s is not named <crate>-<version>-LICENSE.txt or musl-<version>-COPYRIGHT.txt" % fn)
    name, version = m.group(1), m.group(2)
    if name not in locked:
        die("packaging/licenses/%s is for %s, which is not in Cargo.lock: remove it (and its line in SOURCES.txt)" % (fn, name))
    if version not in locked[name]:
        die("packaging/licenses/%s is for %s %s, but Cargo.lock has %s: commit the text of that version (and update SOURCES.txt)" % (fn, name, version, ", ".join(sorted(locked[name]))))
if not grammars:
    if os.path.isfile(musl_libc):
        found = sorted(set(v.decode() for v in re.findall(rb"\x00(\d+\.\d+\.\d+)\x00", open(musl_libc, "rb").read())))
        if MUSL not in found:
            die("musl-%s-COPYRIGHT.txt is for musl %s, but the toolchain's musl is %s: commit that version's COPYRIGHT and update MUSL" % (MUSL, MUSL, ", ".join(found) or "unknown"))
    else:
        print("third-party-notices: note: the x86_64-unknown-linux-musl target is not installed, so the musl version (%s) was not compared with the toolchain's" % MUSL, file=sys.stderr)


# ---- which crates ------------------------------------------------------------------------------
workspace = {p["name"]: p["id"] for p in meta["packages"] if p["source"] is None}
pack = pkgs.get(workspace.get("ferrum-grammar-pack", ""))
if pack is None:
    die("package ferrum-grammar-pack is not in the workspace")
grammar_names = set()
for g in ("web", "systems", "scripting", "data"):
    deps = [f[4:] for f in pack["features"].get(g, []) if f.startswith("dep:")]
    if not deps:
        die("package ferrum-grammar-pack has no feature %s naming grammar crates" % g)
    grammar_names.update(deps)
roots = []
if not grammars:
    for r in ("ferrum", "ferrum-server"):
        if r not in workspace:
            die("package %s is not in the workspace" % r)
        roots.append(workspace[r])
for name in sorted(grammar_names):
    found = [p["id"] for p in meta["packages"] if p["name"] == name and p["source"] is not None]
    if not found:
        die("grammar crate %s is not in Cargo.lock" % name)
    roots.extend(found)
normal = {
    n["id"]: [d["pkg"] for d in n["deps"] if any(k.get("kind") is None for k in d.get("dep_kinds", [{}]))]
    for n in meta["resolve"]["nodes"]
}
seen, todo = set(), list(roots)
while todo:
    i = todo.pop()
    if i in seen:
        continue
    seen.add(i)
    todo.extend(normal.get(i, []))
crates = sorted((pkgs[i] for i in seen if pkgs[i]["source"] is not None), key=lambda p: (p["name"], p["version"]))

# ---- standard texts ----------------------------------------------------------------------------
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""
ISC = """Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE."""
BSD2 = """Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""
BSD3 = BSD2.replace(
    "\nTHIS SOFTWARE IS PROVIDED",
    """
3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED""",
    1,
)
ZLIB = """This software is provided 'as-is', without any express or implied
warranty. In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software
   in a product, an acknowledgment in the product documentation would be
   appreciated but is not required.
2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.
3. This notice may not be removed or altered from any source distribution."""
BSL = """Boost Software License - Version 1.0 - August 17th, 2003

Permission is hereby granted, free of charge, to any person or organization
obtaining a copy of the software and accompanying documentation covered by
this license (the "Software") to use, reproduce, display, distribute,
execute, and transmit the Software, and to prepare derivative works of the
Software, and to permit third-parties to whom the Software is furnished to
do so, all subject to the following:

The copyright notices in the Software and this entire statement, including
the above license grant, this restriction and the following disclaimer,
must be included in all copies of the Software, in whole or in part, and
all derivative works of the Software, unless such copies or derivative
works are solely in the form of machine-executable object code generated by
a source language processor.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE, TITLE AND NON-INFRINGEMENT. IN NO EVENT
SHALL THE COPYRIGHT HOLDERS OR ANYONE DISTRIBUTING THE SOFTWARE BE LIABLE
FOR ANY DAMAGES OR OTHER LIABILITY, WHETHER IN CONTRACT, TORT OR OTHERWISE,
ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE."""
if not os.path.isfile(apache_path):
    die("the Apache-2.0 text is missing: " + os.path.basename(apache_path))
APACHE = open(apache_path, encoding="utf-8").read()
# (text, whether the text starts with a copyright line to fill in)
STANDARD = {
    "MIT": (MIT, True),
    "ISC": (ISC, True),
    "BSD-2-Clause": (BSD2, True),
    "BSD-3-Clause": (BSD3, True),
    "Zlib": (ZLIB, True),
    "BSL-1.0": (BSL, True),
    "Apache-2.0": (APACHE, False),
}


def norm(text):
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    return "\n".join(l.rstrip() for l in text.split("\n")).strip("\n") + "\n"


def alternatives(expr):
    """The simple licence ids an expression could be taken under, in order of preference."""
    return [t for t in re.findall(r"[A-Za-z0-9.+\-]+", expr.replace("/", " OR ")) if t not in ("AND", "OR", "WITH")]


# ---- licence files of a crate --------------------------------------------------------------------
NAME = re.compile(r"^(LICEN[SC]E|COPYING|NOTICE|UNLICENSE|COPYRIGHT)([-_. ].*)?$", re.I)
SKIP_EXT = (".rs", ".toml", ".json", ".py", ".c", ".h", ".js", ".lock", ".yml", ".yaml")


def licence_files(pkg):
    root = os.path.dirname(pkg["manifest_path"])
    if not os.path.isdir(root):
        die("the source of %s %s is not available (%s is missing): run `cargo fetch`" % (pkg["name"], pkg["version"], "its registry directory"))
    found = []
    for f in sorted(os.listdir(root)):
        p = os.path.join(root, f)
        if os.path.isfile(p) and NAME.match(f) and not f.lower().endswith(SKIP_EXT):
            found.append((f, p))
    lf = pkg.get("license_file")
    if lf:
        p = os.path.normpath(os.path.join(root, lf))
        if os.path.isfile(p) and not any(q == p for _, q in found):
            found.append((os.path.relpath(p, root).replace(os.sep, "/"), p))
    for d in sorted(os.listdir(root)):
        dp = os.path.join(root, d)
        if os.path.isdir(dp) and d.lower() in ("licenses", "licences", "license", "licence"):
            for f in sorted(os.listdir(dp)):
                p = os.path.join(dp, f)
                if os.path.isfile(p) and not f.lower().endswith(SKIP_EXT):
                    found.append((d + "/" + f, p))
    return found


def holders(pkg):
    names = []
    for a in pkg.get("authors") or []:
        a = re.sub(r"\s*<[^>]*>", "", a).strip()
        if a and a not in names:
            names.append(a)
    return ", ".join(names) if names else "the authors of " + pkg["name"]


# ---- the output --------------------------------------------------------------------------------
BAR = "=" * 78
out = []
w = out.append
if grammars:
    w("Ferrum: third-party notices for the syntax-highlighting grammar libraries\n")
    w("The four libraries (ferrum-grammars-web, -systems, -scripting and -data) contain the tree-sitter\n"
      "grammar crates listed below and what they are built from, and the Rust standard library. Each crate\n"
      "is used under the licence named in its section; the licence texts follow.\n")
else:
    w("Ferrum: third-party notices\n")
    w("Ferrum itself is distributed under its own licence (see the LICENSE file of the source repository).\n"
      "It contains, or (the remote server and the grammar libraries, which are components) is delivered\n"
      "with, the third-party software below. Each crate is used under the licence named in its section;\n"
      "the licence texts follow. The fonts have their own notices (OFL-*.txt, SymbolsNerdFont-*.txt).\n"
      "The language servers Ferrum can install are downloads, each the program its project published;\n"
      "their notices are ferrum-language-servers-NOTICES.txt.\n")
w(("%d crates, then " % len(crates)) + ("" if grammars else "musl libc and ") + "the Rust standard library. A licence text over 4 KB that repeats an earlier one is\n"
  "not printed again; its section says where it is.\n")
printed = {}
for p in crates:
    lic = p.get("license")
    if not lic:
        die("%s %s has no licence field" % (p["name"], p["version"]))
    files = licence_files(p)
    w("\n" + BAR + "\n")
    w("%s %s\n" % (p["name"], p["version"]))
    w("Licence: %s\n" % lic)
    w("Source: https://crates.io/crates/%s/%s\n" % (p["name"], p["version"]))
    if p.get("repository"):
        w("Repository: %s\n" % p["repository"])
    w(BAR + "\n")
    if not files and os.path.isfile(os.path.join(lic_dir, "%s-%s-LICENSE.txt" % (p["name"], p["version"]))):
        # the upstream licence text of exactly this version, committed under packaging/licenses
        w("\nThis crate ships no licence file. The licence text of its upstream repository at this version follows.\n")
        w("\n--- LICENSE (upstream) ---\n\n")
        w(norm(open(os.path.join(lic_dir, "%s-%s-LICENSE.txt" % (p["name"], p["version"])), encoding="utf-8").read()))
        continue
    if not files:
        if re.search(r"\bAND\b", lic):
            die("%s %s ships no licence file and its licence %s needs every part: add its text to packaging/licenses" % (p["name"], p["version"], lic))
        # the first of the preferred licences the expression offers
        alts = alternatives(lic)
        for alt in ("MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "BSL-1.0"):
            if alt in alts:
                break
        else:
            die("%s %s ships no licence file and its licence %s has no standard text in this script" % (p["name"], p["version"], lic))
        text, copyright = STANDARD[alt]
        w("\nThis crate ships no licence file. It declares the licence %s; its standard text follows.\n\n" % lic)
        if copyright:
            w("Copyright (c) %s\n\n" % holders(p))
        w(norm(text))
        continue
    for name, path in files:
        text = norm(open(path, encoding="utf-8", errors="replace").read())
        w("\n--- %s ---\n\n" % name)
        if len(text) > 4096 and text in printed:
            w("(the same text as %s of %s, above)\n" % printed[text])
        else:
            if len(text) > 4096:
                printed[text] = (name, "%s %s" % (p["name"], p["version"]))
            w(text)
# musl libc: the static ferrum-server (and its aarch64 twin) is linked against it (build-server.sh); the full
# notices only. The text is committed (packaging/licenses/SOURCES.txt names its source and version).
if not grammars:
    musl = os.path.join(lic_dir, "musl-%s-COPYRIGHT.txt" % MUSL)
    if not os.path.isfile(musl):
        die("packaging/licenses/musl-%s-COPYRIGHT.txt is missing" % MUSL)
    w("\n" + BAR + "\n")
    w("musl libc %s (linked statically into the ferrum-server component)\n" % MUSL)
    w("Licence: MIT (with the notices of the parts that differ, below)\n")
    w("Source: https://musl.libc.org/\n")
    w(BAR + "\n")
    w("\n--- COPYRIGHT ---\n\n" + norm(open(musl, encoding="utf-8").read()))
# The vendor logos of the agent marks (assets/marks/): the full
# notices only (the editor embeds them).
if not grammars:
    w("\n" + BAR + "\n")
    w("The vendor logos of the agent marks (assets/marks/ of the source repository)\n")
    w("Licence: none granted; trademarks of their owners, shown only to identify the products\n")
    w(BAR + "\n")
    w("\nclaude.svg: the Claude Code logo, a trademark of its owner (Anthropic). Shown unaltered, only scaled.\n"
      "codex-color.png: the Codex logo, a trademark of its owner (OpenAI). Shown with the white background\n"
      "tile of the supplied file removed, cropped to the cloud\n"
      "and centred in a square; the cloud's antialiased edge is re-derived without the white, and the rest\n"
      "of the cloud is the file's own, only scaled.\n"
      "Both files are the vendors' own logo files. They are shown only to identify the two\n"
      "built-in agents, Claude Code and Codex; no endorsement of Ferrum by either company is implied. The\n"
      "setting ferrum.agent.vendorLogos (false) replaces them with Ferrum's own drawn marks.\n")
# The Rust standard library.
w("\n" + BAR + "\n")
w("The Rust standard library (std, core and alloc, with the crates it is built from)\n")
w("Licence: MIT OR Apache-2.0\n")
w("Source: https://github.com/rust-lang/rust\n")
w("The list of its third-party components: https://github.com/rust-lang/rust/blob/master/COPYRIGHT\n")
w(BAR + "\n")
w("\n--- MIT ---\n\nCopyright (c) The Rust Project Developers\n\n" + norm(MIT))
apache = norm(APACHE)
if apache in printed:
    w("\n--- Apache-2.0 ---\n\n(the same text as %s of %s, above)\n" % printed[apache])
else:
    w("\n--- Apache-2.0 ---\n\n" + apache)
sys.stdout.write("".join(out))
PY
if [ -n "$OUT" ]; then
  mkdir -p "$(dirname "$OUT")"
  cp -f "$TMP/out.txt" "$OUT"
else
  cat "$TMP/out.txt"
fi
