#!/usr/bin/env bash
# Tests for components-manifest.sh, check-built-manifest.sh, release-components.sh and the
# --components part of package-linux.sh. Everything happens in a temporary directory (never the
# real dist/); small stand-in files and a stand-in ferrum stub are used where a real build is not
# needed. The real x86_64 build runs once at the end (several minutes the first time).
#
# Usage: scripts/test-release-components.sh [--quick]
#   --quick   skip the real build (and so the zip, cargo and binary checks)
# Needs zip and unzip for the real part.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
QUICK=0
[ "${1:-}" != --quick ] || QUICK=1
T="$(mktemp -d "${TMPDIR:-/tmp}/test-release-components.XXXXXX")"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok: $*"; }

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
bash "$REPO/scripts/components-manifest.sh" 1.2.3 "$T/empty" >/dev/null 2>&1 && fail "a directory with no component was accepted"
pass "a directory without component files fails"

# 3. check-built-manifest.sh against a stub binary that writes the dump the real one writes
cat > "$T/stub" <<'STUB'
#!/usr/bin/env bash
# stand-in for ferrum: --no-render --script FILE; the script holds "dump-state PATH"
[ "$1 $2" = "--no-render --script" ] || exit 2
[ -z "${FERRUM_TEST_COMPONENTS_MANIFEST:-}" ] || exit 3
[ -z "${XDG_CONFIG_HOME:-}${XDG_STATE_HOME:-}${XDG_DATA_HOME:-}" ] || exit 4
for v in FERRUM_CONFIG_DIR FERRUM_STATE_DIR FERRUM_COMPONENTS_DIR; do [ -d "${!v}" ] || exit 5; done
out="$(awk '{print $2}' "$3")"
printf '{"components":{"manifest":%s}}\n' "$STUB_IDS" > "$out"
STUB
chmod +x "$T/stub"
export FERRUM_TEST_COMPONENTS_MANIFEST=leak XDG_CONFIG_HOME=/nonexistent XDG_STATE_HOME=/nonexistent XDG_DATA_HOME=/nonexistent
STUB_IDS='["symbols-font","server-x86_64"]' bash "$REPO/scripts/check-built-manifest.sh" "$T/stub" "$T/files.tsv" >/dev/null || fail "matching list rejected (or the environment was not cleaned)"
pass "check-built-manifest.sh accepts a matching list, with the environment cleaned"
if STUB_IDS='["server-x86_64"]' bash "$REPO/scripts/check-built-manifest.sh" "$T/stub" "$T/files.tsv" > "$T/out" 2>&1; then fail "a differing list was accepted"; fi
grep -q 'ids in the binary' "$T/out" && grep -q 'symbols-font' "$T/out" || fail "both lists are not printed"
pass "check-built-manifest.sh exits 1 and prints both lists on a mismatch"
if STUB_IDS='[]' bash "$REPO/scripts/check-built-manifest.sh" "$T/stub" "$T/files.tsv" >/dev/null 2>&1; then fail "an empty list was accepted"; fi
if STUB_IDS='[]' bash "$REPO/scripts/check-built-manifest.sh" "$T/stub" "$T/none.tsv" >/dev/null 2>&1; then fail "a missing TSV was accepted"; fi
pass "an empty binary list and a missing TSV fail"
unset FERRUM_TEST_COMPONENTS_MANIFEST XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME

# 4. package-linux.sh without the manifest file stops before building anything
mkdir "$T/nocomp"
if bash "$REPO/scripts/package-linux.sh" --components "$T/nocomp" --out "$T/pkg" --no-build > "$T/out" 2>&1; then fail "package-linux.sh ran without components.tsv"; fi
grep -q 'no component list' "$T/out" || fail "the message does not say 'no component list'"
pass "package-linux.sh --components without components.tsv fails with 'no component list'"

