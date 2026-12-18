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
#   grammars-<group>     ferrum-grammars-<group>-<version>-<target>.so (or .dll), group = web, systems,
#                        scripting, data: found by that pattern; two matches for one group fail
#   lsp-<server>-<platform>  ferrum-lsp-<server>-<server's version>-<platform> (with .exe for a
#                        windows-* platform, and only there): the language servers, as
#                        scripts/fetch-lsp-servers.sh writes them. The servers and the platforms are
#                        LSP_SERVERS and LSP_PLATFORMS of rules.rs, read from that file; two matches
#                        for one server and platform fail. A server of several files (LSP_TREES
#                        of rules.rs) is ferrum-lsp-<server>-<server's version>-<platform>.tar.gz
#                        on every platform, and its line has a fifth field: the digest of the
#                        unpacked tree, which the editor checks after it unpacked the archive
#                        and before every start of the server. It is the SHA-256 of the tree's
#                        listing: one line per entry, sorted by path (as bytes),
#                        <path> TAB <size> TAB <sha256> for a file and <path>/ for a directory.
#                        The archive is unpacked into a temporary directory to compute it
# The size and the hash are those of the file as it is now, so run this after the last write to
# every file. The lines come out in the order above. A known file that is absent is skipped here:
# the caller (release-components.sh) asserts the id set it expects. Fails (exit 1, reason on
# stderr) when no known file is found, when a file is empty or when a line would break the rules the build applies. Reads only <dir> and rules.rs; the network
# is never used.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
RULES="$REPO/crates/ferrum-components/src/rules.rs"
die() { echo "components-manifest: $*" >&2; exit 1; }
# A list constant of rules.rs as words: rust_list LSP_SERVERS
rust_list() {
  sed -n "s/^pub const $1: \[&str; [0-9]*\] = \[\(.*\)\];\$/\1/p" "$RULES" | tr -d '",'
}
# The names of the servers of several files, as words.
tree_servers() {
  sed -n 's/^pub const LSP_TREES: \[(&str, &str, &str); [0-9]*\] = \[\(.*\)\];$/\1/p' "$RULES" | tr -d '"() ' | awk -F, '{ for (i = 1; i + 2 <= NF; i += 3) printf "%s ", $i }'
}

