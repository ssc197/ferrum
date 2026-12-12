#!/usr/bin/env bash
# Makes the public copy of the source tree.
#
#   scripts/export-public.sh <dest-dir> [--check] [--target <dir>]
#
#   <dest-dir>      where the copy goes: it must not exist or must be an empty folder (anything else is refused).
#                   Nothing outside <dest-dir> (and the build folder below) is written, moved or deleted.
#   --check         after the report, build and check the copy: `cargo check --workspace --all-targets` and
#                   `scripts/test-changed.sh --check-map`, both run inside <dest-dir>.
#   --target <dir>  the build folder for --check (CARGO_TARGET_DIR). Default: <dest-dir>/../.export-target
#   -h, --help      this text.
#
# What it does:
#   1. `git archive HEAD` into <dest-dir>: the tracked files of the current commit only. Uncommitted changes and
#      untracked files are not in the copy (a warning says so when there are any).
#   2. Removes docs/, Summary.md, .work/ and scripts/sync-public.sh from the copy: they stay in the development
#      repository.
#   3. Reports: (a) they are gone; (b) no text file of the copy names a path into them (a broken reference);
#      (c) a leak scan: failures for the maintainer's own user name and home path, other people's Windows home
#      paths, e-mail addresses, the words in FORBIDDEN_WORDS and commit-message trailers; warnings for `.claude/`.
#   The exit status is non-zero when any failure was reported or a --check command failed.
#   The script never pushes, never touches git remotes and never runs a command outside <dest-dir> and <dir>.
set -euo pipefail

# Maintainers add their own private names here (one word per entry); every entry is searched for, as a whole word,
# ignoring case, in every text file of the copy. Keep this empty in the repository: no name is written here.
FORBIDDEN_WORDS=()

# Reference scan (b): files that may name docs/<NAME>.md, docs/plans or Summary.md without it being a broken
# reference. "path-glob|reason", matched against the path relative to the copy.
REFERENCE_EXCEPTIONS=(
  "scripts/test-map.txt|rules for paths that exist only in the development repository (a rule that matches nothing is harmless)"
  "crates/ferrum-vault/tests/hub.rs|a test that checks the Vault document only when the file exists"
  "crates/ferrum/tests/term_agents_start.rs|a test that checks the Terminal agents document only when the file exists"
  "crates/ferrum/tests/agent_mode_launchers.rs|a test that checks the shipped guides name none of these files"
)

# Leak scan (c): e-mail addresses that may appear. "path-glob|reason", matched against the relative path.
EMAIL_EXCEPTIONS=(
  "LICENSE*|licence text"
  "THIRD-PARTY-NOTICES.txt|third-party notices name their authors"
  "packaging/licenses/*|licence texts of third-party software"
  "crates/*/fonts/*|font licence texts and notices"
  "crates/*/licenses/*|licence texts of third-party software"
  "assets/*|licence and notice files that travel with bundled assets"
)
# Address forms that are always fine.
EMAIL_OK_REGEX='(noreply@|@users\.noreply\.github\.com|@([A-Za-z0-9-]+\.)*(example|invalid|test|localhost)([^A-Za-z0-9-]|$)|name@file\.txt|:git@github\.com$|@[0-9]x\.png$)'
# Names after C:\Users\ or /mnt/c/Users/ that are placeholders, not people.
PLACEHOLDER_USERS='(<[^>]*>|%[a-z]+%|\$[a-z{(]|you|me[0-9]*|u|x|alice|ann|john smith|user|username|name|yourname|public|default|all users|administrator)'

usage() { sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

DEST=""; CHECK=0; TARGET=""
while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0;;
    --check) CHECK=1;;
    --target) [ $# -ge 2 ] || { echo "export-public: --target needs a folder" >&2; exit 2; }; TARGET="$2"; shift;;
    -*) echo "export-public: unknown option $1" >&2; usage >&2; exit 2;;
    *) [ -z "$DEST" ] || { echo "export-public: one destination only" >&2; exit 2; }; DEST="$1";;
  esac
  shift
done
[ -n "$DEST" ] || { usage >&2; exit 2; }

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
command -v git >/dev/null || { echo "export-public: git is needed" >&2; exit 2; }
git -C "$REPO" rev-parse --git-dir >/dev/null 2>&1 || { echo "export-public: $REPO is not a git checkout" >&2; exit 2; }

