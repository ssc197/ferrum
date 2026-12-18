#!/usr/bin/env bash
# Check that a components directory holds the files its component list describes.
#
# Usage: scripts/check-components-dir.sh DIR [--manifest-sha256 HEX] [--without-language-servers]
#   DIR       a directory with components.tsv, as scripts/release-components.sh writes it (or
#             dist\components of build-windows.ps1): <id> TAB <file> TAB <size> TAB <sha256>, and
#             a fifth field for a language server of several files.
#   --manifest-sha256 HEX
#             components.tsv itself must have this SHA-256. For a directory that travelled (from
#             the machine or the job that built it to the one that packages it): the hash is
#             handed over by another way than the directory, so a list that was changed on the
#             way is refused before anything is built from it.
#   --without-language-servers
#             the ferrum-lsp-* files need not be there (a package build reads only their lines:
#             the files are downloads). A language server file that IS there is still checked.
#
# Every line's file must be in DIR with exactly the size and the SHA-256 of its line; a file name
# may hold only letters, digits and . _ + - (so no line can name a file outside DIR). A directory
# marked .incomplete (a development output) is refused. Exit 0 and one "ok:" line when everything
# agrees; exit 1 with the reason otherwise. Reads DIR only; writes nothing; no network.
# Needs sha256sum, or shasum (macOS). Runs with the bash of macOS (3.2) too.
set -euo pipefail

die() { echo "check-components-dir: $*" >&2; exit 1; }
DIR=""
WANT_SHA=""
LSP_FILES=1
while [ $# -gt 0 ]; do
  case "$1" in
    --manifest-sha256) [ $# -ge 2 ] || die "--manifest-sha256 needs a value"; WANT_SHA="$2"; shift 2;;
    --manifest-sha256=*) WANT_SHA="${1#--manifest-sha256=}"; shift;;
    --without-language-servers) LSP_FILES=0; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    -*) die "unknown argument: $1 (see --help)";;
    *) [ -z "$DIR" ] || die "one directory only (got '$DIR' and '$1')"; DIR="$1"; shift;;
  esac
done
[ -n "$DIR" ] || die "pass the components directory (see --help)"
[ -d "$DIR" ] || die "$DIR is not a directory"
TSV="$DIR/components.tsv"
[ -s "$TSV" ] || die "no component list: $TSV is missing or empty"
[ ! -e "$DIR/.incomplete" ] || die "$DIR is marked .incomplete: it is a development output, not a release"

if command -v sha256sum >/dev/null 2>&1; then
  sha_of() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
  sha_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
  die "neither sha256sum nor shasum is installed"
fi

if [ -n "$WANT_SHA" ]; then
  [[ "$WANT_SHA" =~ ^[0-9a-f]{64}$ ]] || die "--manifest-sha256: '$WANT_SHA' is not a SHA-256 (64 lower-case hex digits)"
  GOT_SHA="$(sha_of "$TSV")"
  [ "$GOT_SHA" = "$WANT_SHA" ] || die "$TSV has the SHA-256 $GOT_SHA, expected $WANT_SHA: it is not the list that was built"
fi

CHECKED=0
SKIPPED=0
SEEN=" "
while IFS= read -r line || [ -n "$line" ]; do
  line="${line%$'\r'}"
  case "$line" in "#"*) continue;; esac
  [[ "$line" =~ ^[[:space:]]*$ ]] && continue
  IFS=$'\t' read -r id file size sha rest <<EOF
$line
EOF
  [[ "$id" =~ ^[a-z0-9_-]+$ ]] || die "bad id in the line: $line"
  case "$SEEN" in *" $id "*) die "the id $id is listed twice";; esac
  SEEN="$SEEN$id "
  [[ "$file" =~ ^[A-Za-z0-9._+-]+$ ]] || die "$id: bad file name '$file'"
  case "$file" in .*|*..*) die "$id: bad file name '$file'";; esac
  [[ "$size" =~ ^[0-9]+$ ]] || die "$id: bad size '$size'"
  [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "$id: bad SHA-256 '$sha'"
  [ -z "${rest:-}" ] || [[ "$rest" =~ ^[0-9a-f]{64}$ ]] || die "$id: bad fifth field '$rest'"
  f="$DIR/$file"
  if [ ! -e "$f" ]; then
    case "$id" in
      lsp-*) if [ "$LSP_FILES" = 0 ]; then SKIPPED=$((SKIPPED + 1)); continue; fi;;
    esac
    die "$id: $file is not in $DIR"
  fi
  { [ -f "$f" ] && [ ! -L "$f" ]; } || die "$id: $f is not a regular file"
  got_size="$(wc -c < "$f" | tr -d ' ')"
  [ "$got_size" = "$size" ] || die "$id: $file has $got_size bytes, the list says $size"
  got_sha="$(sha_of "$f")"
  [ "$got_sha" = "$sha" ] || die "$id: $file has the SHA-256 $got_sha, the list says $sha"
  CHECKED=$((CHECKED + 1))
done < "$TSV"
[ "$CHECKED" -gt 0 ] || die "$TSV lists no file that is in $DIR"
if [ "$SKIPPED" -gt 0 ]; then
  echo "ok: the $CHECKED files of $DIR are those components.tsv lists ($SKIPPED language server files are not there and were not checked)"
else
  echo "ok: the $CHECKED files of $DIR are those components.tsv lists"
fi
