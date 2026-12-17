#!/usr/bin/env bash
# Fetch the language servers of scripts/lsp-servers.tsv and write them as component files.
#
# Usage: scripts/fetch-lsp-servers.sh --out DIR
#   --out DIR   where the files go (created when missing). Only new files are written there:
#               a DIR that already holds a ferrum-lsp-* file or the notices is refused.
#
# For every `file` line of the list: the download is taken from the cache or fetched from its
# project's release, its SHA-256 is compared with the list's, the one executable is taken out
# (gunzip, tar, unzip or python3's zipfile) and written, unchanged, to
#   DIR/ferrum-lsp-<server>-<server's version>-<platform>        (.exe for Windows)
# The executable must look like one for its platform (an ELF file for that processor, a Windows
# program, a Mach-O file for arm64 or a universal one holding arm64). The `licence` lines are
# fetched and checked the same way and written, with each server's name, version, project and
# licence, to
#   DIR/ferrum-language-servers-NOTICES.txt
# Every platform's file is written whatever machine this runs on: the list is the same for every
# build of a release. The output depends only on the list, so two runs write the same bytes.
#
# The cache (FERRUM_LSP_CACHE, default <repo>/dist/lsp-cache) keeps the downloads between runs,
# each under its SHA-256. A cached file is never trusted: its SHA-256 is computed again on every
# run, and one that does not match is removed and fetched again. With FERRUM_LSP_OFFLINE=1 nothing
# is fetched: a file that is not in the cache fails the run.
# Fails, naming the line's server and platform, on a download error, a SHA-256 that differs, a
# member that is not in the archive, an empty executable or one for another platform; nothing
# is left in DIR's place of a file that failed.
# Needs: sha256sum, gzip, tar, od, curl (unless offline), and unzip or python3 for a zip.
# The network is used only for the URLs of the list (https, github.com and where it redirects).
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
PINS="${FERRUM_TEST_LSP_PINS:-$REPO/scripts/lsp-servers.tsv}"
CACHE="${FERRUM_LSP_CACHE:-$REPO/dist/lsp-cache}"
OFFLINE="${FERRUM_LSP_OFFLINE:-}"
NOTICES_NAME="ferrum-language-servers-NOTICES.txt"
OUT=""

die() { echo "fetch-lsp-servers: $*" >&2; exit 1; }
while [ $# -gt 0 ]; do
  case "$1" in
    --out) [ $# -ge 2 ] && [ -n "$2" ] || die "--out needs a directory"; OUT="$2"; shift 2;;
    --out=*) OUT="${1#--out=}"; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) die "unknown argument: $1 (see --help)";;
  esac
done
[ -n "$OUT" ] || die "pass --out DIR"
[ -n "$CACHE" ] || die "FERRUM_LSP_CACHE is empty"

NEED_TOOLS=(sha256sum gzip tar od)
[ -n "$OFFLINE" ] || NEED_TOOLS+=(curl)
for tool in "${NEED_TOOLS[@]}"; do
  command -v "$tool" >/dev/null 2>&1 || die "'$tool' is not installed"
done
bash "$REPO/scripts/check-lsp-pins.sh" >/dev/null || die "the list of language servers is not in order (see above)"

mkdir -p "$OUT" "$CACHE"
OUT="$(cd "$OUT" && pwd -P)"
CACHE="$(cd "$CACHE" && pwd -P)"
for f in "$OUT"/ferrum-lsp-* "$OUT/$NOTICES_NAME"; do
  [ ! -e "$f" ] || die "$OUT already holds $(basename "$f"): choose a directory without language server files"
done
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-lsp-fetch.XXXXXX")"
WRITTEN=()
DONE=0
cleanup() {
  rm -rf "$WORK"
  # A run that failed leaves none of its files behind: a half-filled directory is not a release.
  if [ "$DONE" = 0 ]; then
    for f in "${WRITTEN[@]+"${WRITTEN[@]}"}"; do rm -f "$f"; done
  fi
}
trap cleanup EXIT

sha_of() { sha256sum "$1" | cut -d' ' -f1; }

# fetched <what> <sha256> <url>: the path of the verified download in the cache, in $FETCHED.
fetched() {
  local what="$1" sha="$2" url="$3" file got part
  file="$CACHE/$sha-${url##*/}"
  if [ -f "$file" ]; then
    got="$(sha_of "$file")"
    if [ "$got" = "$sha" ]; then FETCHED="$file"; return 0; fi
    echo "fetch-lsp-servers: $what: the cached $file has the SHA-256 $got, not $sha: removed, fetching it again" >&2
    rm -f "$file"
  fi
  [ -z "$OFFLINE" ] || die "$what: $url is not in the cache ($CACHE) and FERRUM_LSP_OFFLINE is set"
  part="$CACHE/.part.$$.${url##*/}"
  echo "    fetching $url" >&2
  curl -fsSL --proto '=https' --proto-redir '=https' --max-redirs 5 --retry 3 --connect-timeout 30 --max-filesize 536870912 -o "$part" "$url" \
    || { rm -f "$part"; die "$what: the download of $url failed"; }
  got="$(sha_of "$part")"
  if [ "$got" != "$sha" ]; then
    rm -f "$part"
    die "$what: SHA-256 MISMATCH for $url: the list has $sha, the download has $got. Nothing was written. If the project replaced the file, do not go on before knowing why."
  fi
  mv -f "$part" "$file"
  FETCHED="$file"
}

