#!/usr/bin/env bash
# Build the fully static (musl) ferrum-server reproducibly, in the `release-server` profile
# (release + panic = unwind, so a panicking service closes only its channel).
#
# Usage: scripts/build-server.sh [--out DIR] [--target-dir DIR] [--target TRIPLE]
#   --out DIR          also copy the binary to DIR/ferrum-server (aarch64: DIR/ferrum-server-aarch64)
#   --target-dir DIR   cargo target directory (default: <repo>/target)
#   --target TRIPLE    x86_64-unknown-linux-musl (default) or aarch64-unknown-linux-musl
#
# Local paths (the repository, $CARGO_HOME, the target directory) are remapped so the binary
# embeds none of them; incremental compilation is off; Cargo.lock is used as is (--locked).
# Afterwards the binary is checked to be static (no PT_INTERP) and its path, size and
# sha256 are printed. Needs the Rust target: rustup target add <TRIPLE> (user level). The
# aarch64 build links with the toolchain's own rust-lld and musl's self-contained objects,
# so no cross C toolchain is needed.
set -euo pipefail

TARGET=x86_64-unknown-linux-musl
EXTRA_RUSTFLAGS=""
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT=""
TARGET_DIR=""

usage() {
  sed -n '2,16p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --out) [ $# -ge 2 ] || { echo "--out needs a directory" >&2; exit 2; }; OUT="$2"; shift 2;;
    --out=*) OUT="${1#--out=}"; shift;;
    --target-dir) [ $# -ge 2 ] || { echo "--target-dir needs a directory" >&2; exit 2; }; TARGET_DIR="$2"; shift 2;;
    --target-dir=*) TARGET_DIR="${1#--target-dir=}"; shift;;
    --target) [ $# -ge 2 ] || { echo "--target needs a triple" >&2; exit 2; }; TARGET="$2"; shift 2;;
    --target=*) TARGET="${1#--target=}"; shift;;
    -h|--help) usage; exit 0;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2;;
  esac
done

case "$TARGET" in
  x86_64-unknown-linux-musl) OUT_NAME=ferrum-server;;
  aarch64-unknown-linux-musl)
    OUT_NAME=ferrum-server-aarch64
    # No aarch64 C toolchain needed: rust-lld + musl's self-contained crt objects.
    if [ -z "${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER:-}" ] && ! command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then
      export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
      EXTRA_RUSTFLAGS="-C linker-flavor=ld.lld -C link-self-contained=yes"
    fi;;
  *) echo "unsupported target: $TARGET (x86_64-unknown-linux-musl or aarch64-unknown-linux-musl)" >&2; exit 2;;
esac

[ -n "$TARGET_DIR" ] || TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target}"
mkdir -p "$TARGET_DIR"
TARGET_DIR="$(cd "$TARGET_DIR" && pwd -P)"
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_HOME_DIR="${RUSTUP_HOME:-$HOME/.rustup}"

# Longest prefixes first does not matter to rustc (the last matching flag wins), so the
# most specific ones go last: the target dir may live inside the repository.
REMAP="--remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$RUSTUP_HOME_DIR=/rustup --remap-path-prefix=$REPO=/ferrum --remap-path-prefix=$TARGET_DIR=/target"

export CARGO_INCREMENTAL=0
export CARGO_TARGET_DIR="$TARGET_DIR"
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$REMAP${EXTRA_RUSTFLAGS:+ $EXTRA_RUSTFLAGS}"

cd "$REPO"
cargo build --locked --profile release-server --target "$TARGET" -p ferrum-server --bin ferrum-server

BIN="$TARGET_DIR/$TARGET/release-server/ferrum-server"
[ -f "$BIN" ] || { echo "build produced no binary at $BIN" >&2; exit 1; }

# Static check: a dynamically linked ELF has a PT_INTERP program header.
if command -v readelf >/dev/null 2>&1; then
  if readelf -lW "$BIN" | grep -q 'INTERP'; then
    echo "error: $BIN is dynamically linked (has PT_INTERP)" >&2
    exit 1
  fi
elif command -v file >/dev/null 2>&1; then
  if file -b "$BIN" | grep -q 'interpreter'; then
    echo "error: $BIN is dynamically linked" >&2
    exit 1
  fi
else
  echo "warning: neither readelf nor file found; static check skipped" >&2
fi

# The binary must not embed local paths.
for p in "$REPO" "$CARGO_HOME_DIR" "$TARGET_DIR" "$HOME"; do
  if grep -qaF -- "$p/" "$BIN"; then
    echo "warning: $BIN contains the local path $p" >&2
  fi
done

SIZE="$(wc -c < "$BIN" | tr -d ' ')"
SHA="$(sha256sum "$BIN" | cut -d' ' -f1)"

if [ -n "$OUT" ]; then
  mkdir -p "$OUT"
  cp -f "$BIN" "$OUT/$OUT_NAME.tmp.$$"
  mv -f "$OUT/$OUT_NAME.tmp.$$" "$OUT/$OUT_NAME"
  BIN="$(cd "$OUT" && pwd -P)/$OUT_NAME"
fi

echo "path=$BIN"
echo "size=$SIZE"
echo "sha256=$SHA"
