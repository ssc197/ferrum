#!/usr/bin/env bash
# Fetch the language servers of scripts/lsp-servers.tsv and write them as component files.
#
# Usage: scripts/fetch-lsp-servers.sh --out DIR [--archive-lines]
#   --out DIR   where the files go (created when missing). Only new files are written there:
#               a DIR that already holds a ferrum-lsp-* file or the notices is refused.
#   --archive-lines
#               for the one who changes the list: go on past an archive whose SHA-256 is not
#               the list's, print the `archive` lines of what was built at the end, and fail
#               (nothing is left in DIR) when one differed.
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
#
# A server of several files (LSP_TREES of crates/ferrum-components/src/rules.rs: clangd with its
# headers, the native TypeScript server with its library files) is written as ONE archive,
#   DIR/ferrum-lsp-<server>-<server's version>-<platform>.tar.gz
# which the editor (or a host's Ferrum server) unpacks where it installs it. Its `file` line names
# the directory inside the download that holds the server; the program (named by LSP_TREES) and
# the files of the `member` lines are taken from there, unchanged, and nothing else is. The
# archive is written by this script itself, byte for byte the same on every run: a POSIX ustar
# archive of directories and regular files only, sorted by path (as bytes), every time, owner and
# group zero, no links, then `gzip -n -9`. Every name must pass the rules the unpacker applies
# (letters, digits and . - _ + only, no leading or final dot, at most 99 bytes for a path), or
# the run fails. The SHA-256 of the archive is compared with the server's `archive` line: the
# compressed bytes depend on the gzip program (GNU gzip writes the same bytes in every version
# in use; the gzip of macOS does not), and every build of a release must name the same file.
#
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
# Needs: sha256sum, gzip, tar, od, find, sort, curl (unless offline), and unzip or python3 for a zip.
# The network is used only for the URLs of the list (https, github.com and where it redirects).
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
PINS="${FERRUM_TEST_LSP_PINS:-$REPO/scripts/lsp-servers.tsv}"
CACHE="${FERRUM_LSP_CACHE:-$REPO/dist/lsp-cache}"
OFFLINE="${FERRUM_LSP_OFFLINE:-}"
NOTICES_NAME="ferrum-language-servers-NOTICES.txt"
OUT=""
ARCHIVE_LINES=0
NEW_LINES=""
DIFFERED=0

die() { echo "fetch-lsp-servers: $*" >&2; exit 1; }
while [ $# -gt 0 ]; do
  case "$1" in
    --out) [ $# -ge 2 ] && [ -n "$2" ] || die "--out needs a directory"; OUT="$2"; shift 2;;
    --out=*) OUT="${1#--out=}"; shift;;
    --archive-lines) ARCHIVE_LINES=1; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) die "unknown argument: $1 (see --help)";;
  esac
done
[ -n "$OUT" ] || die "pass --out DIR"
[ -n "$CACHE" ] || die "FERRUM_LSP_CACHE is empty"

NEED_TOOLS=(sha256sum gzip tar od find sort)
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

# The servers of several files and their programs: the constant of rules.rs.
declare -A TREE_EXE TREE_WINDOWS_EXE
while IFS=: read -r t_name t_exe t_windows; do
  [ -z "$t_name" ] || { TREE_EXE[$t_name]="$t_exe"; TREE_WINDOWS_EXE[$t_name]="$t_windows"; }
done < <(sed -n 's/^pub const LSP_TREES: \[(&str, &str, &str); [0-9]*\] = \[\(.*\)\];$/\1/p' "$REPO/crates/ferrum-components/src/rules.rs" | tr -d '"() ' | awk -F, '{ for (i = 1; i + 2 <= NF; i += 3) printf "%s:%s:%s\n", $i, $(i + 1), $(i + 2) }')

# zip_members <zip> <directory> <member>...: unpack the members into the directory (a member
# that ends in / is a directory with everything below it).
zip_members() {
  local zip="$1" dir="$2"; shift 2
  if command -v unzip >/dev/null 2>&1; then
    local m args=()
    for m in "$@"; do
      case "$m" in */) args+=("$m*");; *) args+=("$m");; esac
    done
    unzip -q -o "$zip" "${args[@]}" -d "$dir"
  elif command -v python3 >/dev/null 2>&1; then
    python3 -I -c '
import sys, zipfile
dest, wanted = sys.argv[2], sys.argv[3:]
with zipfile.ZipFile(sys.argv[1]) as z:
    names = [n for n in z.namelist() if any(n == w or (w.endswith("/") and n.startswith(w)) for w in wanted)]
    for w in wanted:
        if not any(n == w or (w.endswith("/") and n.startswith(w)) for n in names):
            sys.exit("no " + w)
    z.extractall(dest, names)' "$zip" "$dir" "$@"
  else
    die "neither unzip nor python3 is installed (needed to read a .zip)"
  fi
}

