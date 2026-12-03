#!/usr/bin/env bash
# Tests for components-manifest.sh, check-built-manifest.sh, release-components.sh and the
# component options of package-linux.sh. Everything happens in a temporary directory (never the
# real dist/); small stand-in files and stand-in ferrum stubs are used where a real build is not
# needed. The real x86_64 build runs once at the end (several minutes the first time), with its
# own cargo target directory under the temporary directory, so target/ of the checkout is left
# as it was (the server build uses the usual target directory: it is a reproducible build of the
# same sources). Set FERRUM_TEST_TARGET_DIR to keep that directory between runs.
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
pass "release-components.sh accepts --no-grammars and --no-zip and refuses a misspelt flag"

[ "$QUICK" = 0 ] || { echo "all quick checks passed (the real build was skipped; pass --full to run it)"; exit 0; }

# 6. the real x86_64 build, once. It is a one-architecture run, so it must be marked as such.
command -v zip >/dev/null 2>&1 && command -v unzip >/dev/null 2>&1 || fail "the real part needs zip and unzip"
R="$T/real"
bash "$REPO/scripts/release-components.sh" --no-aarch64 --out "$R" > "$T/release.log" 2>&1 || { tail -30 "$T/release.log" >&2; fail "release-components.sh --no-aarch64"; }
V="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
ZIPN="ferrum-components-$V-linux-x86_64-incomplete.zip"
[ "$(wc -l < "$R/components.tsv")" = 6 ] || fail "components.tsv should have 6 lines (the server, the font, four grammar groups)"
[ "$(cut -f1 "$R/components.tsv" | LC_ALL=C sort | uniq -d | wc -l)" = 0 ] || fail "an id appears twice"
GFILES=(); for g in web systems scripting data; do GFILES+=("ferrum-grammars-$g-$V-linux-x86_64.so"); done
for f in "ferrum-server-$V-x86_64" SymbolsNerdFontMono-Regular.ttf "${GFILES[@]}"; do
  line="$(awk -F'\t' -v f="$f" '$2 == f' "$R/components.tsv")"
  [ "$(printf '%s' "$line" | cut -f4)" = "$(sha256sum "$R/$f" | cut -d' ' -f1)" ] || fail "hash of $f"
  [ "$(printf '%s' "$line" | cut -f3)" = "$(wc -c < "$R/$f" | tr -d ' ')" ] || fail "size of $f"
done
grep -q '^server lines:' "$T/release.log" && grep -q "^server-x86_64	" "$T/release.log" || fail "the server lines are not printed"
WANT_ZIP="$( { echo "ferrum-server-$V-x86_64"; echo SymbolsNerdFontMono-Regular.ttf; echo ferrum-grammars-NOTICES.txt; printf '%s\n' "${GFILES[@]}"; (cd "$REPO/crates/ferrum-gfx/fonts" && ls SymbolsNerdFont-*.txt); } | LC_ALL=C sort | tr '\n' ' ')"
[ "$(unzip -Z1 "$R/$ZIPN" | LC_ALL=C sort | tr '\n' ' ')" = "$WANT_ZIP" ] || fail "the zip does not hold exactly the server, the font, its five licence files, the four grammar libraries and their notices at its root"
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
[ "$(wc -l < "$R2/components.tsv")" = 2 ] || fail "--no-grammars: components.tsv should have 2 lines"
grep -q '^grammars-' "$R2/components.tsv" && fail "--no-grammars left a grammars- line"
ls "$R2"/ferrum-grammars-* "$R2"/*.zip >/dev/null 2>&1 && fail "--no-grammars --no-zip left a grammar file or a zip"
pass "--no-grammars --no-zip: two lines, no grammar line, no grammar file, no zip"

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
