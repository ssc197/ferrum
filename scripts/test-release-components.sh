#!/usr/bin/env bash
# Tests for components-manifest.sh, check-built-manifest.sh, release-components.sh, the language
# server list (check-lsp-pins.sh, fetch-lsp-servers.sh) and the component options of package-linux.sh. Everything happens in a temporary directory (never the
# real dist/); small stand-in files and stand-in ferrum stubs are used where a real build is not
# needed. The real x86_64 build runs once at the end (several minutes the first time), with its
# own cargo target directory under the temporary directory, so target/ of the checkout is left
# as it was (the server build uses the usual target directory: it is a reproducible build of the
# same sources). Set FERRUM_TEST_TARGET_DIR to keep that directory between runs.
# The network is never used: the language servers of these tests are small stand-ins, listed in a
# stand-in list and put into a stand-in cache (the real list is only checked, offline).
#
# Usage: scripts/test-release-components.sh [--full]
#   (no flag)  the quick run: everything except the real build
#   --full     also run the real build (about 25 minutes), and so the zip, cargo and binary checks
# --full needs zip and unzip.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
QUICK=1
case "${1:-}" in
  "") ;;
  --full) QUICK=0;;
  *) echo "usage: scripts/test-release-components.sh [--full]" >&2; exit 2;;
esac
T="$(mktemp -d "${TMPDIR:-/tmp}/test-release-components.XXXXXX")"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok: $*"; }
# expect_fail <message fragment> <command...>: the command must fail AND say why.
expect_fail() {
  local why="$1"; shift
  if "$@" > "$T/xout" 2>&1; then fail "succeeded, should have failed with '$why': $*"; fi
  grep -qF -- "$why" "$T/xout" || { cat "$T/xout" >&2; fail "failed, but not with '$why': $*"; }
}
CHECK=(bash "$REPO/scripts/check-built-manifest.sh")
PACK=(bash "$REPO/scripts/package-linux.sh")
REL=(bash "$REPO/scripts/release-components.sh")

# 1. the manifest writer's own test
bash "$REPO/scripts/components-manifest.sh" --self-test | grep -qx ok || fail "components-manifest.sh --self-test"
pass "components-manifest.sh --self-test"

# 2. a stand-in directory: lines parse, hashes are right, a stray file is ignored
mkdir "$T/files"
head -c 1000 /dev/zero | tr '\0' 'a' > "$T/files/ferrum-server-1.2.3-x86_64"
head -c 700 /dev/zero | tr '\0' 'b' > "$T/files/SymbolsNerdFontMono-Regular.ttf"
echo stray > "$T/files/notes.txt"
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/files" > "$T/files.tsv"
[ "$(wc -l < "$T/files.tsv")" = 2 ] || fail "expected 2 manifest lines"
[ "$(cut -f4 "$T/files.tsv" | head -1)" = "$(sha256sum "$T/files/ferrum-server-1.2.3-x86_64" | cut -d' ' -f1)" ] || fail "server hash"
[ "$(cut -f3 "$T/files.tsv" | tail -1)" = 700 ] || fail "font size"
pass "manifest lines for stand-in files"
mkdir "$T/empty"
expect_fail "no component file" bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/empty"
pass "a directory without component files fails, and says why"

# 2'. check-components-dir.sh: a directory that travelled holds the files its list describes
DIRCHECK=(bash "$REPO/scripts/check-components-dir.sh")
mkdir "$T/cd"
cp "$T/files/ferrum-server-1.2.3-x86_64" "$T/files/SymbolsNerdFontMono-Regular.ttf" "$T/cd/"
printf 'a language server' > "$T/cd/ferrum-lsp-ty-9.8.7-linux-x86_64"
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/cd" > "$T/cd/components.tsv"
[ "$(wc -l < "$T/cd/components.tsv")" = 3 ] || fail "the stand-in directory should have 3 lines"
CDSHA="$(sha256sum "$T/cd/components.tsv" | cut -d' ' -f1)"
"${DIRCHECK[@]}" "$T/cd" | grep -qx "ok: the 3 files of $T/cd are those components.tsv lists" || fail "check-components-dir.sh on a complete directory"
"${DIRCHECK[@]}" "$T/cd" --manifest-sha256 "$CDSHA" > /dev/null || fail "check-components-dir.sh with the list's own SHA-256"
expect_fail "it is not the list that was built" "${DIRCHECK[@]}" "$T/cd" --manifest-sha256 "$(printf 'other' | sha256sum | cut -d' ' -f1)"
expect_fail "is not a SHA-256" "${DIRCHECK[@]}" "$T/cd" --manifest-sha256 abc
# the language server files may be left behind, the others may not
mv "$T/cd/ferrum-lsp-ty-9.8.7-linux-x86_64" "$T/"
expect_fail "ferrum-lsp-ty-9.8.7-linux-x86_64 is not in" "${DIRCHECK[@]}" "$T/cd"
"${DIRCHECK[@]}" --without-language-servers "$T/cd" | grep -q '^ok: the 2 files .* (1 language server files are not there and were not checked)$' || fail "--without-language-servers does not accept a directory without the language server files"
printf 'another program!!' > "$T/cd/ferrum-lsp-ty-9.8.7-linux-x86_64"
expect_fail "lsp-ty-linux-x86_64: ferrum-lsp-ty-9.8.7-linux-x86_64 has the SHA-256" "${DIRCHECK[@]}" --without-language-servers "$T/cd"
mv -f "$T/ferrum-lsp-ty-9.8.7-linux-x86_64" "$T/cd/"
mv "$T/cd/SymbolsNerdFontMono-Regular.ttf" "$T/"
expect_fail "symbols-font: SymbolsNerdFontMono-Regular.ttf is not in" "${DIRCHECK[@]}" --without-language-servers "$T/cd"
# a file of another size, and of the same size with other bytes
head -c 701 /dev/zero | tr '\0' 'b' > "$T/cd/SymbolsNerdFontMono-Regular.ttf"
expect_fail "has 701 bytes, the list says 700" "${DIRCHECK[@]}" "$T/cd"
head -c 700 /dev/zero | tr '\0' 'c' > "$T/cd/SymbolsNerdFontMono-Regular.ttf"
expect_fail "symbols-font: SymbolsNerdFontMono-Regular.ttf has the SHA-256" "${DIRCHECK[@]}" "$T/cd"
mv -f "$T/SymbolsNerdFontMono-Regular.ttf" "$T/cd/"
# a list that names a file outside the directory, an id twice, a development output, no list
cp "$T/cd/components.tsv" "$T/cd.tsv"
sed 's|^symbols-font\t[^\t]*|symbols-font\t../files/SymbolsNerdFontMono-Regular.ttf|' "$T/cd.tsv" > "$T/cd/components.tsv"
expect_fail "bad file name" "${DIRCHECK[@]}" "$T/cd"
{ cat "$T/cd.tsv"; head -1 "$T/cd.tsv"; } > "$T/cd/components.tsv"
expect_fail "is listed twice" "${DIRCHECK[@]}" "$T/cd"
cp "$T/cd.tsv" "$T/cd/components.tsv"
echo 'server-aarch64: not built' > "$T/cd/.incomplete"
expect_fail "marked .incomplete" "${DIRCHECK[@]}" "$T/cd"
rm "$T/cd/.incomplete"
expect_fail "no component list" "${DIRCHECK[@]}" "$T/empty"
"${DIRCHECK[@]}" "$T/cd" > /dev/null || fail "the stand-in directory no longer passes after the checks above"
pass "check-components-dir.sh: every listed file by size and SHA-256, the list by its own SHA-256, language server files optional on request"

# 2a. grammar libraries: one line per group after the font; a second file for a group is refused
mkdir "$T/gram"
cp "$T/files/ferrum-server-1.2.3-x86_64" "$T/files/SymbolsNerdFontMono-Regular.ttf" "$T/gram/"
for g in data web systems scripting; do printf 'lib %s' "$g" > "$T/gram/ferrum-grammars-$g-1.2.3-linux-x86_64.so"; done
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/gram" > "$T/gram.tsv"
[ "$(cut -f1 "$T/gram.tsv" | tr '\n' ' ')" = "server-x86_64 symbols-font grammars-web grammars-systems grammars-scripting grammars-data " ] || fail "grammar ids or their order"
[ "$(awk -F'\t' '$1 == "grammars-web" {print $2 " " $3}' "$T/gram.tsv")" = "ferrum-grammars-web-1.2.3-linux-x86_64.so 7" ] || fail "grammars-web line"
cp "$T/gram/ferrum-grammars-web-1.2.3-linux-x86_64.so" "$T/gram/ferrum-grammars-web-1.2.3-windows-x86_64.dll"
expect_fail "more than one file for grammars-web" bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/gram"
pass "manifest lines for the four grammar groups, and a doubled group is refused"