# zip_member <zip> <member> > output
zip_member() {
  if command -v unzip >/dev/null 2>&1; then
    unzip -p "$1" "$2"
  elif command -v python3 >/dev/null 2>&1; then
    python3 -I -c '
import shutil, sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z, z.open(z.getinfo(sys.argv[2])) as f:
    shutil.copyfileobj(f, sys.stdout.buffer)' "$1" "$2"
  else
    die "neither unzip nor python3 is installed (needed to read a .zip)"
  fi
}

# looks_like <platform> <file>: is the file an executable for the platform?
looks_like() {
  local platform="$1" hex n i
  hex="$(od -An -tx1 -N 96 "$2" | tr -d ' \n')"
  case "$platform" in
    linux-x86_64) [ "${hex:0:8}" = 7f454c46 ] && [ "${hex:36:4}" = 3e00 ];;
    linux-aarch64) [ "${hex:0:8}" = 7f454c46 ] && [ "${hex:36:4}" = b700 ];;
    windows-*) [ "${hex:0:4}" = 4d5a ];;
    macos-aarch64)
      if [ "${hex:0:8}" = cffaedfe ]; then
        [ "${hex:8:8}" = 0c000001 ]
      elif [ "${hex:0:8}" = cafebabe ]; then
        # a universal file: big-endian count, then 20 bytes per architecture, the processor first
        n=$((16#${hex:8:8}))
        [ "$n" -ge 1 ] && [ "$n" -le 4 ] || return 1
        for ((i = 0; i < n; i++)); do
          [ "${hex:$((16 + 40 * i)):8}" != 0100000c ] || return 0
        done
        return 1
      else
        return 1
      fi;;
    *) return 1;;
  esac
}

declare -A VERSION SPDX PROJECT FILES TEXTS
ORDER=()
NFILES=0
TOTAL=0
while IFS=$'\t' read -r kind a b c d e f; do
  case "$kind" in
    server)
      ORDER+=("$a"); VERSION[$a]="$b"; SPDX[$a]="$c"; PROJECT[$a]="$d"; FILES[$a]=""; TEXTS[$a]="";;
    file)
      name="$a"; platform="$b"; what="$name for $platform"
      target="ferrum-lsp-$name-${VERSION[$name]}-$platform"
      case "$platform" in windows-*) target="$target.exe";; esac
      echo "==> $target"
      fetched "$what" "$e" "$f"
      tmp="$WORK/exe"
      rm -f "$tmp"
      case "$c" in
        raw) cp "$FETCHED" "$tmp";;
        gz) gzip -dc "$FETCHED" > "$tmp" || die "$what: $FETCHED is not a gzip file";;
        tar.gz) tar -xzOf "$FETCHED" "$d" > "$tmp" || die "$what: no '$d' in $(basename "$FETCHED")";;
        zip) zip_member "$FETCHED" "$d" > "$tmp" || die "$what: no '$d' in $(basename "$FETCHED")";;
      esac
      [ -s "$tmp" ] || die "$what: the executable taken from $(basename "$FETCHED") is empty"
      looks_like "$platform" "$tmp" || die "$what: the file taken from $(basename "$FETCHED") is not an executable for $platform"
      WRITTEN+=("$OUT/$target")
      mv -f "$tmp" "$OUT/$target"
      chmod 644 "$OUT/$target"
      size="$(wc -c < "$OUT/$target" | tr -d ' ')"
      TOTAL=$((TOTAL + size)); NFILES=$((NFILES + 1))
      FILES[$name]+="  $target"$'\n'"      $f"$'\n'
      ;;
    licence)
      fetched "the licence text $b of $a" "$c" "$d"
      [ -s "$FETCHED" ] || die "the licence text $b of $a is empty"
      cp "$FETCHED" "$WORK/licence-$a-$b"
      TEXTS[$a]+="$b "
      ;;
  esac
done < <(grep -v -e '^#' -e '^$' "$PINS")
[ "$NFILES" -gt 0 ] || die "the list names no file"

# ---- the notices: every server's licence travels with the release ------------------------------
NOTICES="$WORK/notices"
{
  echo "Language servers Ferrum can install"
  echo "==================================="
  echo
  echo "Ferrum offers to install these language servers. Each file is the program its project"
  echo "published, unchanged: Ferrum's release carries it under the name listed here. Each server is"
  echo "its authors' work, under the licence printed below it."
  for name in "${ORDER[@]}"; do
    [ -n "${FILES[$name]}" ] || continue
    echo
    echo
    title="$name ${VERSION[$name]}"
    echo "$title"
    printf '%s\n' "$title" | sed 's/./-/g'
    echo "Project: ${PROJECT[$name]}"
    echo "Licence: ${SPDX[$name]}"
    echo "Files, each followed by where it was taken from:"
    printf '%s' "${FILES[$name]}"
    for t in ${TEXTS[$name]}; do
      echo
      echo "---- $name: $t ----"
      echo
      # the text as the project has it, with Unix line ends and one final line end
      sed 's/\r$//' "$WORK/licence-$name-$t"
      [ -z "$(tail -c 1 "$WORK/licence-$name-$t")" ] || echo
    done
  done
} > "$NOTICES"
WRITTEN+=("$OUT/$NOTICES_NAME")
mv -f "$NOTICES" "$OUT/$NOTICES_NAME"
chmod 644 "$OUT/$NOTICES_NAME"
DONE=1
echo "language servers: $NFILES files, $TOTAL bytes ($((TOTAL / 1048576)) MB), and $NOTICES_NAME, in $OUT"