zeros() { [ "$1" -eq 0 ] || head -c "$1" /dev/zero; }

# ustar_header <path> <0 file | 5 directory> <size> <mode>: one 512-byte header block. Every
# field is fixed but those four: time zero, owner and group zero and unnamed, no link.
ustar_header() {
  local path="$1" kind="$2" size="$3" mode="$4" fields sum
  fields="$(printf '%s%07o%07o%07o%011o%011o%sustar00' "$path" "$mode" 0 0 "$size" 0 "$kind")"
  # the sum of every byte, the checksum field counted as eight spaces (a NUL adds nothing)
  sum="$(printf '%s' "$fields" | od -An -v -tu1 | awk '{ for (i = 1; i <= NF; i++) s += $i } END { print s + 256 }')"
  printf '%s' "$path"; zeros $((100 - ${#path}))
  printf '%07o\0%07o\0%07o\0%011o\0%011o\0%06o\0 %s' "$mode" 0 0 "$size" 0 "$sum" "$kind"
  zeros 100
  printf 'ustar\00000'
  zeros 247
}

# build_tree <what> <download> <kind> <directory in it> <server> <platform> <output>: the archive
# of a server of several files.
build_tree() {
  local what="$1" download="$2" kind="$3" root="$4" name="$5" platform="$6" out="$7"
  local exe="${TREE_EXE[$name]}" stage="$WORK/stage" m wanted=() rel size
  case "$platform" in windows-*) exe="${TREE_WINDOWS_EXE[$name]}";; esac
  rm -rf "$stage"; mkdir "$stage"
  wanted=("$root/$exe")
  for m in ${MEMBERS[$name]}; do wanted+=("$root/$m"); done
  case "$kind" in
    tar.gz)
      local plain=()
      for m in "${wanted[@]}"; do plain+=("${m%/}"); done
      tar -xzf "$download" -C "$stage" --no-same-owner "${plain[@]}" || die "$what: a member is not in $(basename "$download") (wanted: ${wanted[*]})";;
    zip) zip_members "$download" "$stage" "${wanted[@]}" || die "$what: a member is not in $(basename "$download") (wanted: ${wanted[*]})";;
    *) die "$what: a server of several files comes as a tar.gz or a zip";;
  esac
  [ -d "$stage/$root" ] || die "$what: no directory '$root' in $(basename "$download")"
  for m in "${wanted[@]}"; do
    case "$m" in
      */) [ -d "$stage/$m" ] || die "$what: no directory '$m' in $(basename "$download")";;
      *) [ -f "$stage/$m" ] && [ ! -L "$stage/$m" ] || die "$what: no file '$m' in $(basename "$download")";;
    esac
  done
  [ -z "$(find "$stage" ! -type f ! -type d | head -1)" ] || die "$what: $(basename "$download") holds a link or a special file among the members: $(find "$stage" ! -type f ! -type d | head -3 | tr '\n' ' ')"
  [ -s "$stage/$root/$exe" ] || die "$what: the executable taken from $(basename "$download") is empty"
  looks_like "$platform" "$stage/$root/$exe" || die "$what: '$exe' of $(basename "$download") is not an executable for $platform"
  # Every directory and file, sorted by path as bytes; the names the unpacker accepts, and no
  # two that differ only in the case of their letters.
  local list="$WORK/list"
  (cd "$stage/$root" && { find . -mindepth 1 -type d | sed 's/^\.\///; s/$/\t5/'; find . -mindepth 1 -type f | sed 's/^\.\///; s/$/\t0/'; }) | LC_ALL=C sort -t "$(printf '\t')" -k1,1 > "$list"
  [ -s "$list" ] || die "$what: nothing was taken from $(basename "$download")"
  LC_ALL=C awk -F'\t' -v what="$what" '
    function bad(why) { printf "fetch-lsp-servers: %s: %s: %s\n", what, $1, why > "/dev/stderr"; problems++ }
    {
      if (length($1) > 99) bad("a path of more than 99 bytes")
      n = split($1, part, "/")
      if (n > 12) bad("more than 12 directories deep")
      for (i = 1; i <= n; i++) {
        if (part[i] !~ /^[A-Za-z0-9_+-][A-Za-z0-9._+-]*$/ || part[i] ~ /\.$/) bad("only letters, digits and . - _ + are allowed in a name, and no dot at its start or end")
        stem = toupper(part[i]); sub(/\..*$/, "", stem)
        if (stem ~ /^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$/) bad("a name Windows reserves")
      }
      lower = tolower($1)
      if (lower in seen) bad("differs from " seen[lower] " only in the case of its letters")
      seen[lower] = $1
    }
    END { if (NR > 2048) { printf "fetch-lsp-servers: %s: more than 2048 entries\n", what > "/dev/stderr"; problems++ } exit problems ? 1 : 0 }' "$list" \
    || die "$what: the unpacker would refuse the archive (see above)"
  {
    while IFS=$'\t' read -r rel kind; do
      if [ "$kind" = 5 ]; then
        ustar_header "$rel/" 5 0 493
      else
        size="$(wc -c < "$stage/$root/$rel" | tr -d ' ')"
        if [ "$rel" = "$exe" ]; then ustar_header "$rel" 0 "$size" 493; else ustar_header "$rel" 0 "$size" 420; fi
        cat "$stage/$root/$rel"
        zeros $(((512 - size % 512) % 512))
      fi
    done < "$list"
    zeros 1024
  } | gzip -n -9 > "$out" || die "$what: the archive could not be written"
  # The licence texts the list takes from the download itself (`member:` in a licence line).
  if [ ! -d "$WORK/members-$name" ]; then
    mkdir "$WORK/members-$name"
    cp -R "$stage/$root/." "$WORK/members-$name/"
    rm -f "$WORK/members-$name/$exe"
  fi
  rm -rf "$stage"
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