# ---- the destination: absent or empty, never the checkout, never above it ---------------------------
if [ -e "$DEST" ] || [ -L "$DEST" ]; then
  [ -d "$DEST" ] && [ ! -L "$DEST" ] || { echo "export-public: $DEST exists and is not a plain folder; refusing" >&2; exit 2; }
  [ -z "$(ls -A "$DEST")" ] || { echo "export-public: $DEST is not empty; refusing" >&2; exit 2; }
fi
mkdir -p "$DEST"
DEST="$(cd "$DEST" && pwd -P)"
case "$DEST" in
  /|"$HOME"|"$REPO"|"$REPO"/*) echo "export-public: refusing $DEST as a destination" >&2; exit 2;;
esac
case "$REPO" in "$DEST"/*) echo "export-public: the checkout is inside $DEST; refusing" >&2; exit 2;; esac
if [ -z "$TARGET" ]; then TARGET="$(dirname "$DEST")/.export-target"; fi

# The development-only paths (relative to the copy; no spaces).
DEV_ONLY="docs Summary.md .work scripts/sync-public.sh"

FAILS=0
fail() { echo "FAIL: $*"; FAILS=$((FAILS+1)); }
warn() { echo "warn: $*"; }

# ---- 1. the tracked files of HEAD ---------------------------------------------------------------
if [ -n "$(git -C "$REPO" status --porcelain --untracked-files=no)" ]; then
  warn "the checkout has uncommitted changes to tracked files; the copy has the last commit ($(git -C "$REPO" rev-parse --short HEAD)) only"
fi
git -C "$REPO" archive HEAD | tar -x -C "$DEST"
echo "exported $(git -C "$REPO" rev-parse --short HEAD) into $DEST"

# ---- 2. the development-only paths -------------------------------------------------------------------
for p in $DEV_ONLY; do rm -rf -- "${DEST:?}/$p"; done

# ---- 3. the report -----------------------------------------------------------------------------------
echo
echo "== (a) removed paths"
for p in $DEV_ONLY; do
  if [ -e "$DEST/$p" ]; then fail "$p still exists in the copy"; else echo "ok: $p is not in the copy"; fi
done

# Files to scan: every file of the copy; -I leaves binary files out.
glob_match() { # glob_match <relative path> <glob> (the glob's * crosses /)
  # shellcheck disable=SC2254
  case "$1" in $2) return 0;; esac; return 1
}
excepted() { # excepted <relative path> <exception-array-name>; prints nothing, returns 0 when excepted
  # (no `local -n`: macOS ships bash 3.2; the name is one of this script's own array names)
  local e
  eval 'for e in "${'"$2"'[@]}"; do glob_match "$1" "${e%%|*}" && return 0; done'
  return 1
}
# scan <description of the pattern> <grep options...> -- ...: prints "file:line:text" hits of the copy
# This script is left out: it holds the patterns and word lists it searches for.
scan() { (cd "$DEST" && grep -rIn --exclude=export-public.sh "$@" . 2>/dev/null | sed 's|^\./||') || true; }

echo
echo "== (b) references to docs/, Summary.md, .work/"
REFHITS="$(scan -E '(^|[^A-Za-z0-9_.-])docs/([A-Z_]*\.md|plans)|Summary\.md')"
REFBAD=0
while IFS= read -r line; do
  [ -n "$line" ] || continue
  f="${line%%:*}"
  excepted "$f" REFERENCE_EXCEPTIONS && continue
  echo "  $line" | cut -c1-200; REFBAD=$((REFBAD+1))
done <<<"$REFHITS"
if [ "$REFBAD" -gt 0 ]; then fail "$REFBAD reference(s) to files the copy does not have"; else echo "ok: no reference to a missing file"; fi
echo "  known non-references:"
for e in "${REFERENCE_EXCEPTIONS[@]}"; do echo "    ${e%%|*}  (${e#*|})"; done

echo
echo "== (c) leak scan"
# Prints "count file" lines for a pattern; returns hits to the caller through the global LEAKS.
LEAKS=0
report_hits() { # report_hits <label> <hits (file:line:text lines)> : prints counts per file, never the text
  local label="$1" hits="$2" n
  [ -n "$hits" ] || { echo "ok: $label: none"; return 0; }
  n="$(printf '%s\n' "$hits" | wc -l)"
  fail "$label: $n hit(s)"
  printf '%s\n' "$hits" | cut -d: -f1 | sort | uniq -c | sed 's/^ *\([0-9]*\) \(.*\)$/    \1 hit(s) in \2/'
  LEAKS=$((LEAKS+n))
}

ME="$(id -un 2>/dev/null || true)"
# The maintainer's home path and user name: derived now, never written into this file.
if [ -n "${HOME:-}" ] && [ "$HOME" != "/" ]; then
  report_hits "the maintainer's home path" "$(scan -F -e "$HOME")"
fi
case "$ME" in
  ""|root|user|ubuntu|runner|admin|build|ci|dev|test) echo "note: the user name '${ME:-?}' is too common to search for as a word; only the home path is searched";;
  *) report_hits "the maintainer's user name" "$(scan -i -w -F -e "$ME")";;
esac
# (a path that ends at Users, or goes on with a quote or a separator, names nobody; the comparison ignores case)
# (the patterns are built first: bash 3.2, macOS's, reads backslashes in quotes nested in "$(...)" differently)
MNT_OK="/mnt/[a-z]/Users/${PLACEHOLDER_USERS}([^A-Za-z0-9_-]|\$)"
WIN_OK='[A-Za-z]:\\{1,4}Users\\{1,4}'"${PLACEHOLDER_USERS}"'([^A-Za-z0-9_-]|$)'
report_hits "/mnt/<drive>/Users/ followed by a name" "$(scan -E '/mnt/[a-z]/Users/[A-Za-z0-9_<%$]' | grep -Eiv "$MNT_OK" || true)"
report_hits 'C:\Users\ followed by a name' "$(scan -E '[A-Za-z]:\\{1,4}Users\\{1,4}[A-Za-z0-9_<%$]' | grep -Eiv "$WIN_OK" || true)"

# e-mail addresses
# Every match is looked at on its own. The user and password part of a URL (https://user:pw@host) is not an
# address: such a match starts with :// and is dropped.
MAIL_RE='[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}'
MAILHITS="$(scan -o -E "(://[^/@ \"']*)?$MAIL_RE" | grep -Fv '://' | grep -Ev "$EMAIL_OK_REGEX" || true)"
MAILBAD=""
while IFS= read -r line; do
  [ -n "$line" ] || continue
  excepted "${line%%:*}" EMAIL_EXCEPTIONS && continue
  MAILBAD+="$line"$'\n'
done <<<"$MAILHITS"
report_hits "e-mail addresses" "${MAILBAD%$'\n'}"
echo "  allowed: noreply@, hosts under .example/.invalid/.test/.localhost, URL user parts, and the files:"
for e in "${EMAIL_EXCEPTIONS[@]}"; do echo "    ${e%%|*}  (${e#*|})"; done

if [ "${#FORBIDDEN_WORDS[@]}" -gt 0 ]; then
  for w in "${FORBIDDEN_WORDS[@]}"; do
    [ -n "$w" ] || continue
    report_hits "a word of FORBIDDEN_WORDS" "$(scan -i -w -F -e "$w")"
  done
else
  echo "note: FORBIDDEN_WORDS is empty (maintainers add their own private names at the top of this script)"
fi
report_hits "commit-message trailer 'Co-Authored-By'" "$(scan -i -F -e 'Co-Authored-By')"
report_hits "'Generated with'" "$(scan -i -F -e 'Generated with')"

# .claude/ : a warning only, per file; .gitignore and the product code that implements Claude Code support are left out.
CLAUDEHITS="$(scan -F -e '.claude/' | grep -Ev '^(\.gitignore|crates/[^/]+/src/)' || true)"
if [ -n "$CLAUDEHITS" ]; then
  warn ".claude/ is named in files outside .gitignore and the product code:"
  printf '%s\n' "$CLAUDEHITS" | cut -d: -f1 | sort | uniq -c | sed 's/^ *\([0-9]*\) \(.*\)$/    \1 hit(s) in \2/'
else
  echo "ok: no .claude/ reference outside .gitignore and the product code"
fi

echo
echo "== report: $FAILS failure(s)"
STATUS=0; [ "$FAILS" -eq 0 ] || STATUS=1

# ---- 4. --check -------------------------------------------------------------------------------------
if [ "$CHECK" = 1 ]; then
  echo
  echo "== (d) build and map check in the copy (build folder: $TARGET)"
  mkdir -p "$TARGET"
  export CARGO_TARGET_DIR="$TARGET"
  if (cd "$DEST" && cargo check --workspace --all-targets); then echo "ok: cargo check --workspace --all-targets"; else echo "FAIL: cargo check"; STATUS=1; fi
  if (cd "$DEST" && scripts/test-changed.sh --check-map); then echo "ok: test-changed.sh --check-map"; else echo "FAIL: test-changed.sh --check-map"; STATUS=1; fi
fi

exit "$STATUS"