# tree_digest <archive>: the digest of the tree the archive unpacks to.
tree_digest() {
  local archive="$1" dir status=0
  dir="$(mktemp -d "${TMPDIR:-/tmp}/components-manifest-tree.XXXXXX")"
  (
    set -e
    tar -xzf "$archive" -C "$dir" --no-same-owner
    [ -z "$(find "$dir" -mindepth 1 ! -type f ! -type d | head -1)" ]
    cd "$dir"
    {
      find . -mindepth 1 -type d | sed 's/^\.\///; s/$/\tD/'
      find . -mindepth 1 -type f | sed 's/^\.\///' | while IFS= read -r f; do
        printf '%s\tF\t%s\t%s\n' "$f" "$(wc -c < "$f" | tr -d ' ')" "$(sha256sum "$f" | cut -d' ' -f1)"
      done
    } | LC_ALL=C sort -t "$(printf '\t')" -k1,1 | awk -F'\t' '$2 == "D" { printf "%s/\n", $1; next } { printf "%s\t%s\t%s\n", $1, $3, $4 }' | sha256sum | cut -d' ' -f1
  ) || status=1
  chmod -R u+rwX "$dir" 2>/dev/null || true
  rm -rf "$dir"
  return "$status"
}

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
  local ids=() files=() trees=() id f
  add() { ids+=("$1"); files+=("$2"); trees+=("${3:-}"); }
  for id in x86_64 aarch64; do
    f="ferrum-server-$version-$id"
    [ -f "$dir/$f" ] && add "server-$id" "$f"
  done
  f="SymbolsNerdFontMono-Regular.ttf"
  [ -f "$dir/$f" ] && add symbols-font "$f"
  local g m matches
  for g in web systems scripting data; do
    matches=()
    for m in "$dir"/ferrum-grammars-"$g"-"$version"-*.so "$dir"/ferrum-grammars-"$g"-"$version"-*.dll; do
      [ -f "$m" ] && matches+=("$(basename "$m")")
    done
    [ "${#matches[@]}" -le 1 ] || die "more than one file for grammars-$g in $dir: ${matches[*]}"
    [ "${#matches[@]}" -eq 0 ] || add "grammars-$g" "${matches[0]}"
  done
  # The language servers: named with the server's own version, so the pattern leaves it open.
  local servers platforms s p ext several is_tree
  several=" $(tree_servers)"
  servers="$(rust_list LSP_SERVERS)"; platforms="$(rust_list LSP_PLATFORMS)"
  { [ -n "$servers" ] && [ -n "$platforms" ]; } || die "LSP_SERVERS or LSP_PLATFORMS not found in $RULES"
  for s in $servers; do
    for p in $platforms; do
      ext=""
      case "$p" in windows-*) ext=".exe";; esac
      is_tree=""
      case "$several" in *" $s "*) ext=".tar.gz"; is_tree=1;; esac
      matches=()
      for m in "$dir"/ferrum-lsp-"$s"-*-"$p$ext"; do
        [ -f "$m" ] && matches+=("$(basename "$m")")
      done
      [ "${#matches[@]}" -le 1 ] || die "more than one file for lsp-$s-$p in $dir: ${matches[*]}"
      [ "${#matches[@]}" -eq 0 ] || add "lsp-$s-$p" "${matches[0]}" "$is_tree"
    done
  done
  [ "${#ids[@]}" -gt 0 ] || die "no component file for version $version in $dir"
  local n size sha tree
  for n in "${!ids[@]}"; do
    f="${files[$n]}"
    check_name "$f" || die "bad file name '$f': only letters, digits and . - _ + are allowed, no leading dot, no .., no reserved Windows name"
    size="$(wc -c < "$dir/$f" | tr -d ' ')"
    [ "$size" -gt 0 ] || die "$dir/$f is empty"
    sha="$(sha256sum "$dir/$f" | cut -d' ' -f1)"
    [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "no sha256 for $dir/$f"
    if [ -n "${trees[$n]}" ]; then
      tree="$(tree_digest "$dir/$f")" || die "$dir/$f is not an archive of plain files and directories"
      [[ "$tree" =~ ^[0-9a-f]{64}$ ]] || die "no digest for the tree of $dir/$f"
      printf '%s\t%s\t%s\t%s\t%s\n' "${ids[$n]}" "$f" "$size" "$sha" "$tree"
    else
      printf '%s\t%s\t%s\t%s\n' "${ids[$n]}" "$f" "$size" "$sha"
    fi
  done
}