# 2b. check-licenses.sh --components: the font's five licence files must be beside the font, and in
#     an offline zip; a file that is not a manifest file is no component (stand-ins, no build)
FD="$REPO/crates/ferrum-gfx/fonts"
mkdir "$T/lic"
cp "$FD/SymbolsNerdFontMono-Regular.ttf" "$FD"/SymbolsNerdFont-*.txt "$T/lic/"
font_line="$(bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/lic")"
printf '%s\n' "$font_line" > "$T/lic/components.tsv"
python3 -I - "$T/lic" "$FD" <<'PYZ'
import glob, os, sys, zipfile
d, fd = sys.argv[1:3]
with zipfile.ZipFile(os.path.join(d, "ferrum-components-1.2.3-linux-x86_64.zip"), "w") as z:
    for f in ["SymbolsNerdFontMono-Regular.ttf"] + sorted(os.path.basename(p) for p in glob.glob(fd + "/SymbolsNerdFont-*.txt")):
        z.write(os.path.join(d, f), f)
PYZ
LIC=(bash "$REPO/scripts/check-licenses.sh" --components)
"${LIC[@]}" "$T/lic" > "$T/lic.out" 2>&1 || { cat "$T/lic.out" >&2; fail "check-licenses.sh --components on a complete stand-in directory"; }
rm "$T/lic/SymbolsNerdFont-NOTICE.txt"
expect_fail "SymbolsNerdFont-NOTICE.txt is not beside the font" "${LIC[@]}" "$T/lic"
cp "$FD/SymbolsNerdFont-NOTICE.txt" "$T/lic/"
python3 -I - "$T/lic" <<'PYZ'
import os, sys, zipfile
d = sys.argv[1]
src = os.path.join(d, "ferrum-components-1.2.3-linux-x86_64.zip")
with zipfile.ZipFile(src) as zi, zipfile.ZipFile(src + ".new", "w") as zo:
    for n in zi.namelist():
        if n != "SymbolsNerdFont-LICENSE.txt":
            zo.writestr(n, zi.read(n))
