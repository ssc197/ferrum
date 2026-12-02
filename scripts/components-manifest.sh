#!/usr/bin/env bash
# Print the component manifest (TSV: <id> <file> <size> <sha256>, tab separated) for every known
# component file found in a directory.
#
# Usage: scripts/components-manifest.sh <version> <dir>
#        scripts/components-manifest.sh --self-test
#
# Known files, by id (the ids and name rules of crates/ferrum-components/src/rules.rs):
#   server-x86_64        ferrum-server-<version>-x86_64
#   server-aarch64       ferrum-server-<version>-aarch64
#   symbols-font         SymbolsNerdFontMono-Regular.ttf
#   grammars-<group>     ferrum-grammars-<group>-<version>-<target>.so or .dll
#                        (group: web, systems, scripting, data)
# The size and the hash are those of the file as it is now, so run this after the last write to
# every file. The lines come out in the order above. Fails (exit 1, reason on stderr) when no
# known file is found, when a file is empty, when an id would appear twice (a .so and a .dll of
# one group) or when a line would break the rules the build applies. Reads only <dir>; the network
# is never used.
set -euo pipefail

die() { echo "components-manifest: $*" >&2; exit 1; }

# Rules of rules.rs::check_file_name that a file found by the patterns below could still break.
check_name() {
  local f="$1"
  case "$f" in
    ""|.*|*..*|*.|*" ") return 1;;
  esac
  [[ "$f" =~ ^[A-Za-z0-9._+-]+$ ]] || return 1
  local stem up
  stem="${f%%.*}"
  up="$(printf '%s' "$stem" | tr '[:lower:]' '[:upper:]')"
  case "$up" in CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9]) return 1;; esac
  return 0
}

manifest() {
  local version="$1" dir="$2"
  [[ "$version" =~ ^[A-Za-z0-9.+_-]+$ ]] || die "bad version '$version'"
  [ -d "$dir" ] || die "no such directory: $dir"
  local ids=() files=() id f g
  add() {
    local i
    for i in "${ids[@]+"${ids[@]}"}"; do
      [ "$i" != "$1" ] || die "id $1 would appear twice ($2 and another file): keep one of them in $dir"
    done
    ids+=("$1"); files+=("$2")
  }
  for id in x86_64 aarch64; do
    f="ferrum-server-$version-$id"
    [ -f "$dir/$f" ] && add "server-$id" "$f"
  done
  f="SymbolsNerdFontMono-Regular.ttf"
  [ -f "$dir/$f" ] && add symbols-font "$f"
  for g in web systems scripting data; do
    for f in "$dir"/ferrum-grammars-"$g"-"$version"-*.so "$dir"/ferrum-grammars-"$g"-"$version"-*.dll; do
      [ -f "$f" ] && add "grammars-$g" "$(basename "$f")"
    done
  done
  [ "${#ids[@]}" -gt 0 ] || die "no component file for version $version in $dir"
  local n size sha
  for n in "${!ids[@]}"; do
    f="${files[$n]}"
    check_name "$f" || die "bad file name '$f': only letters, digits and . - _ + are allowed, no leading dot, no .., no reserved Windows name"
    size="$(wc -c < "$dir/$f" | tr -d ' ')"
    [ "$size" -gt 0 ] || die "$dir/$f is empty"
    sha="$(sha256sum "$dir/$f" | cut -d' ' -f1)"
    [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "no sha256 for $dir/$f"
    printf '%s\t%s\t%s\t%s\n' "${ids[$n]}" "$f" "$size" "$sha"
  done
}

self_test() {
  local d out lines
  d="$(mktemp -d "${TMPDIR:-/tmp}/components-manifest.XXXXXX")"
  trap 'rm -rf "$d"' RETURN
  printf 'server bytes' > "$d/ferrum-server-9.9.9-x86_64"
  printf 'font bytes' > "$d/SymbolsNerdFontMono-Regular.ttf"
  printf 'not a component' > "$d/other.txt"
  out="$(manifest 9.9.9 "$d")"
  lines="$(printf '%s\n' "$out" | wc -l | tr -d ' ')"
  [ "$lines" = 2 ] || die "self-test: expected 2 lines, got $lines"
  printf '%s\n' "$out" | awk -F'\t' 'NF != 4 || $3 !~ /^[1-9][0-9]*$/ || $4 !~ /^[0-9a-f]{64}$/ { exit 1 }' \
    || die "self-test: a line is not <id> <file> <size> <64 hex>"
  [ "$(printf '%s\n' "$out" | cut -f1 | tr '\n' ' ')" = "server-x86_64 symbols-font " ] || die "self-test: wrong ids"
  [ "$(printf '%s\n' "$out" | head -1 | cut -f4)" = "$(sha256sum "$d/ferrum-server-9.9.9-x86_64" | cut -d' ' -f1)" ] || die "self-test: wrong hash"
  # Failures are loud: empty directory, empty file, both a .so and a .dll of a group.
  mkdir "$d/none"
  (manifest 9.9.9 "$d/none") >/dev/null 2>&1 && die "self-test: an empty directory was accepted"
  : > "$d/ferrum-server-9.9.9-aarch64"
  (manifest 9.9.9 "$d") >/dev/null 2>&1 && die "self-test: an empty file was accepted"
  rm "$d/ferrum-server-9.9.9-aarch64"
  printf 'a' > "$d/ferrum-grammars-web-9.9.9-linux.so"; printf 'b' > "$d/ferrum-grammars-web-9.9.9-windows.dll"
  (manifest 9.9.9 "$d") >/dev/null 2>&1 && die "self-test: a duplicate id was accepted"
  echo ok
}

case "${1:-}" in
  --self-test) [ $# -eq 1 ] || die "usage: components-manifest.sh --self-test"; self_test;;
  -h|--help) sed -n '2,19p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//';;
  *) [ $# -eq 2 ] || die "usage: components-manifest.sh <version> <dir> | --self-test"; manifest "$1" "$2";;
esac
