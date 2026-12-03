#!/usr/bin/env bash
# Build the four tree-sitter grammar groups as shared libraries (Linux).
#
# Usage: scripts/build-grammars.sh --out DIR [--target NAME] [--target-dir DIR]
#   --out DIR         where the four files go (created; existing files of the same names are replaced)
#   --target NAME     the name in the file names (default linux-<uname -m>)
#   --target-dir DIR  cargo target directory (default <repo>/target/grammars: its own, so the
#                     build cache of the editor is left alone)
#
# Writes DIR/ferrum-grammars-<group>-<version>-<target>.so for web, systems, scripting and data,
# each from `cargo build --release --locked -p ferrum-grammar-pack --no-default-features
# --features <group>`, then checks each file with objdump:
#   - its NEEDED libraries are only libc.so.6, libm.so.6, libgcc_s.so.1, libdl.so.2,
#     libpthread.so.0 and ld-linux-*;
#   - it has no RPATH and no RUNPATH;
#   - it defines only dynamic symbols ferrum_grammar_<lang>: no other symbol, in particular no ts_*
#     of tree-sitter's runtime (the app has its own copy).
#   - then `cargo test -p ferrum-grammar-pack --features <group> --test load` compares the exact set
#     of exported symbols with ferrum_syntax::grammar_symbol for the kinds of the group (no extra
#     ferrum_grammar_* export, none missing) and parses a sample with each. A file is moved into
#     --out only after all of this passed.
# Prints the name and size of each file. Needs cargo and objdump; nothing else, no network.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT=""
TARGET_NAME="linux-$(uname -m)"
TARGET_DIR="$REPO/target/grammars"
die() { echo "build-grammars: $*" >&2; exit 1; }
need_arg() { [ "$1" -ge 2 ] || die "$2 needs a value"; }
while [ $# -gt 0 ]; do
  case "$1" in
    --out) need_arg $# --out; OUT="$2"; shift 2;;
    --out=*) OUT="${1#--out=}"; shift;;
    --target) need_arg $# --target; TARGET_NAME="$2"; shift 2;;
    --target=*) TARGET_NAME="${1#--target=}"; shift;;
    --target-dir) need_arg $# --target-dir; TARGET_DIR="$2"; shift 2;;
    --target-dir=*) TARGET_DIR="${1#--target-dir=}"; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) die "unknown argument: $1 (see --help)";;
  esac
done
[ -n "$OUT" ] || die "--out DIR is required"
[[ "$TARGET_NAME" =~ ^[A-Za-z0-9._+-]+$ ]] || die "bad --target '$TARGET_NAME'"
if ! command -v cargo >/dev/null 2>&1 && [ -x "${CARGO_HOME:-$HOME/.cargo}/bin/cargo" ]; then
  PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"; export PATH
fi
for tool in cargo objdump; do
  command -v "$tool" >/dev/null 2>&1 || die "'$tool' is not installed"
done
VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
[ -n "$VERSION" ] || die "no version in crates/ferrum/Cargo.toml"
mkdir -p "$OUT"
trap 'rm -f "$OUT"/*.so.tmp' EXIT

check_file() { # <file>
  local f="$1" dump syms bad n
  dump="$(objdump -p "$f")" || die "objdump -p failed on $f"
  while read -r lib; do
    case "$lib" in
      libc.so.6|libm.so.6|libgcc_s.so.1|libdl.so.2|libpthread.so.0|ld-linux-*) ;;
      *) die "$f needs $lib (allowed: libc.so.6 libm.so.6 libgcc_s.so.1 libdl.so.2 libpthread.so.0 ld-linux-*)";;
    esac
  done < <(printf '%s\n' "$dump" | awk '$1 == "NEEDED" {print $2}')
  if printf '%s\n' "$dump" | grep -qE '^ +(RPATH|RUNPATH) '; then die "$f has an RPATH or RUNPATH"; fi
  # defined dynamic symbols: a line of `objdump -T` that does not mention *UND* (imported)
  syms="$(objdump -T "$f" | awk '/^[0-9a-f]+ / && !/\*UND\*/ {print $NF}' | LC_ALL=C sort)"
  [ -n "$syms" ] || die "$f exports no symbol"
  bad="$(printf '%s\n' "$syms" | grep -vE '^ferrum_grammar_[a-z_]+$' || true)"
  [ -z "$bad" ] || die "$f exports symbols that are not ferrum_grammar_*: $(printf '%s' "$bad" | tr '\n' ' ')"
  n="$(printf '%s\n' "$syms" | wc -l | tr -d ' ')"
  echo "    needed: $(printf '%s\n' "$dump" | awk '$1 == "NEEDED" {print $2}' | tr '\n' ' ')"
  echo "    exports ($n): $(printf '%s' "$syms" | tr '\n' ' ')"
}

for group in web systems scripting data; do
  echo "==> grammars-$group"
  ( cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --locked -p ferrum-grammar-pack --no-default-features --features "$group" ) \
    || die "cargo build failed for $group"
  built="$TARGET_DIR/release/libferrum_grammar_pack.so"
  [ -f "$built" ] || die "no $built after the build"
  dest="$OUT/ferrum-grammars-$group-$VERSION-$TARGET_NAME.so"
  cp -f "$built" "$dest.tmp"
  # check before the move: a rejected file is never left in --out
  check_file "$dest.tmp" || { rm -f "$dest.tmp"; exit 1; }
  # the exact export set: tests/load.rs compares it with ferrum_syntax::grammar_symbol for this group
  ( cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" cargo test --locked -q -p ferrum-grammar-pack --features "$group" --test load ) \
    || { rm -f "$dest.tmp"; die "tests/load.rs failed for $group: the exports differ from ferrum_syntax::grammar_symbol"; }
  chmod 644 "$dest.tmp"
  mv -f "$dest.tmp" "$dest"
  echo "    $(basename "$dest") $(wc -c < "$dest" | tr -d ' ') bytes"
done
echo "grammars written to $OUT"