self_test() {
  local out lines d
  SELF_TEST_DIR="$(mktemp -d "${TMPDIR:-/tmp}/components-manifest.XXXXXX")"
  d="$SELF_TEST_DIR"
  trap 'rm -rf "$SELF_TEST_DIR"' EXIT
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
  # Failures are loud: an empty directory and an empty file.
  mkdir "$d/none"
  (manifest 9.9.9 "$d/none") >/dev/null 2>&1 && die "self-test: an empty directory was accepted"
  : > "$d/ferrum-server-9.9.9-aarch64"
  (manifest 9.9.9 "$d") >/dev/null 2>&1 && die "self-test: an empty file was accepted"
  rm "$d/ferrum-server-9.9.9-aarch64"
  # grammar groups: one file each, after the font; a second file for a group is refused
  printf 'web' > "$d/ferrum-grammars-web-9.9.9-linux-x86_64.so"
  printf 'data' > "$d/ferrum-grammars-data-9.9.9-linux-x86_64.so"
  out="$(manifest 9.9.9 "$d")"
  [ "$(printf '%s\n' "$out" | cut -f1 | tr '\n' ' ')" = "server-x86_64 symbols-font grammars-web grammars-data " ] || die "self-test: wrong ids with grammars"
  printf 'web2' > "$d/ferrum-grammars-web-9.9.9-windows-x86_64.dll"
  (manifest 9.9.9 "$d") >/dev/null 2>&1 && die "self-test: two files for one group were accepted"
  rm "$d/ferrum-grammars-web-9.9.9-windows-x86_64.dll"
  # language servers: after the grammars, in the order of rules.rs; the name carries the server's
  # own version; .exe belongs to Windows only; a second version of one server is refused
  printf 'ty' > "$d/ferrum-lsp-ty-1.2.3-linux-x86_64"
  printf 'ra exe' > "$d/ferrum-lsp-rust-analyzer-2026-01-05-windows-x86_64.exe"
  printf 'not one' > "$d/ferrum-lsp-rust-analyzer-2026-01-05-linux-x86_64.exe"
  printf 'not one' > "$d/ferrum-lsp-nope-1.0-linux-x86_64"
  out="$(manifest 9.9.9 "$d")"
  [ "$(printf '%s\n' "$out" | cut -f1 | tr '\n' ' ')" = "server-x86_64 symbols-font grammars-web grammars-data lsp-rust-analyzer-windows-x86_64 lsp-ty-linux-x86_64 " ] || die "self-test: wrong ids with language servers"
  [ "$(printf '%s\n' "$out" | tail -1 | cut -f2,3)" = "ferrum-lsp-ty-1.2.3-linux-x86_64"$'\t'"2" ] || die "self-test: wrong language server line"
  printf 'ty2' > "$d/ferrum-lsp-ty-1.2.4-linux-x86_64"
  (manifest 9.9.9 "$d") >/dev/null 2>&1 && die "self-test: two versions of one language server were accepted"
  rm "$d/ferrum-lsp-ty-1.2.4-linux-x86_64"
  # a server of several files: its archive, on every platform, with the digest of its tree
  mkdir -p "$d/t/bin" "$d/t/lib/inc"
  printf 'program' > "$d/t/bin/clangd"; printf 'header' > "$d/t/lib/inc/a.h"; printf 'x' > "$d/t/lib.txt"
  (cd "$d/t" && tar -czf "$d/ferrum-lsp-clangd-7.0-linux-x86_64.tar.gz" bin lib lib.txt)
  printf 'not one' > "$d/ferrum-lsp-clangd-7.0-linux-x86_64"
  out="$(manifest 9.9.9 "$d" | grep '^lsp-clangd-')"
  local want
  want="$(printf 'bin/\nbin/clangd\t7\t%s\nlib/\nlib.txt\t1\t%s\nlib/inc/\nlib/inc/a.h\t6\t%s\n' "$(printf 'program' | sha256sum | cut -d' ' -f1)" "$(printf 'x' | sha256sum | cut -d' ' -f1)" "$(printf 'header' | sha256sum | cut -d' ' -f1)" | sha256sum | cut -d' ' -f1)"
  [ "$(printf '%s\n' "$out" | awk -F'\t' '{ print NF }')" = 5 ] || die "self-test: the line of a server of several files has no fifth field"
  [ "$(printf '%s\n' "$out" | cut -f1,2,5)" = "lsp-clangd-linux-x86_64"$'\t'"ferrum-lsp-clangd-7.0-linux-x86_64.tar.gz"$'\t'"$want" ] || die "self-test: wrong line for a server of several files: $out"
  echo ok
}

case "${1:-}" in
  --self-test) [ $# -eq 1 ] || die "usage: components-manifest.sh --self-test"; self_test;;
  -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//';;
  *) [ $# -eq 2 ] || die "usage: components-manifest.sh <version> <dir> | --self-test"; manifest "$1" "$2";;
esac
