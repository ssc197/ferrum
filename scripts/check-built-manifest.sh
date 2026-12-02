#!/usr/bin/env bash
# Prove that a built ferrum binary carries the component list it was built with: run it once in
# script mode and compare the ids in its /components/manifest with the ids of the TSV.
#
# Usage: scripts/check-built-manifest.sh <ferrum binary> <components.tsv>
#
# Exit 0 when the two lists hold exactly the same ids; exit 1, with both lists printed, when they
# differ or the binary does not run. The binary runs with FERRUM_CONFIG_DIR, FERRUM_STATE_DIR and
# FERRUM_COMPONENTS_DIR set to fresh temporary directories (removed afterwards), without
# FERRUM_TEST_COMPONENTS_MANIFEST and without XDG_CONFIG_HOME, XDG_STATE_HOME and XDG_DATA_HOME,
# so it touches nothing of the user's. Needs jq or python3 to read the JSON.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: check-built-manifest.sh <ferrum binary> <components.tsv>" >&2; exit 2; }
BIN="$1"; TSV="$2"
[ -x "$BIN" ] || { echo "check-built-manifest: no executable at $BIN" >&2; exit 1; }
[ -s "$TSV" ] || { echo "check-built-manifest: no component list at $TSV (missing or empty)" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-manifest-check.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/config" "$WORK/state" "$WORK/components" "$WORK/home"
printf 'dump-state %s\n' "$WORK/state.json" > "$WORK/script.txt"

# The ids of the TSV: first column of every line that is not blank or a comment.
EXPECTED="$(awk -F'\t' 'NF > 0 && $1 !~ /^#/ && $1 != "" { sub(/\r$/, "", $1); print $1 }' "$TSV" | LC_ALL=C sort)"

if ! env -u XDG_CONFIG_HOME -u XDG_STATE_HOME -u XDG_DATA_HOME -u FERRUM_TEST_COMPONENTS_MANIFEST \
    HOME="$WORK/home" FERRUM_CONFIG_DIR="$WORK/config" FERRUM_STATE_DIR="$WORK/state" \
    FERRUM_COMPONENTS_DIR="$WORK/components" \
    timeout 120 "$BIN" --no-render --script "$WORK/script.txt" > "$WORK/run.log" 2>&1; then
  echo "check-built-manifest: $BIN did not run cleanly:" >&2
  tail -n 20 "$WORK/run.log" >&2
  exit 1
fi
[ -s "$WORK/state.json" ] || { echo "check-built-manifest: the run wrote no state dump" >&2; tail -n 20 "$WORK/run.log" >&2; exit 1; }

if command -v jq >/dev/null 2>&1; then
  ACTUAL="$(jq -r '.components.manifest[]' "$WORK/state.json" | LC_ALL=C sort)" \
    || { echo "check-built-manifest: /components/manifest missing from the dump" >&2; exit 1; }
elif command -v python3 >/dev/null 2>&1; then
  ACTUAL="$(python3 -I -c 'import json,sys; print("\n".join(sorted(json.load(open(sys.argv[1]))["components"]["manifest"])))' "$WORK/state.json")" \
    || { echo "check-built-manifest: /components/manifest missing from the dump" >&2; exit 1; }
else
  echo "check-built-manifest: needs jq or python3 to read the dump" >&2; exit 1
fi

if [ "$EXPECTED" != "$ACTUAL" ] || [ -z "$EXPECTED" ]; then
  echo "check-built-manifest: the binary's component list differs from $TSV" >&2
  echo "ids in $TSV:" >&2;            printf '  %s\n' ${EXPECTED:+$EXPECTED} >&2
  echo "ids in the binary (/components/manifest):" >&2; printf '  %s\n' ${ACTUAL:+$ACTUAL} >&2
  exit 1
fi
echo "ok: the binary carries exactly the $(printf '%s\n' "$EXPECTED" | wc -l | tr -d ' ') ids of $TSV"
