#!/usr/bin/env bash
# Print the notes of a release: what is new in it, then the parts every release has.
#
# Usage: scripts/release-notes.sh [--version X.Y.Z] [--dir DIR] [--out FILE]
#   --version X.Y.Z   the release (default: the version in crates/ferrum/Cargo.toml)
#   --dir DIR         where the notes are kept (default <repo>/packaging/release-notes)
#   --out FILE        write the notes there instead of printing them
#
# DIR holds two kinds of file:
#   <version>.md   what is new in that version: written by hand for every release, Markdown, no
#                  heading of its own (the frame gives it one). A release without this file is
#                  refused: scripts/draft-release.sh and the release workflow stop before they
#                  build or upload anything.
#   frame.md       everything around it, the same for every release: the download table, the files
#                  Ferrum fetches by itself, the known limits. Two marks are replaced in it:
#                  {{VERSION}} by the version (so the table always names this release's files) and
#                  a line that is exactly {{WHATS_NEW}} by the text of <version>.md.
# Fails when either file is missing, when <version>.md holds no text, when it contains one of the
# two marks, or when the frame does not hold the {{WHATS_NEW}} line exactly once.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
die() { echo "release-notes: $*" >&2; exit 1; }
need_arg() { [ "$1" -ge 2 ] || die "$2 needs a value"; }

VERSION=""
DIR="$REPO/packaging/release-notes"
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --version) need_arg $# "$1"; VERSION="$2"; shift 2;;
    --dir) need_arg $# "$1"; DIR="$2"; shift 2;;
    --out) need_arg $# "$1"; OUT="$2"; shift 2;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) die "unknown argument: $1 (see --help)";;
  esac
done
[ -n "$VERSION" ] || VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "'$VERSION' is not a version (x.y.z)"
FRAME="$DIR/frame.md"
NEW="$DIR/$VERSION.md"
[ -f "$FRAME" ] || die "$FRAME is missing"
[ -f "$NEW" ] || die "$NEW is missing: write what is new in $VERSION there before making its release"
grep -q '[^[:space:]]' "$NEW" || die "$NEW holds no text"
! grep -q -e '{{VERSION}}' -e '{{WHATS_NEW}}' "$NEW" || die "$NEW contains {{VERSION}} or {{WHATS_NEW}}: those marks belong to the frame only"
[ "$(grep -c -x '{{WHATS_NEW}}' "$FRAME")" = 1 ] || die "$FRAME must hold the line {{WHATS_NEW}} exactly once"

TMP="$(mktemp "${TMPDIR:-/tmp}/ferrum-release-notes.XXXXXX")"
trap 'rm -f "$TMP"' EXIT
while IFS= read -r line || [ -n "$line" ]; do
  if [ "$line" = '{{WHATS_NEW}}' ]; then
    # The text as it is: no mark is replaced inside it.
    sed -e :a -e '/^[[:space:]]*$/{$d;N;ba' -e '}' "$NEW"
  else
    printf '%s\n' "${line//'{{VERSION}}'/$VERSION}"
  fi
done < "$FRAME" > "$TMP"
! grep -q -e '{{VERSION}}' -e '{{WHATS_NEW}}' "$TMP" || die "a mark was left in the notes"
if [ -n "$OUT" ]; then
  cp "$TMP" "$OUT"
else
  cat "$TMP"
fi