os.replace(src + ".new", src)
PYZ
expect_fail "SymbolsNerdFont-LICENSE.txt is not in the zip" "${LIC[@]}" "$T/lic"
# the four grammar groups are checked against their grammar crates; an unknown id has no rule
rm -f "$T/lic"/*.zip
for g in web systems scripting data; do printf 'lib %s' "$g" > "$T/lic/ferrum-grammars-$g-1.2.3-linux-x86_64.so"; done
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/lic" > "$T/lic/components.tsv"
# the grammar libraries need their notice beside them (and in a zip, when there is one)
expect_fail "ferrum-grammars-NOTICES.txt is not beside the grammar libraries" "${LIC[@]}" "$T/lic"
bash "$REPO/scripts/third-party-notices.sh" --grammars --out "$T/lic/ferrum-grammars-NOTICES.txt"
"${LIC[@]}" "$T/lic" > "$T/lic.out" 2>&1 || { cat "$T/lic.out" >&2; fail "check-licenses.sh --components with the four grammar groups"; }
echo "stale" > "$T/lic/ferrum-grammars-NOTICES.txt"
expect_fail "is not what scripts/third-party-notices.sh --grammars writes now" "${LIC[@]}" "$T/lic"
bash "$REPO/scripts/third-party-notices.sh" --grammars --out "$T/lic/ferrum-grammars-NOTICES.txt"
python3 -I - "$T/lic" <<'PYZ'
import os, sys, zipfile
d = sys.argv[1]
with zipfile.ZipFile(os.path.join(d, "ferrum-components-1.2.3-linux-x86_64.zip"), "w") as z:
    z.write(os.path.join(d, "SymbolsNerdFontMono-Regular.ttf"), "SymbolsNerdFontMono-Regular.ttf")
PYZ
expect_fail "ferrum-grammars-NOTICES.txt is not in the zip" "${LIC[@]}" "$T/lic"
rm -f "$T/lic"/*.zip
grep -q "tree-sitter-rust" "$T/lic.out" && grep -q "tree-sitter-md" "$T/lic.out" || fail "the grammar crates were not checked"
printf 'grammars-nope\tf.so\t1\t%s\n' "$(printf 'a%.0s' $(seq 64))" >> "$T/lic/components.tsv"
printf x > "$T/lic/f.so"
expect_fail "no feature nope" "${LIC[@]}" "$T/lic"
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/lic" > "$T/lic/components.tsv"
expect_fail "--components needs a directory" bash "$REPO/scripts/check-licenses.sh" --components ""
pass "check-licenses.sh --components: licences beside the font and in the zip; the grammar groups by their crates"
# the allow-list check stays: with a list that lacks MIT, the grammar crates are refused (and the notices check does not hide it)
printf 'Apache-2.0\n' > "$T/only-apache.txt"
FERRUM_LICENSES_ALLOWED="$T/only-apache.txt" expect_fail "crate(s) outside the allowed licences" bash "$REPO/scripts/check-licenses.sh" -p ferrum-syntax
grep -q "tree-sitter-rust" "$T/xout" || fail "the refused crates are not listed"
pass "check-licenses.sh still fails a crate whose licence is not on the allow-list"
# the notices: a stale THIRD-PARTY-NOTICES.txt content is what the default check compares (the generator is deterministic)
bash "$REPO/scripts/third-party-notices.sh" --out "$T/n1.txt"; bash "$REPO/scripts/third-party-notices.sh" --out "$T/n2.txt"
cmp -s "$T/n1.txt" "$T/n2.txt" || fail "third-party-notices.sh is not deterministic"
cmp -s "$T/n1.txt" "$REPO/THIRD-PARTY-NOTICES.txt" || fail "THIRD-PARTY-NOTICES.txt is not what third-party-notices.sh writes"
grep -q "^tree-sitter-md 0.5.4" "$T/n1.txt" && grep -q "ships no licence file" "$T/n1.txt" && grep -q "^The Rust standard library" "$T/n1.txt" || fail "the notices lack the fallback or the Rust standard library"
if grep -q "$HOME\|$REPO" "$T/n1.txt"; then fail "the notices name a path of this machine"; fi
pass "third-party-notices.sh is deterministic, current, with fallbacks and std, and holds no local path"
# a committed licence text for another version than Cargo.lock's (or the toolchain's musl) fails the generator
mkdir "$T/lics"
cp "$REPO"/packaging/licenses/* "$T/lics/"
mv "$T/lics/tree-sitter-md-0.5.4-LICENSE.txt" "$T/lics/tree-sitter-md-0.5.3-LICENSE.txt"
FERRUM_TEST_NOTICES_LICENSES="$T/lics" expect_fail "tree-sitter-md-0.5.3-LICENSE.txt is for tree-sitter-md 0.5.3, but Cargo.lock has 0.5.4" bash "$REPO/scripts/third-party-notices.sh" --out "$T/n3.txt"
mv "$T/lics/tree-sitter-md-0.5.3-LICENSE.txt" "$T/lics/tree-sitter-md-0.5.4-LICENSE.txt"
printf 'stand-in\0001.2.4\000end' > "$T/libc.a"
FERRUM_TEST_NOTICES_LICENSES="$T/lics" FERRUM_TEST_NOTICES_MUSL_LIBC="$T/libc.a" expect_fail "musl-1.2.5-COPYRIGHT.txt is for musl 1.2.5, but the toolchain's musl is 1.2.4" bash "$REPO/scripts/third-party-notices.sh" --out "$T/n3.txt"
printf 'stand-in\0001.2.5\000end' > "$T/libc.a"
FERRUM_TEST_NOTICES_LICENSES="$T/lics" FERRUM_TEST_NOTICES_MUSL_LIBC="$T/libc.a" bash "$REPO/scripts/third-party-notices.sh" --out "$T/n3.txt"
cmp -s "$T/n3.txt" "$T/n1.txt" || fail "the notices from a copy of the licence texts differ"
pass "third-party-notices.sh fails on a licence text for a version Cargo.lock or the toolchain does not have"

# 2c. the language servers: the list, the fetch step (stand-ins from a cache, no network), the licences
PINS_CHECK=(bash "$REPO/scripts/check-lsp-pins.sh")
"${PINS_CHECK[@]}" > "$T/pins.out" 2>&1 || { cat "$T/pins.out" >&2; fail "check-lsp-pins.sh on scripts/lsp-servers.tsv"; }
REAL_PINS="$REPO/scripts/lsp-servers.tsv"
[ "$("${PINS_CHECK[@]}" --ids | wc -l)" = "$(grep -c '^file	' "$REAL_PINS")" ] || fail "check-lsp-pins.sh --ids does not print one id per file line"
"${PINS_CHECK[@]}" --ids | grep -qx 'lsp-rust-analyzer-linux-x86_64' || fail "check-lsp-pins.sh --ids lacks lsp-rust-analyzer-linux-x86_64"
if grep -n '@' "$REAL_PINS"; then fail "scripts/lsp-servers.tsv holds an @"; fi
pass "check-lsp-pins.sh accepts scripts/lsp-servers.tsv and prints its ids"
# every rule, one broken list each
pins_fail() { # <message fragment> <sed expression>
  sed -e "$2" "$REAL_PINS" > "$T/bad-pins.tsv"
  cmp -s "$REAL_PINS" "$T/bad-pins.tsv" && fail "test setup: '$2' changed nothing"
  FERRUM_TEST_LSP_PINS="$T/bad-pins.tsv" expect_fail "$1" "${PINS_CHECK[@]}"
}
pins_fail "release asset of the project" '/^file	ty	linux-x86_64/s|https://|http://|'
pins_fail "release asset of the project" '/^file	ty	linux-x86_64/s|github\.com|gitlab.com|'
pins_fail "release asset of the project" '/^file	ty	linux-x86_64/s|astral-sh/ty|someone/else|'
pins_fail "release asset of the project" '/^file	ty	linux-x86_64/s|$|?x=1|'
pins_fail "file of the project" '/^licence	taplo/s|https://github.com/|https://raw.githubusercontent.com/|'
pins_fail "no file and no absent line for marksman on macos-aarch64" '/^file	marksman	macos-aarch64/d'
pins_fail "no licence line for marksman" '/^licence	marksman/d'
pins_fail "no server line for taplo" '/	taplo	/d'
pins_fail "unknown server" 's/^server	ty	/server	pyright	/'
pins_fail "unknown platform" '/^file	ty	linux-x86_64/s/linux-x86_64/linux-riscv64/'
pins_fail "64 lower-case hex digits" '/^file	ty	linux-x86_64/s/	[0-9a-f]\{64\}	/	ABCDEF	/'
pins_fail "is there twice" '/^file	ty	linux-aarch64/s/linux-aarch64/linux-x86_64/'
pins_fail "unknown kind" '/^file	ty	linux-x86_64/s/	tar\.gz	/	7z	/'
pins_fail "bad member" '/^file	ty	linux-x86_64/s|	ty-x86_64-unknown-linux-musl/ty	|	../ty	|'
pins_fail "has no member" '/^file	marksman	linux-x86_64/s/	-	/	marksman	/'
pins_fail "ends in .exe" '/^file	ty	windows-x86_64/s/	ty\.exe	/	ty	/'
pins_fail "is not one this check allows" 's/^\(server	ty	[^	]*\)	MIT	/\1	GPL-3.0-only	/'
pins_fail "bad version" 's/^\(server	ty\)	[^	]*	/\1	1.5 0	/'
pins_fail "an empty field" '/^file	ty	linux-x86_64/s/	tar\.gz	/		/'
pins_fail "carriage return" '/^server	ty/s/$/\r/'
# a server of several files: its directory, its members, its archives
pins_fail "its download is a tar.gz or a zip" '/^file	clangd	linux-x86_64/s/	zip	/	gz	/'
pins_fail "the directory inside the archive" '/^file	clangd	linux-x86_64/s|	clangd_[0-9.]*	|	../up	|'
pins_fail "bad member" '/^member	clangd	LICENSE.TXT/s|LICENSE.TXT|/etc/passwd|'
pins_fail "bad member" '/^member	tsgo	lib\//s|lib/|lib/../..|'
pins_fail "is there twice" '/^member	tsgo	lib\//s|lib/|LICENSE|'
pins_fail "it has no member line" 's/^member	tsgo	LICENSE$/member	ty	LICENSE/'
pins_fail "no archive line for clangd on windows-x86_64" '/^archive	clangd	windows-x86_64/d'
pins_fail "64 lower-case hex digits" '/^archive	tsgo	linux-x86_64/s/	[0-9a-f]\{64\}$/	ABC/'
pins_fail "before (or without) its file line" 's/^archive	clangd	linux-x86_64/archive	clangd	linux-aarch64/'
pins_fail "before (or without) its file line" 's/^archive	tsgo	linux-x86_64/archive	ty	linux-x86_64/'
pins_fail "has no member line of that path" '/^licence	clangd/s|member:LICENSE.TXT|member:bin/clangd|'
pins_fail "is not one this check allows" 's/^\(server	clangd	[^	]*\)	Apache-2.0 WITH LLVM-exception	/\1	Apache-2.0 WITH Other-exception	/'
pass "check-lsp-pins.sh refuses each kind of broken list, and says why"

# A stand-in list and its cache: 15 files in every kind (and one absent), tiny executables with the
# first bytes of their platform's format; and two servers of several files, one from a zip and
# one from a tar.gz, whose downloads hold more than is taken.
LP="$T/lsp"; mkdir "$LP" "$LP/src" "$LP/cache"
python3 -I - "$LP" <<'PYL'
import gzip, hashlib, io, os, sys, tarfile, zipfile
root = sys.argv[1]
MAGIC = {
    "linux-x86_64": b"\x7fELF" + b"\0" * 14 + b"\x3e\x00",
    "linux-aarch64": b"\x7fELF" + b"\0" * 14 + b"\xb7\x00",
    "windows-x86_64": b"MZ",
    "macos-aarch64": b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01",
}
UNIVERSAL = b"\xca\xfe\xba\xbe\x00\x00\x00\x02" + b"\x01\x00\x00\x07" + b"\0" * 16 + b"\x01\x00\x00\x0c" + b"\0" * 16
VERSIONS = {"rust-analyzer": "2026-01-05", "ty": "9.8.7", "marksman": "2026-02-03", "taplo": "0.0.1"}
lines = []
def put(url, data):
    sha = hashlib.sha256(data).hexdigest()
    open(os.path.join(root, "cache", sha + "-" + url.rsplit("/", 1)[1]), "wb").write(data)
    return sha
for name, version in VERSIONS.items():
    project = "https://github.com/example/" + name
    lines.append("\t".join(["server", name, version, "MIT OR Apache-2.0" if name == "rust-analyzer" else "MIT", project]))
    for platform, magic in MAGIC.items():
        if name == "taplo" and platform == "macos-aarch64":
            lines.append("\t".join(["absent", name, platform, "no build for the test"]))
            continue
        exe = (UNIVERSAL if (name, platform) == ("marksman", "macos-aarch64") else magic) + ("%s for %s\n" % (name, platform)).encode()
        open(os.path.join(root, "src", "%s-%s" % (name, platform)), "wb").write(exe)
        win = platform.startswith("windows")
        kind = {"rust-analyzer": "zip" if win else "gz", "ty": "zip" if win else "tar.gz", "marksman": "raw", "taplo": "zip" if win else "gz"}[name]
        member = "-"
        if kind == "raw":
            data = exe
        elif kind == "gz":
            data = gzip.compress(exe, mtime=0)
        elif kind == "zip":
            member = name + ".exe"
            b = io.BytesIO()
            with zipfile.ZipFile(b, "w") as z:
                z.writestr("other.pdb", b"not the program")
                z.writestr(member, exe)
            data = b.getvalue()
        else:
            member = "%s-%s/%s" % (name, platform, name)
            b = io.BytesIO()
            with tarfile.open(fileobj=b, mode="w:gz") as t:
                i = tarfile.TarInfo(member); i.size = len(exe)
                t.addfile(i, io.BytesIO(exe))
            data = b.getvalue()
        url = "%s/releases/download/%s/%s-%s.%s" % (project, version, name, platform, kind)
        lines.append("\t".join(["file", name, platform, kind, member, put(url, data), url]))
    for title in (["LICENSE-MIT", "LICENSE-APACHE"] if name == "rust-analyzer" else ["LICENSE"]):
        url = "%s/raw/%s/%s" % (project, version, title)
        text = ("The %s of %s.\r\nSecond line, no line end at the end" % (title, name)).encode()
        lines.append("\t".join(["licence", name, title, put(url, text), url]))
# The servers of several files: a directory with the program, a text, a directory of files the
# program needs, and things that stay out (a file beside them, a directory, a link in the tar.gz).
TREES = {"clangd": ("5.4.3", "zip", "clangd_5.4.3", "bin/clangd", ["LICENSE.TXT", "lib/clang/5/include/"]), "tsgo": ("3.2.1", "tar.gz", "package", "lib/tsc", ["LICENSE", "lib/"])}
for name, (version, kind, top, program, members) in TREES.items():
    project = "https://github.com/example/" + name
    lines.append("\t".join(["server", name, version, "Apache-2.0 WITH LLVM-exception" if name == "clangd" else "Apache-2.0", project]))
    built = []
    for platform, magic in MAGIC.items():
        if name == "clangd" and platform == "linux-aarch64":
            lines.append("\t".join(["absent", name, platform, "no build for the test"]))
            continue
        win = platform.startswith("windows")
        exe = (UNIVERSAL if (name, platform) == ("clangd", "macos-aarch64") else magic) + ("%s for %s\n" % (name, platform)).encode()
        licence = ("The licence of %s.\n" % name).encode()
        files = {program + (".exe" if win else ""): exe, members[0]: licence}
        if name == "clangd":
            files.update({"lib/clang/5/include/stddef.h": b"#define NULL 0\n", "lib/clang/5/include/sub/Deep-File_1+.h": b"/* deep */\n" * 100,
                          "lib/clang/5/include/empty.h": b"", "lib/clang/5/lib/runtime.a": b"left out", "README.md": b"left out"})
        else:
            files.update({"lib/lib.d.ts": b"declare var x: number;\n", "lib/lib.es5.d.ts": b"// es5\n" * 700, "package.json": b"{}", "README.md": b"left out"})
        os.makedirs(os.path.join(root, "src", name + "-" + platform))
        for path, data in files.items():
            full = os.path.join(root, "src", name + "-" + platform, path)
            os.makedirs(os.path.dirname(full), exist_ok=True)
            open(full, "wb").write(data)
        b = io.BytesIO()
        if kind == "zip":
            with zipfile.ZipFile(b, "w") as z:
                for path in sorted(files, reverse=True):
                    z.writestr(top + "/" + path, files[path])
        else:
            with tarfile.open(fileobj=b, mode="w:gz") as t:
                for path in sorted(files, reverse=True):
                    i = tarfile.TarInfo(top + "/" + path); i.size = len(files[path]); i.mtime = 1700000000; i.uid = 1000; i.uname = "someone"
                    t.addfile(i, io.BytesIO(files[path]))
                i = tarfile.TarInfo(top + "/link"); i.type = tarfile.SYMTYPE; i.linkname = "/etc/passwd"
                t.addfile(i)
        ext = "tgz" if kind == "tar.gz" else kind
        url = "%s/releases/download/v%s/%s-%s.%s" % (project, version, name, platform, ext)
        lines.append("\t".join(["file", name, platform, kind, top, put(url, b.getvalue()), url]))
        built.append(platform)
    for m in members:
        lines.append("\t".join(["member", name, m]))
    for platform in built:
        lines.append("\t".join(["archive", name, platform, "0" * 64]))
    lines.append("\t".join(["licence", name, members[0], hashlib.sha256(licence).hexdigest(), "member:" + members[0]]))
