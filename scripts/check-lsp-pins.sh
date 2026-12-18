#!/usr/bin/env bash
# Check scripts/lsp-servers.tsv, the list of the language servers a release carries (its header
# describes the lines).
#
# Usage: scripts/check-lsp-pins.sh [--ids | --online]
#   (no flag)  check the file, without the network: every line has its fields, a known kind, a
#              64-digit lower-case SHA-256 and an https URL on github.com inside the server's own
#              project (a release asset for a file, a file of the repository for a licence, or
#              for a licence `member:<path>`, a file its download carries); the
#              names are those of LSP_SERVERS and the platforms those of LSP_PLATFORMS
#              (crates/ferrum-components/src/rules.rs, read from there); every server has its
#              server line, a licence the list below allows, at least one licence text, and a
#              file or an absent line for every platform; nothing is there twice. A server of
#              several files (LSP_TREES of rules.rs) has an archive that names the directory its
#              files are taken from, `member` lines for the files beside its program, and for
#              every file line an `archive` line with the SHA-256 of the archive that is built.
#   --ids      after the same check, print the component ids the file stands for
#              (lsp-<server>-<platform>, one per line) and nothing else
#   --online   after the same check, download every file and licence text again into a fresh
#              temporary directory (no cache), check each SHA-256 and take each executable out
#              (scripts/fetch-lsp-servers.sh does it); the directory is removed afterwards
#
# Licences: a server is redistributed as its project built it, so its licence must allow that.
# MIT and Apache-2.0 do (the copyright notice and the licence text travel with the file: the
# notices), and so does Apache-2.0 with LLVM's exception (clangd), which only takes conditions
# away. Another licence fails here until someone has read it and added it to ALLOWED_SPDX
# (a licence with an exception is written there with - for the spaces around WITH).
# Exit 0 when everything holds; 1 with every problem on stderr otherwise.
# For this script's own tests only: FERRUM_TEST_LSP_PINS names another list.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
PINS="${FERRUM_TEST_LSP_PINS:-$REPO/scripts/lsp-servers.tsv}"
RULES="$REPO/crates/ferrum-components/src/rules.rs"
ALLOWED_SPDX="MIT Apache-2.0 Apache-2.0-WITH-LLVM-exception"
MODE=check
case "${1:-}" in
  "") ;;
  --ids) MODE=ids;;
  --online) MODE=online;;
  -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
  *) echo "usage: scripts/check-lsp-pins.sh [--ids | --online]" >&2; exit 2;;