# 5. release-components.sh refuses an output directory that is not its own (needs zip, so it
#    checks the tools first and says so)
if command -v zip >/dev/null 2>&1; then
  mkdir "$T/foreign"; echo keep > "$T/foreign/precious"
  if bash "$REPO/scripts/release-components.sh" --out "$T/foreign" > "$T/out" 2>&1; then fail "a foreign non-empty --out was accepted"; fi
  [ "$(cat "$T/foreign/precious")" = keep ] || fail "a foreign directory was touched"
  pass "release-components.sh refuses a non-empty directory it did not write"
fi

[ "$QUICK" = 0 ] || { echo "all quick checks passed (the real build was skipped)"; exit 0; }

# 6. the real x86_64 build, once
command -v zip >/dev/null 2>&1 && command -v unzip >/dev/null 2>&1 || fail "the real part needs zip and unzip"
R="$T/real"
bash "$REPO/scripts/release-components.sh" --no-aarch64 --out "$R" > "$T/release.log" 2>&1 || { tail -30 "$T/release.log" >&2; fail "release-components.sh --no-aarch64"; }
V="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
[ "$(wc -l < "$R/components.tsv")" = 2 ] || fail "components.tsv should have 2 lines"
for f in "ferrum-server-$V-x86_64" SymbolsNerdFontMono-Regular.ttf; do
  line="$(awk -F'\t' -v f="$f" '$2 == f' "$R/components.tsv")"
  [ "$(printf '%s' "$line" | cut -f4)" = "$(sha256sum "$R/$f" | cut -d' ' -f1)" ] || fail "hash of $f"
  [ "$(printf '%s' "$line" | cut -f3)" = "$(wc -c < "$R/$f" | tr -d ' ')" ] || fail "size of $f"
done
grep -q '^server lines:' "$T/release.log" && grep -q "^server-x86_64	" "$T/release.log" || fail "the server lines are not printed"
unzip -Z1 "$R/ferrum-components-$V-linux-x86_64.zip" | sort | tr '\n' ' ' | grep -qx "SymbolsNerdFontMono-Regular.ttf ferrum-server-$V-x86_64 " || fail "the zip does not hold exactly the two files at its root"
pass "real build: files, manifest hashes and sizes, server lines, zip"
# a second run into the same directory replaces it and gives the same zip and manifest
cp "$R/components.tsv" "$T/first.tsv"; Z1="$(sha256sum "$R/ferrum-components-$V-linux-x86_64.zip" | cut -d' ' -f1)"
bash "$REPO/scripts/release-components.sh" --no-aarch64 --out "$R" > "$T/release2.log" 2>&1 || fail "second run"
cmp -s "$T/first.tsv" "$R/components.tsv" || fail "the manifest changed between two runs"
[ "$Z1" = "$(sha256sum "$R/ferrum-components-$V-linux-x86_64.zip" | cut -d' ' -f1)" ] || fail "the zip is not reproducible"
pass "a second run reproduces the manifest and the zip"

BIN="${CARGO_TARGET_DIR:-$REPO/target}/debug/ferrum"
( cd "$REPO" && FERRUM_COMPONENTS_MANIFEST="$R/components.tsv" cargo build -p ferrum ) > "$T/cargo.log" 2>&1 || { tail -20 "$T/cargo.log" >&2; fail "cargo build -p ferrum with the manifest"; }
[ "$(strings "$BIN" | grep -c "$(awk -F'\t' '$1 == "server-x86_64" {print $4}' "$R/components.tsv")")" -ge 1 ] || fail "the server hash is not in the binary"
bash "$REPO/scripts/check-built-manifest.sh" "$BIN" "$R/components.tsv" >/dev/null || fail "check-built-manifest.sh on the real binary"
grep -v '^server-x86_64' "$R/components.tsv" > "$T/one.tsv"
if bash "$REPO/scripts/check-built-manifest.sh" "$BIN" "$T/one.tsv" >/dev/null 2>&1; then fail "a TSV with a line removed was accepted"; fi
pass "real binary: carries the server hash; the check passes, and fails with a line removed"
echo "all checks passed"