open(os.path.join(root, "pins.tsv"), "w", newline="\n").write("# a stand-in list\n\n" + "\n".join(lines) + "\n")
PYL
export FERRUM_TEST_LSP_PINS="$LP/pins.tsv" FERRUM_LSP_CACHE="$LP/cache" FERRUM_LSP_OFFLINE=1
FETCH=(bash "$REPO/scripts/fetch-lsp-servers.sh")
"${PINS_CHECK[@]}" | grep -qx 'ok: 6 servers, 22 files, 2 absent' || fail "check-lsp-pins.sh on the stand-in list"
# The archives of the servers of several files are not yet those of the list: the run says so and
# leaves nothing; --archive-lines prints the lines of what it built, and still leaves nothing.
expect_fail "the archive that was built has the SHA-256" "${FETCH[@]}" --out "$LP/out0"
[ -z "$(ls "$LP/out0" 2>/dev/null)" ] || fail "a fetch whose archive is not the list's left files behind"
expect_fail "is not the one of its archive line" "${FETCH[@]}" --out "$LP/out0" --archive-lines
[ -z "$(ls "$LP/out0" 2>/dev/null)" ] || fail "--archive-lines left files behind"
[ "$(grep -c '^archive	' "$T/xout")" = 7 ] || fail "--archive-lines did not print the 7 archive lines"
{ grep -v '^archive	' "$LP/pins.tsv"; grep '^archive	' "$T/xout"; } > "$LP/pins.new"
# the archive lines belong after their file lines: the licence line of each server is its last
awk -F'\t' 'FNR == NR { if ($1 == "archive") a[$2] = a[$2] $0 "\n"; next } $1 == "archive" { next } $1 == "licence" && ($2 in a) { printf "%s", a[$2]; delete a[$2] } { print }' "$LP/pins.new" "$LP/pins.new" > "$LP/pins.tsv"
"${PINS_CHECK[@]}" | grep -qx 'ok: 6 servers, 22 files, 2 absent' || fail "check-lsp-pins.sh on the stand-in list with its archive lines"
"${FETCH[@]}" --out "$LP/out" > "$LP/fetch.log" 2>&1 || { cat "$LP/fetch.log" >&2; fail "fetch-lsp-servers.sh from the cache"; }
[ "$(cd "$LP/out" && ls | wc -l)" = 23 ] || fail "fetch-lsp-servers.sh should write 22 files and the notices"
for s in rust-analyzer:2026-01-05 ty:9.8.7 marksman:2026-02-03 taplo:0.0.1; do
  for p in linux-x86_64 linux-aarch64 windows-x86_64 macos-aarch64; do
    [ "$s $p" != "taplo:0.0.1 macos-aarch64" ] || continue
    f="ferrum-lsp-${s%%:*}-${s##*:}-$p"; case "$p" in windows-*) f="$f.exe";; esac
    cmp -s "$LP/src/${s%%:*}-$p" "$LP/out/$f" || fail "$f is not the executable of its download, byte for byte"
  done
done
[ ! -e "$LP/out/ferrum-lsp-taplo-0.0.1-macos-aarch64" ] || fail "an absent platform got a file"
N="$LP/out/ferrum-language-servers-NOTICES.txt"
grep -qx 'rust-analyzer 2026-01-05' "$N" && grep -qx 'Licence: MIT OR Apache-2.0' "$N" && grep -qx -- '---- rust-analyzer: LICENSE-APACHE ----' "$N" \
  && grep -qx 'The LICENSE of taplo.' "$N" && grep -qx '  ferrum-lsp-ty-9.8.7-windows-x86_64.exe' "$N" \
  && grep -qx '      https://github.com/example/ty/releases/download/9.8.7/ty-windows-x86_64.zip' "$N" || fail "the language servers' notices lack a server, a licence, a text or a file"