esac
[ $# -le 1 ] || { echo "usage: scripts/check-lsp-pins.sh [--ids | --online]" >&2; exit 2; }
die() { echo "check-lsp-pins: $*" >&2; exit 1; }
[ -f "$PINS" ] || die "no list at $PINS"
[ -f "$RULES" ] || die "no $RULES"

# The names and the platforms the editor accepts: the constants of rules.rs, as one line of words.
rust_list() {
  sed -n "s/^pub const $1: \[&str; [0-9]*\] = \[\(.*\)\];\$/\1/p" "$RULES" | tr -d '",' | tr -s ' ' | sed 's/^ //; s/ $//'
}
SERVERS="$(rust_list LSP_SERVERS)"
PLATFORMS="$(rust_list LSP_PLATFORMS)"
[ -n "$SERVERS" ] || die "LSP_SERVERS not found in $RULES"
[ -n "$PLATFORMS" ] || die "LSP_PLATFORMS not found in $RULES"
# The servers of several files, as words "<name>:<program>:<program on Windows>".
TREES="$(sed -n 's/^pub const LSP_TREES: \[(&str, &str, &str); [0-9]*\] = \[\(.*\)\];$/\1/p' "$RULES" | tr -d '"() ' | awk -F, '{ for (i = 1; i + 2 <= NF; i += 3) printf "%s:%s:%s ", $i, $(i + 1), $(i + 2) }')"
grep -q '^pub const LSP_TREES' "$RULES" || die "LSP_TREES not found in $RULES"

IDS="$(LC_ALL=C awk -F'\t' -v servers="$SERVERS" -v platforms="$PLATFORMS" -v allowed="$ALLOWED_SPDX" -v trees="$TREES" -v mode="$MODE" '
function bad(msg) { printf "check-lsp-pins: line %d: %s\n", NR, msg > "/dev/stderr"; problems++ }
function miss(msg) { printf "check-lsp-pins: %s\n", msg > "/dev/stderr"; problems++ }
function sha_ok(s) { return s ~ /^[0-9a-f]+$/ && length(s) == 64 }
BEGIN {
  ns = split(servers, S, " "); np = split(platforms, P, " ")
  for (i = 1; i <= ns; i++) is_server[S[i]] = 1
  for (i = 1; i <= np; i++) is_platform[P[i]] = 1
  na = split(allowed, A, " "); for (i = 1; i <= na; i++) is_allowed[A[i]] = 1
  nt = split(trees, T3, " "); for (i = 1; i <= nt; i++) { split(T3[i], t, ":"); is_tree[t[1]] = 1 }
  word = "[A-Za-z0-9][A-Za-z0-9._+-]*"
}
/\r/ { bad("a carriage return (the file has Unix line ends)"); next }
/^#/ || /^$/ { next }
{
  for (i = 1; i <= NF; i++) {
    if ($i == "") { bad("an empty field (fields are separated by one tab)"); next }
    if ($i ~ /^ / || $i ~ / $/) { bad("a field starts or ends with a space"); next }
  }
}
$1 == "server" {
  if (NF != 5) { bad("a server line has 5 fields: server, name, version, licence, project URL"); next }
  if (!($2 in is_server)) { bad("unknown server \"" $2 "\" (LSP_SERVERS: " servers ")"); next }
  if ($2 in version) { bad("server " $2 " is there twice"); next }
  if ($3 !~ ("^" word "$")) bad("bad version \"" $3 "\": letters, digits and . + _ - only")
  expr = $4; gsub(/ WITH /, "-WITH-", expr)
  n = split(expr, T, " ")
  for (i = 1; i <= n; i++) {
    if (i % 2 == 0) { if (T[i] != "OR" && T[i] != "AND") bad("bad licence expression \"" $4 "\"") }
    else if (!(T[i] in is_allowed)) bad("licence " T[i] " of " $2 " is not one this check allows (" allowed "): read it, and add it to ALLOWED_SPDX only if it allows passing on the unchanged program")
  }
  if (n % 2 == 0) bad("bad licence expression \"" $4 "\"")
  if ($5 !~ ("^https://github\\.com/" word "/" word "$")) bad("the project URL must be https://github.com/<owner>/<repository>")
  version[$2] = $3; project[$2] = $5
  next
}
$1 == "file" {
  if (NF != 7) { bad("a file line has 7 fields: file, name, platform, kind, member, sha256, URL"); next }
  if (!($2 in version)) { bad("file line of \"" $2 "\" before (or without) its server line"); next }
  if (!($3 in is_platform)) { bad("unknown platform \"" $3 "\" (LSP_PLATFORMS: " platforms ")"); next }
  if (($2, $3) in seen) { bad($2 " for " $3 " is there twice"); next }
  seen[$2, $3] = "file"
  if ($2 in is_tree) {
    # Several files: the download is an archive, the member the directory they are taken from.
    if ($4 != "tar.gz" && $4 != "zip") bad($2 " is a server of several files: its download is a tar.gz or a zip")
    if ($5 !~ ("^" word "(/" word ")*$")) bad("bad member \"" $5 "\": the directory inside the archive that holds the server")
    tree_file[$2, $3] = 1
  } else if ($4 == "raw" || $4 == "gz") {
    if ($5 != "-") bad("kind " $4 " has no member: write -")
  } else if ($4 == "tar.gz" || $4 == "zip") {
    if ($5 !~ ("^" word "(/" word ")*$")) bad("bad member \"" $5 "\": a path inside the archive, each part of letters, digits and . + _ - and starting with a letter or a digit")
    else if (($3 ~ /^windows-/) != ($5 ~ /\.[eE][xX][eE]$/)) bad("member \"" $5 "\": a Windows executable ends in .exe, and only a Windows one")
  } else bad("unknown kind \"" $4 "\": raw, gz, tar.gz or zip")
  if (!sha_ok($6)) bad("the SHA-256 must be 64 lower-case hex digits")
  if (index($7, project[$2] "/releases/download/") != 1 || substr($7, length(project[$2]) + 20) !~ ("^" word "/" word "$"))
    bad("the URL must be a release asset of the project: " project[$2] "/releases/download/<release>/<file>")
  nfiles++
  next
}
$1 == "member" {
  if (NF != 3) { bad("a member line has 3 fields: member, name, path"); next }
  if (!($2 in version)) { bad("member line of \"" $2 "\" before (or without) its server line"); next }
  if (!($2 in is_tree)) { bad($2 " is a server of one file (LSP_TREES of rules.rs names those of several): it has no member line"); next }
  if ($3 !~ ("^" word "(/" word ")*/?$")) bad("bad member \"" $3 "\": a path below the server\x27s directory, each part of letters, digits and . + _ - and starting with a letter or a digit; a directory ends in /")
  if (($2, $3) in member_seen) bad("member " $3 " of " $2 " is there twice")
  member_seen[$2, $3] = 1
  next
}
$1 == "archive" {
  if (NF != 4) { bad("an archive line has 4 fields: archive, name, platform, sha256"); next }
  if (!(($2, $3) in tree_file)) { bad("archive line of " $2 " for " $3 " before (or without) its file line, or " $2 " is a server of one file"); next }
  if (($2, $3) in archive_seen) { bad("the archive of " $2 " for " $3 " is there twice"); next }
  archive_seen[$2, $3] = 1
  if (!sha_ok($4)) bad("the SHA-256 must be 64 lower-case hex digits")
  next
}
$1 == "absent" {
  if (NF != 4) { bad("an absent line has 4 fields: absent, name, platform, reason"); next }
  if (!($2 in version)) { bad("absent line of \"" $2 "\" before (or without) its server line"); next }
  if (!($3 in is_platform)) { bad("unknown platform \"" $3 "\" (LSP_PLATFORMS: " platforms ")"); next }
  if (($2, $3) in seen) { bad($2 " for " $3 " is there twice"); next }
  seen[$2, $3] = "absent"; nabsent++
  next
}
$1 == "licence" {
  if (NF != 5) { bad("a licence line has 5 fields: licence, name, title, sha256, URL"); next }
  if (!($2 in version)) { bad("licence line of \"" $2 "\" before (or without) its server line"); next }
  if ($3 !~ /^[A-Za-z0-9][A-Za-z0-9._-]*$/) bad("bad title \"" $3 "\"")
  if (($2, $3) in lic_seen) bad("licence text " $3 " of " $2 " is there twice")
  lic_seen[$2, $3] = 1
  if (!sha_ok($4)) bad("the SHA-256 must be 64 lower-case hex digits")
  if ($5 ~ /^member:/) {
    # a text the server\x27s own download carries: one of its member lines
    if (!(($2, substr($5, 8)) in member_seen)) bad("\"" $5 "\": " $2 " has no member line of that path before this line")
  } else if (index($5, project[$2] "/raw/") != 1 || substr($5, length(project[$2]) + 6) !~ ("^" word "(/" word ")+$"))
    bad("the URL must be a file of the project: " project[$2] "/raw/<release>/<path>")
  licences[$2]++
  next
}
{ bad("unknown line \"" $1 "\": server, file, member, archive, absent or licence") }
END {
  for (i = 1; i <= ns; i++) {
    s = S[i]
    if (!(s in version)) { miss("no server line for " s " (it is in LSP_SERVERS)"); continue }
    if (!licences[s]) miss("no licence line for " s)
    for (j = 1; j <= np; j++) {
      if (((s, P[j]) in tree_file) && !((s, P[j]) in archive_seen)) miss("no archive line for " s " on " P[j] " (the SHA-256 of the archive scripts/fetch-lsp-servers.sh builds; it prints it)")
      if (!((s, P[j]) in seen)) miss("no file and no absent line for " s " on " P[j])
      else if (seen[s, P[j]] == "file" && !problems && mode == "ids") print "lsp-" s "-" P[j]
    }
  }
  if (problems) exit 1
  if (mode != "ids") printf "ok: %d servers, %d files, %d absent\n", ns, nfiles, nabsent + 0
}' "$PINS")" || die "$PINS has the problem(s) above"

case "$MODE" in
  ids) [ -z "$IDS" ] || printf '%s\n' "$IDS";;
  check) printf '%s\n' "$IDS";;
  online)
    printf '%s\n' "$IDS"
    WORK="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-lsp-pins.XXXXXX")"
    trap 'rm -rf "$WORK"' EXIT
    FERRUM_LSP_CACHE="$WORK/cache" FERRUM_LSP_OFFLINE="" bash "$REPO/scripts/fetch-lsp-servers.sh" --out "$WORK/out" \
      || die "a download no longer matches $PINS (see above)"
    echo "ok: every file and licence text was downloaded again and has its SHA-256"
    ;;
esac