declare -A VERSION SPDX PROJECT FILES TEXTS MEMBERS ARCHIVE BUILT
# The members and the archives' SHA-256 are needed before the files they belong to.
while IFS=$'\t' read -r kind a b c _; do
  case "$kind" in
    member) MEMBERS[$a]+="$b ";;
    archive) ARCHIVE[$a/$b]="$c";;
  esac
done < <(grep -v -e '^#' -e '^$' "$PINS")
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
      if [ -n "${TREE_EXE[$name]:-}" ]; then
        # several files: one archive, built here
        target="$target.tar.gz"
        echo "==> $target"
        fetched "$what" "$e" "$f"
        tmp="$WORK/archive"
        rm -f "$tmp"
        build_tree "$what" "$FETCHED" "$c" "$d" "$name" "$platform" "$tmp"
        got="$(sha_of "$tmp")"
        NEW_LINES+="archive"$'\t'"$name"$'\t'"$platform"$'\t'"$got"$'\n'
        [ "$got" = "${ARCHIVE[$name/$platform]}" ] || DIFFERED=1
        [ "$got" = "${ARCHIVE[$name/$platform]}" ] || [ "$ARCHIVE_LINES" = 1 ] || die "$what: the archive that was built has the SHA-256 $got, the list's archive line has ${ARCHIVE[$name/$platform]}. Nothing was written. After a change of the server's version or members, put $got in the archive line. Otherwise this machine's gzip writes other bytes than the one the list was made with (GNU gzip is needed): every build of a release must name the same file."
        WRITTEN+=("$OUT/$target")
        mv -f "$tmp" "$OUT/$target"
        chmod 644 "$OUT/$target"
        size="$(wc -c < "$OUT/$target" | tr -d ' ')"
        TOTAL=$((TOTAL + size)); NFILES=$((NFILES + 1))
        FILES[$name]+="  $target"$'\n'"      $f"$'\n'
        continue
      fi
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
      case "$d" in
        member:*)
          # a text the server's own download carries: taken from the first one that was unpacked
          FETCHED="$WORK/members-$a/${d#member:}"
          [ -f "$FETCHED" ] || die "the licence text $b of $a: no '${d#member:}' among the members taken from its download (it needs a member line, and a file line before this one)"
          got="$(sha_of "$FETCHED")"
          [ "$got" = "$c" ] || die "the licence text $b of $a: SHA-256 MISMATCH for the member ${d#member:}: the list has $c, the download has $got"
          ;;
        *) fetched "the licence text $b of $a" "$c" "$d";;
      esac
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
  echo "published, unchanged: Ferrum's release carries it under the name listed here. A file that"
  echo "ends in .tar.gz holds a server of several files: the program and the files it needs, each"
  echo "one unchanged, taken from the project's own archive. Each server is its authors' work,"
  echo "under the licence printed below it."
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
if [ "$ARCHIVE_LINES" = 1 ]; then
  printf '%s' "$NEW_LINES"
  [ "$DIFFERED" = 0 ] || die "an archive that was built is not the one of its archive line (the lines above are those of this run). Nothing was written."
fi
DONE=1
echo "language servers: $NFILES files, $TOTAL bytes ($((TOTAL / 1048576)) MB), and $NOTICES_NAME, in $OUT"