if grep -q $'\r' "$N" || grep -q "$HOME\|$REPO\|$T" "$N"; then fail "the language servers' notices hold a carriage return or a path of this machine"; fi
"${FETCH[@]}" --out "$LP/out2" > /dev/null 2>&1 || fail "second fetch"
diff -r "$LP/out" "$LP/out2" > /dev/null || fail "two fetches wrote different files"
expect_fail "already holds" "${FETCH[@]}" --out "$LP/out2"
pass "fetch-lsp-servers.sh: every kind of download from the cache, unchanged executables, notices, the same twice"
# A server of several files: one archive per platform, holding the program and the members and
# nothing else, each file unchanged; a plain ustar archive without time, owner or link.
python3 -I - "$LP" <<'PYT'
import gzip, os, sys, tarfile
root = sys.argv[1]
WANT = {
    "clangd": ("5.4.3", ["linux-x86_64", "windows-x86_64", "macos-aarch64"], "bin/clangd", ["LICENSE.TXT", "bin", "lib", "lib/clang", "lib/clang/5", "lib/clang/5/include", "lib/clang/5/include/empty.h", "lib/clang/5/include/stddef.h", "lib/clang/5/include/sub", "lib/clang/5/include/sub/Deep-File_1+.h"]),
    "tsgo": ("3.2.1", ["linux-x86_64", "linux-aarch64", "windows-x86_64", "macos-aarch64"], "lib/tsc", ["LICENSE", "lib", "lib/lib.d.ts", "lib/lib.es5.d.ts"]),
}
for name, (version, platforms, program, others) in WANT.items():
    for platform in platforms:
        exe = program + (".exe" if platform.startswith("windows") else "")
        path = os.path.join(root, "out", "ferrum-lsp-%s-%s-%s.tar.gz" % (name, version, platform))
        raw = open(path, "rb").read()
        assert raw[3] == 0 and raw[4:8] == b"\0\0\0\0", "%s: the gzip header carries a name or a time" % path
        plain = gzip.decompress(raw)
        assert plain[-1024:] == b"\0" * 1024 and len(plain) % 512 == 0, path
        with tarfile.open(path) as t:
            members = t.getmembers()
        names = [m.name for m in members]
        want = others + [exe]
        assert sorted(names) == sorted(want), "%s holds %s, not %s" % (path, sorted(names), sorted(want))
        assert names == sorted(names, key=lambda n: n.encode()), "%s is not sorted by path: %s" % (path, names)
        for m in members:
            assert m.isdir() or m.isreg(), "%s: %s is no file and no directory" % (path, m.name)
            assert (m.mtime, m.uid, m.gid, m.uname, m.gname, m.linkname) == (0, 0, 0, "", "", ""), "%s: %s carries a time, an owner or a link" % (path, m.name)
            if m.isreg():
                with tarfile.open(path) as t:
                    data = t.extractfile(m.name).read()
                src = open(os.path.join(root, "src", name + "-" + platform, m.name), "rb").read()
                assert data == src, "%s: %s is not the file of the download, byte for byte" % (path, m.name)
PYT
[ $? = 0 ] || fail "the archive of a server of several files is not what the list says"
N="$LP/out/ferrum-language-servers-NOTICES.txt"
grep -qx 'Licence: Apache-2.0 WITH LLVM-exception' "$N" && grep -qx -- '---- clangd: LICENSE.TXT ----' "$N" && grep -qx 'The licence of clangd.' "$N" \
  && grep -qx '  ferrum-lsp-tsgo-3.2.1-windows-x86_64.tar.gz' "$N" && grep -qx 'The licence of tsgo.' "$N" || fail "the notices lack a server of several files, its licence or the text its download carries"
# a member that is not in the download, a name the unpacker refuses, a link among the members,
# and a licence text that is not the one of the list
sed 's/^member	clangd	LICENSE.TXT$/member	clangd	NOPE.TXT/; /^licence	clangd/d' "$LP/pins.tsv" > "$LP/pins-nomember.tsv"
printf 'licence\tclangd\tLICENSE\t%s\thttps://github.com/example/clangd/raw/5.4.3/LICENSE\n' "$(printf 'x' | sha256sum | cut -d' ' -f1)" >> "$LP/pins-nomember.tsv"
FERRUM_TEST_LSP_PINS="$LP/pins-nomember.tsv" expect_fail "a member is not in" "${FETCH[@]}" --out "$LP/out6"
[ -z "$(ls "$LP/out6" 2>/dev/null)" ] || fail "a failed fetch left files behind"
sed 's/^member	tsgo	LICENSE$/member	tsgo	link/; /^licence	tsgo/d' "$LP/pins.tsv" > "$LP/pins-link.tsv"
printf 'licence\ttsgo\tLICENSE\t%s\thttps://github.com/example/tsgo/raw/3.2.1/LICENSE\n' "$(printf 'x' | sha256sum | cut -d' ' -f1)" >> "$LP/pins-link.tsv"
FERRUM_TEST_LSP_PINS="$LP/pins-link.tsv" expect_fail "no file 'package/link' in" "${FETCH[@]}" --out "$LP/out7"
[ -z "$(ls "$LP/out7" 2>/dev/null)" ] || fail "a failed fetch left files behind"
sed "/^licence	tsgo/s/	[0-9a-f]\{64\}	/	$(printf 'other' | sha256sum | cut -d' ' -f1)	/" "$LP/pins.tsv" > "$LP/pins-text.tsv"
FERRUM_TEST_LSP_PINS="$LP/pins-text.tsv" expect_fail "SHA-256 MISMATCH for the member LICENSE" "${FETCH[@]}" --out "$LP/out8"
[ -z "$(ls "$LP/out8" 2>/dev/null)" ] || fail "a failed fetch left files behind"
pass "fetch-lsp-servers.sh: a server of several files is one archive of its program and members, the same bytes twice, and a bad member or text fails"
# the manifest lists them after everything else, and the lines pass the rules (name, .exe)
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$LP/out" > "$LP/out.tsv"
[ "$(cut -f1 "$LP/out.tsv" | tr '\n' ' ')" = "$("${PINS_CHECK[@]}" --ids | tr '\n' ' ')" ] || fail "the manifest's language server ids are not those of the list, in its order"
[ "$(awk -F'\t' '$1 == "lsp-ty-windows-x86_64" {print $2}' "$LP/out.tsv")" = "ferrum-lsp-ty-9.8.7-windows-x86_64.exe" ] || fail "lsp-ty-windows-x86_64 line"
# a server of several files: its archive on every platform, and the digest of its tree as a fifth field
[ "$(awk -F'\t' '$1 == "lsp-clangd-windows-x86_64" {print $2, NF}' "$LP/out.tsv")" = "ferrum-lsp-clangd-5.4.3-windows-x86_64.tar.gz 5" ] || fail "lsp-clangd-windows-x86_64 line"
[ "$(awk -F'\t' '$1 ~ /^lsp-(clangd|tsgo)-/ && $5 ~ /^[0-9a-f]+$/ && length($5) == 64' "$LP/out.tsv" | wc -l)" = 7 ] || fail "a server of several files has no tree digest"
[ "$(awk -F'\t' '$1 !~ /^lsp-(clangd|tsgo)-/ && NF == 4' "$LP/out.tsv" | wc -l)" = 15 ] || fail "a server of one file has a line of another shape"
TSD="$LP/src/tsgo-linux-x86_64"
WANT_TREE="$(printf 'LICENSE\t%s\t%s\nlib/\nlib/lib.d.ts\t%s\t%s\nlib/lib.es5.d.ts\t%s\t%s\nlib/tsc\t%s\t%s\n' \
  "$(wc -c < "$TSD/LICENSE" | tr -d ' ')" "$(sha256sum "$TSD/LICENSE" | cut -d' ' -f1)" "$(wc -c < "$TSD/lib/lib.d.ts" | tr -d ' ')" "$(sha256sum "$TSD/lib/lib.d.ts" | cut -d' ' -f1)" \
  "$(wc -c < "$TSD/lib/lib.es5.d.ts" | tr -d ' ')" "$(sha256sum "$TSD/lib/lib.es5.d.ts" | cut -d' ' -f1)" "$(wc -c < "$TSD/lib/tsc" | tr -d ' ')" "$(sha256sum "$TSD/lib/tsc" | cut -d' ' -f1)" | sha256sum | cut -d' ' -f1)"
[ "$(awk -F'\t' '$1 == "lsp-tsgo-linux-x86_64" {print $5}' "$LP/out.tsv")" = "$WANT_TREE" ] || fail "the tree digest of lsp-tsgo-linux-x86_64 is not the SHA-256 of its listing"
pass "manifest lines for the language servers"
# a cached file that is not what the list says is never used
TYZ="$(ls "$LP/cache"/*-ty-linux-x86_64.tar.gz)"
cp "$TYZ" "$LP/ty.keep"; echo tampered >> "$TYZ"
expect_fail "is not in the cache" "${FETCH[@]}" --out "$LP/out3"
grep -q "has the SHA-256" "$T/xout" || fail "a tampered cache file was not reported"
[ ! -e "$TYZ" ] || fail "a tampered cache file was kept"
[ -z "$(ls "$LP/out3" 2>/dev/null)" ] || fail "a failed fetch left files behind"
cp "$LP/ty.keep" "$TYZ"
# a member that is not in the archive, and an executable for another platform
sed '/^file	ty	linux-x86_64/s|	ty-linux-x86_64/ty	|	ty-linux-x86_64/nope	|' "$LP/pins.tsv" > "$LP/pins-member.tsv"
FERRUM_TEST_LSP_PINS="$LP/pins-member.tsv" expect_fail "no 'ty-linux-x86_64/nope' in" "${FETCH[@]}" --out "$LP/out4"
[ -z "$(ls "$LP/out4" 2>/dev/null)" ] || fail "a failed fetch left files behind"
MKL="$(grep '^file	marksman	linux-x86_64' "$LP/pins.tsv" | cut -f6,7)"; MKA="$(grep '^file	marksman	linux-aarch64' "$LP/pins.tsv" | cut -f6,7)"
awk -F'\t' -v OFS='\t' -v l="$MKL" -v a="$MKA" '$1 == "file" && $2 == "marksman" && $3 == "linux-x86_64" { split(a, x, "\t"); $6 = x[1]; $7 = x[2] } { print }' "$LP/pins.tsv" > "$LP/pins-arch.tsv"
FERRUM_TEST_LSP_PINS="$LP/pins-arch.tsv" expect_fail "is not an executable for linux-x86_64" "${FETCH[@]}" --out "$LP/out5"
pass "fetch-lsp-servers.sh fails on a tampered cache file, a missing member and an executable of another platform"
# the licence check of a components directory with language servers
mkdir "$LP/comp"; cp "$LP/out"/* "$LP/comp/"
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$LP/comp" > "$LP/comp/components.tsv"
"${LIC[@]}" "$LP/comp" > "$LP/lic.out" 2>&1 || { cat "$LP/lic.out" >&2; fail "check-licenses.sh --components with language servers"; }
grep -q "names each one's version, licence and licence text" "$LP/lic.out" || fail "the language servers were not checked"
mv "$LP/comp/ferrum-language-servers-NOTICES.txt" "$LP/notices.keep"
expect_fail "ferrum-language-servers-NOTICES.txt is not beside the language servers" "${LIC[@]}" "$LP/comp"
grep -v '^taplo 0.0.1$' "$LP/notices.keep" > "$LP/comp/ferrum-language-servers-NOTICES.txt"
expect_fail "has no section for taplo 0.0.1" "${LIC[@]}" "$LP/comp"
cp "$LP/notices.keep" "$LP/comp/ferrum-language-servers-NOTICES.txt"
mv "$LP/comp/ferrum-lsp-ty-9.8.7-linux-x86_64" "$LP/comp/ferrum-lsp-ty-9.8.6-linux-x86_64"
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$LP/comp" > "$LP/comp/components.tsv"
expect_fail "is not the file of a server and version in scripts/lsp-servers.tsv" "${LIC[@]}" "$LP/comp"
pass "check-licenses.sh --components: the language servers' list, versions and notices"
# the two upload lists: the release of the version gets no language server; the shared release
# gets only the files it does not hold yet, and a file it holds with another hash stops the run
UL="$LP/upload"; mkdir "$UL"; cp "$LP/out"/* "$UL/"
RV="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
printf 's' > "$UL/ferrum-server-$RV-x86_64"; printf 's' > "$UL/ferrum-server-$RV-aarch64"; printf 'f' > "$UL/SymbolsNerdFontMono-Regular.ttf"
printf 'z' > "$UL/ferrum-components-$RV-linux-x86_64.zip"; printf 'x\n' > "$UL/components.tsv"; : > "$UL/.ferrum-components"
LISTS=(bash "$REPO/scripts/release-components.sh" --upload-lists "$UL")
per_release() { grep "^upload exactly these files to the release v$RV: " "$1" | sed 's/^[^:]*: //'; }
shared() { grep '^upload exactly these files to the release language-servers ' "$1" | sed 's/^[^:]*: //'; }
"${LISTS[@]}" > "$LP/ul1.out" 2>&1 || { cat "$LP/ul1.out" >&2; fail "release-components.sh --upload-lists"; }
[ "$(per_release "$LP/ul1.out" | xargs -n1 | LC_ALL=C sort | xargs)" = "SymbolsNerdFontMono-Regular.ttf ferrum-components-$RV-linux-x86_64.zip ferrum-language-servers-NOTICES.txt ferrum-server-$RV-aarch64 ferrum-server-$RV-x86_64" ] \
  || fail "the upload list of the version's release is not the servers, the font, the notices and the zip: $(per_release "$LP/ul1.out")"
if per_release "$LP/ul1.out" | grep -q 'ferrum-lsp-'; then fail "the upload list of the version's release names a language server"; fi
[ "$(shared "$LP/ul1.out" | wc -w)" = 22 ] || fail "with no list of the shared release, all 22 language server files are listed"
shared "$LP/ul1.out" | grep -q 'ferrum-lsp-clangd-5.4.3-macos-aarch64.tar.gz ' || fail "the shared release's upload list lacks the archive of a server of several files"
grep -q 'no --shared-release-files list was given' "$LP/ul1.out" || fail "a run without the shared release's list does not say so"
# the shared release holds all but two of them (and a file of an older version): only the two are listed
( cd "$UL" && sha256sum ferrum-lsp-* ) | grep -v -e 'ferrum-lsp-ty-9.8.7-linux-x86_64$' -e 'ferrum-lsp-taplo-0.0.1-windows-x86_64.exe$' > "$LP/have.txt"
printf '%s  ferrum-lsp-ty-9.8.6-linux-x86_64\n' "$(printf 'older' | sha256sum | cut -d' ' -f1)" >> "$LP/have.txt"
"${LISTS[@]}" --shared-release-files "$LP/have.txt" > "$LP/ul2.out" 2>&1 || { cat "$LP/ul2.out" >&2; fail "release-components.sh --upload-lists with the shared release's list"; }
[ "$(shared "$LP/ul2.out")" = "ferrum-lsp-taplo-0.0.1-windows-x86_64.exe ferrum-lsp-ty-9.8.7-linux-x86_64 " ] || fail "the shared release's upload list is not exactly the two files it lacks: $(shared "$LP/ul2.out")"
if per_release "$LP/ul2.out" | grep -q 'ferrum-lsp-'; then fail "the upload list of the version's release names a language server"; fi
if grep -q 'no --shared-release-files list was given' "$LP/ul2.out"; then fail "a run with the list says none was given"; fi
# it holds every one: nothing to upload there
( cd "$UL" && sha256sum ferrum-lsp-* ) > "$LP/have-all.txt"
"${LISTS[@]}" --shared-release-files "$LP/have-all.txt" > "$LP/ul3.out" 2>&1 || { cat "$LP/ul3.out" >&2; fail "release-components.sh --upload-lists, everything published"; }
grep -q '^upload nothing to the release language-servers' "$LP/ul3.out" || fail "a build whose language servers are all published does not say that nothing is uploaded"
[ -z "$(shared "$LP/ul3.out")" ] || fail "a build whose language servers are all published lists one"
[ -n "$(per_release "$LP/ul3.out")" ] || fail "the version's release lost its list"
# the same name with another hash: an error that names the file, and no list at all
sed "s/^[0-9a-f]\{64\}\(  ferrum-lsp-ty-9.8.7-linux-aarch64\)$/$(printf 'other' | sha256sum | cut -d' ' -f1)\1/" "$LP/have-all.txt" > "$LP/have-other.txt"
if cmp -s "$LP/have-all.txt" "$LP/have-other.txt"; then fail "the stand-in list was not changed"; fi
expect_fail "already holds ferrum-lsp-ty-9.8.7-linux-aarch64 with another hash" "${LISTS[@]}" --shared-release-files "$LP/have-other.txt"
if grep -q 'upload exactly' "$T/xout"; then fail "a file that differs from the published one still printed an upload list"; fi
printf 'not a line\n' > "$LP/have-bad.txt"
expect_fail "bad line" "${LISTS[@]}" --shared-release-files "$LP/have-bad.txt"
expect_fail "no file" "${LISTS[@]}" --shared-release-files "$LP/none.txt"
echo 'server-aarch64: not built' > "$UL/.incomplete"
expect_fail "development output" "${LISTS[@]}"
rm "$UL/.incomplete"
pass "release-components.sh: one upload list per release, only new files for the shared one, a changed published file is an error"

# 3. check-built-manifest.sh against stub binaries. A stub writes the dump the real binary writes;
#    like the real binary it carries the manifest text (here in a comment), as build.rs embeds it.
make_stub() { # <path> <tsv the stub was "built" from>
  {
    cat <<'STUB'
#!/usr/bin/env bash
# stand-in for ferrum: --no-render --script FILE; the script holds "dump-state PATH"
[ "$1 $2" = "--no-render --script" ] || exit 2
[ -z "${FERRUM_TEST_COMPONENTS_MANIFEST:-}" ] || exit 3
[ -z "${XDG_CONFIG_HOME:-}${XDG_STATE_HOME:-}${XDG_DATA_HOME:-}" ] || exit 4
for v in FERRUM_CONFIG_DIR FERRUM_STATE_DIR FERRUM_COMPONENTS_DIR; do [ -d "${!v}" ] || exit 5; done
[ "${STUB_MODE:-ok}" != crash ] || { echo "stub crashed" >&2; exit 7; }
[ "${STUB_MODE:-ok}" != nodump ] || exit 0
out="$(awk '{print $2}' "$3")"
printf '{"components":{"manifest":%s}}\n' "$STUB_IDS" > "$out"
exit 0
# the manifest text embedded in this "binary":
STUB
    sed 's/^/# /' "$2"
  } > "$1"
  chmod +x "$1"
}
make_stub "$T/stub" "$T/files.tsv"
export FERRUM_TEST_COMPONENTS_MANIFEST=leak XDG_CONFIG_HOME=/nonexistent XDG_STATE_HOME=/nonexistent XDG_DATA_HOME=/nonexistent
IDS='["symbols-font","server-x86_64"]'
STUB_IDS="$IDS" "${CHECK[@]}" "$T/stub" "$T/files.tsv" >/dev/null || fail "matching list rejected (or the environment was not cleaned)"
pass "check-built-manifest.sh accepts a matching list, with the environment cleaned"
STUB_IDS='["server-x86_64"]' expect_fail "ids in the binary" "${CHECK[@]}" "$T/stub" "$T/files.tsv"
grep -q 'symbols-font' "$T/xout" || fail "the TSV's ids are not printed"
pass "an id mismatch exits 1 and prints both lists"
STUB_IDS='[]' expect_fail "differs from" "${CHECK[@]}" "$T/stub" "$T/files.tsv"
STUB_IDS="$IDS" expect_fail "no component list" "${CHECK[@]}" "$T/stub" "$T/none.tsv"
pass "an empty binary list and a missing TSV fail"
STUB_MODE=crash STUB_IDS="$IDS" expect_fail "did not run cleanly" "${CHECK[@]}" "$T/stub" "$T/files.tsv"
STUB_MODE=nodump STUB_IDS="$IDS" expect_fail "wrote no state dump" "${CHECK[@]}" "$T/stub" "$T/files.tsv"
pass "a binary that exits non-zero, and one that writes no dump, fail closed"
# same ids, one changed hash: a binary built from an older manifest
sed '1s/[0-9a-f]\{64\}$/0000000000000000000000000000000000000000000000000000000000000000/' "$T/files.tsv" > "$T/changed.tsv"
cmp -s "$T/files.tsv" "$T/changed.tsv" && fail "test setup: the TSV did not change"
STUB_IDS="$IDS" expect_fail "different manifest" "${CHECK[@]}" "$T/stub" "$T/changed.tsv"
grep -q '0000000000000000' "$T/xout" || fail "the first missing line is not printed"
pass "same ids with a changed hash: the check fails and prints the line"
# whitespace-only and comment lines are skipped, as the build does
{ cat "$T/files.tsv"; printf '   \n# a comment\n\n'; } > "$T/spaced.tsv"
STUB_IDS="$IDS" "${CHECK[@]}" "$T/stub" "$T/spaced.tsv" >/dev/null || fail "blank/comment lines were not skipped"
pass "whitespace-only and comment lines are skipped"
unset FERRUM_TEST_COMPONENTS_MANIFEST XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME

# 4. package-linux.sh: a package never gets built without a list by accident
expect_fail "no component list" "${PACK[@]}" --out "$T/pkg" --no-build
pass "package-linux.sh with no --components and no --dev-no-components fails"
expect_fail "non-empty directory" "${PACK[@]}" --components "" --out "$T/pkg" --no-build
expect_fail "non-empty directory" "${PACK[@]}" --out "$T/pkg" --no-build --components
pass "package-linux.sh --components with an empty or missing value fails"
mkdir "$T/nocomp"
expect_fail "no component list" "${PACK[@]}" --components "$T/nocomp" --out "$T/pkg" --no-build
pass "package-linux.sh --components without components.tsv fails with 'no component list'"
expect_fail "exclude each other" "${PACK[@]}" --components "$T/nocomp" --dev-no-components --out "$T/pkg" --no-build
mkdir "$T/comp"; cp "$T/files.tsv" "$T/comp/components.tsv"
printf '#!/bin/sh\nexit 1\n' > "$T/failing"; chmod +x "$T/failing"
# a release needs the project's LICENSE file: without it the run stops before any build, naming what to add
if [ ! -f "$REPO/LICENSE" ]; then
  expect_fail "Add the project's LICENSE file before packaging a release" "${PACK[@]}" --components "$T/comp" --bin "$T/failing" --out "$T/pkg"
  [ ! -e "$T/pkg" ] || fail "a package directory was written although the LICENSE is missing"
  pass "package-linux.sh refuses a release without a LICENSE file"
expect_fail "needs --check" "${PACK[@]}" --components "$T/comp" --allow-no-license --bin "$T/failing" --out "$T/pkg"
[ ! -e "$T/pkg" ] || fail "--allow-no-license without --check wrote packages"
pass "package-linux.sh refuses --allow-no-license without --check"
else
  echo "skip: the repository has a LICENSE file; the missing-LICENSE refusal is not tested"
fi
expect_fail "did not run cleanly" "${PACK[@]}" --components "$T/comp" --allow-no-license --check --bin "$T/failing" --out "$T/pkg"
[ ! -e "$T/pkg" ] || fail "a package directory was written although the check failed"
pass "package-linux.sh with a good TSV and a failing check stops before packaging"
mkdir "$T/comp_inc"; cp "$T/files.tsv" "$T/comp_inc/components.tsv"; echo "server-aarch64: not built" > "$T/comp_inc/.incomplete"
expect_fail ".incomplete" "${PACK[@]}" --components "$T/comp_inc" --bin "$T/failing" --out "$T/pkg"
expect_fail "did not run cleanly" "${PACK[@]}" --components "$T/comp_inc" --allow-incomplete --allow-no-license --check --bin "$T/failing" --out "$T/pkg"
pass "package-linux.sh refuses an .incomplete directory unless --allow-incomplete"

# 5. release-components.sh refuses output directories that are not its own (before any build)
mkdir "$T/foreign"; echo keep > "$T/foreign/precious"
expect_fail "was not written by this script" "${REL[@]}" --out "$T/foreign"
[ "$(cat "$T/foreign/precious")" = keep ] || fail "a foreign directory was touched"
pass "release-components.sh refuses a non-empty directory it did not write"
mkdir "$T/h"
HOME="$T/h" expect_fail "refusing to use" "${REL[@]}" --out "$T/h"
expect_fail "refusing to use" "${REL[@]}" --out "$REPO"
expect_fail "refusing to use" "${REL[@]}" --out "$REPO/dist"
expect_fail "refusing to use" "${REL[@]}" --out /
pass "release-components.sh refuses the home directory, the repository root, dist and /"
# the new flags are accepted (the run stops at the output-directory check, before any build)
expect_fail "was not written by this script" "${REL[@]}" --no-grammars --no-zip --out "$T/foreign"
expect_fail "unknown argument: --no-grammar" "${REL[@]}" --no-grammar --out "$T/foreign"
expect_fail "was not written by this script" "${REL[@]}" --no-language-servers --out "$T/foreign"
pass "release-components.sh accepts --no-grammars, --no-zip and --no-language-servers and refuses a misspelt flag"

[ "$QUICK" = 0 ] || { echo "all quick checks passed (the real build was skipped; pass --full to run it)"; exit 0; }

# 6. the real x86_64 build, once. It is a one-architecture run, so it must be marked as such.
#    The language servers are the stand-ins of 2c (the list, the cache and "no network" are still exported).
command -v zip >/dev/null 2>&1 && command -v unzip >/dev/null 2>&1 || fail "the real part needs zip and unzip"
R="$T/real"
bash "$REPO/scripts/release-components.sh" --no-aarch64 --out "$R" > "$T/release.log" 2>&1 || { tail -30 "$T/release.log" >&2; fail "release-components.sh --no-aarch64"; }
V="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
ZIPN="ferrum-components-$V-linux-x86_64-incomplete.zip"
[ "$(wc -l < "$R/components.tsv")" = 21 ] || fail "components.tsv should have 21 lines (the server, the font, four grammar groups, 15 language servers)"
[ "$(grep '^lsp-' "$R/components.tsv")" = "$(cat "$LP/out.tsv")" ] || fail "the language server lines are not those of the fetched files"
cmp -s "$R/ferrum-language-servers-NOTICES.txt" "$LP/out/ferrum-language-servers-NOTICES.txt" || fail "ferrum-language-servers-NOTICES.txt is not the fetch step's"
grep -q "^language server lines: 15 lines, .* SHA-256 of the lines $(sha256sum < "$LP/out.tsv" | cut -d' ' -f1)\$" "$T/release.log" || fail "the language server lines' summary is not printed"
grep -q "the offline zip holds no language server" "$T/release.log" || fail "the run does not say that the zip holds no language server"
[ "$(cut -f1 "$R/components.tsv" | LC_ALL=C sort | uniq -d | wc -l)" = 0 ] || fail "an id appears twice"
GFILES=(); for g in web systems scripting data; do GFILES+=("ferrum-grammars-$g-$V-linux-x86_64.so"); done
for f in "ferrum-server-$V-x86_64" SymbolsNerdFontMono-Regular.ttf "${GFILES[@]}"; do
  line="$(awk -F'\t' -v f="$f" '$2 == f' "$R/components.tsv")"
  [ "$(printf '%s' "$line" | cut -f4)" = "$(sha256sum "$R/$f" | cut -d' ' -f1)" ] || fail "hash of $f"
  [ "$(printf '%s' "$line" | cut -f3)" = "$(wc -c < "$R/$f" | tr -d ' ')" ] || fail "size of $f"
done
grep -q '^server lines:' "$T/release.log" && grep -q "^server-x86_64	" "$T/release.log" || fail "the server lines are not printed"
WANT_ZIP="$( { echo "ferrum-server-$V-x86_64"; echo SymbolsNerdFontMono-Regular.ttf; echo ferrum-grammars-NOTICES.txt; printf '%s\n' "${GFILES[@]}"; (cd "$REPO/crates/ferrum-gfx/fonts" && ls SymbolsNerdFont-*.txt); } | LC_ALL=C sort | tr '\n' ' ')"
[ "$(unzip -Z1 "$R/$ZIPN" | LC_ALL=C sort | tr '\n' ' ')" = "$WANT_ZIP" ] || fail "the zip does not hold exactly the server, the font, its five licence files, the four grammar libraries and their notices at its root (and no language server)"
cmp -s "$R/ferrum-grammars-NOTICES.txt" <(bash "$REPO/scripts/third-party-notices.sh" --grammars) || fail "ferrum-grammars-NOTICES.txt is not the grammar notice"
for f in "$REPO"/crates/ferrum-gfx/fonts/SymbolsNerdFont-*.txt; do cmp -s "$f" "$R/$(basename "$f")" || fail "$(basename "$f") beside the font differs from the repository's"; done
bash "$REPO/scripts/check-licenses.sh" --components "$R" > "$T/lic-real.out" 2>&1 || { cat "$T/lic-real.out" >&2; fail "check-licenses.sh --components on the real output"; }
pass "real build: files, manifest hashes and sizes, server lines, zip"
[ -s "$R/.incomplete" ] && grep -q 'server-aarch64' "$R/.incomplete" || fail "no .incomplete marker naming server-aarch64"
grep -q 'WARNING: --no-aarch64' "$T/release.log" || fail "no warning for --no-aarch64"
grep -q 'upload exactly' "$T/release.log" && fail "a one-architecture run printed an upload list"
expect_fail ".incomplete" "${PACK[@]}" --components "$R" --no-build --out "$T/pkg2"
pass "a one-architecture run is marked .incomplete, warns, prints no upload list, and package-linux.sh refuses it"
# a second run into the same directory replaces it and gives the same zip and manifest
cp "$R/components.tsv" "$T/first.tsv"; Z1="$(sha256sum "$R/$ZIPN" | cut -d' ' -f1)"
bash "$REPO/scripts/release-components.sh" --no-aarch64 --out "$R" > "$T/release2.log" 2>&1 || fail "second run"
cmp -s "$T/first.tsv" "$R/components.tsv" || fail "the manifest changed between two runs"
[ "$Z1" = "$(sha256sum "$R/$ZIPN" | cut -d' ' -f1)" ] || fail "the zip is not reproducible"
pass "a second run reproduces the manifest and the zip"
# --no-grammars --no-zip (what build-windows.ps1 uses): the server and the font only, no grammar line, no zip
R2="$T/real2"
bash "$REPO/scripts/release-components.sh" --no-aarch64 --no-grammars --no-zip --out "$R2" > "$T/release3.log" 2>&1 || { tail -30 "$T/release3.log" >&2; fail "release-components.sh --no-grammars --no-zip"; }
[ "$(wc -l < "$R2/components.tsv")" = 17 ] || fail "--no-grammars: components.tsv should have 17 lines (the server, the font, 15 language servers)"
grep -q '^grammars-' "$R2/components.tsv" && fail "--no-grammars left a grammars- line"
ls "$R2"/ferrum-grammars-* "$R2"/*.zip >/dev/null 2>&1 && fail "--no-grammars --no-zip left a grammar file or a zip"
pass "--no-grammars --no-zip: the server, the font and the language servers; no grammar line, no grammar file, no zip"
# --no-language-servers: a development output, marked and loud; no language server line or file
R3="$T/real3"
bash "$REPO/scripts/release-components.sh" --no-language-servers --no-aarch64 --no-grammars --no-zip --out "$R3" > "$T/release4.log" 2>&1 || { tail -30 "$T/release4.log" >&2; fail "release-components.sh --no-language-servers"; }
[ "$(wc -l < "$R3/components.tsv")" = 2 ] || fail "--no-language-servers: components.tsv should have 2 lines"
ls "$R3"/ferrum-lsp-* "$R3"/ferrum-language-servers-NOTICES.txt >/dev/null 2>&1 && fail "--no-language-servers left a language server file or the notices"
grep -q 'language servers' "$R3/.incomplete" && grep -q 'server-aarch64' "$R3/.incomplete" || fail ".incomplete does not name the language servers and server-aarch64"
grep -q 'WARNING: --no-language-servers' "$T/release4.log" || fail "no warning for --no-language-servers"
grep -q 'upload exactly' "$T/release4.log" && fail "a run without language servers printed an upload list"
grep -q '^language server lines:' "$T/release4.log" && fail "a run without language servers printed their lines"
expect_fail ".incomplete" "${PACK[@]}" --components "$R3" --no-build --out "$T/pkg3"
pass "--no-language-servers: marked .incomplete, warns, no upload list, and package-linux.sh refuses it"

TD="${FERRUM_TEST_TARGET_DIR:-$T/target}"
BIN="$TD/debug/ferrum"
( cd "$REPO" && CARGO_TARGET_DIR="$TD" FERRUM_COMPONENTS_MANIFEST="$R/components.tsv" cargo build -p ferrum ) > "$T/cargo.log" 2>&1 || { tail -20 "$T/cargo.log" >&2; fail "cargo build -p ferrum with the manifest"; }
[ "$(strings "$BIN" | grep -c "$(awk -F'\t' '$1 == "server-x86_64" {print $4}' "$R/components.tsv")")" -ge 1 ] || fail "the server hash is not in the binary"
"${CHECK[@]}" "$BIN" "$R/components.tsv" >/dev/null || fail "check-built-manifest.sh on the real binary"
grep -v '^server-x86_64' "$R/components.tsv" > "$T/one.tsv"
expect_fail "differs from" "${CHECK[@]}" "$BIN" "$T/one.tsv"
sed '1s/[0-9a-f]\{64\}$/0000000000000000000000000000000000000000000000000000000000000000/' "$R/components.tsv" > "$T/changed2.tsv"
expect_fail "different manifest" "${CHECK[@]}" "$BIN" "$T/changed2.tsv"
pass "real binary: carries the server hash; the check passes, and fails with a line removed or a hash changed"
echo "all checks passed"
