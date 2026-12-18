#!/usr/bin/env bash
# Build the release components and their manifest.
#
# Usage: scripts/release-components.sh [--out DIR] [--no-aarch64] [--no-language-servers] [--no-grammars]
#                                      [--no-zip] [--target NAME] [--target-dir DIR]
#                                      [--shared-release-files LIST]
#        scripts/release-components.sh --upload-lists DIR [--shared-release-files LIST]
#   --out DIR         output directory (default <repo>/dist/components). Replaced as a whole: it is
#                     built beside DIR and moved into place only when everything succeeded. An
#                     existing DIR is removed first only if it is empty or was written by this
#                     script (it holds the marker file .ferrum-components); anything else is refused.
#   --no-aarch64      DEVELOPMENT ONLY: build the x86_64 server only (for a machine without the
#                     aarch64 Rust target). The output is marked: a warning, a file .incomplete
#                     naming what is missing, a zip named ...-incomplete.zip, no upload list, and
#                     package-linux.sh refuses it unless given --allow-incomplete.
#   --no-language-servers
#                     DEVELOPMENT ONLY: fetch no language server and write none of their lines (a
#                     quick build, or a machine without the network and without the cache). The
#                     output is marked exactly as with --no-aarch64, and says that this build can
#                     install no language server. FERRUM_NO_LANGUAGE_SERVERS=1 does the same.
#   --no-grammars     build no grammar library and write no grammar line. For build-windows.ps1, which
#                     runs this script through WSL: it builds the four .dll itself and appends their
#                     lines, so the same ids must not also come from here (a duplicate id is refused
#                     by the manifest parser and by build.rs). Not for a Linux release.
#   --no-zip          write no offline zip (build-windows.ps1 makes the Windows zip, which holds the
#                     .dll too). Not for a Linux release.
#   --target NAME     the name in the zip and in the grammar files: ferrum-components-<version>-NAME.zip (default linux-x86_64)
#   --target-dir DIR  cargo target directory, passed to scripts/build-server.sh
#   --shared-release-files LIST
#                     what the release of the language servers already holds: a file with one
#                     "<sha256>  <file name>" line per file (the format of sha256sum). With gh:
#                       gh release view language-servers --json assets \
#                         --jq '.assets[] | "\(.digest | sub("^sha256:"; ""))  \(.name)"' > LIST
#                     The language server files are compared with it by name: a file that is there
#                     with the same hash is left out of the upload list, and a file that is there
#                     with ANOTHER hash stops the run (a published file is never replaced: a new
#                     build of a server gets a new version in scripts/lsp-servers.tsv). Without
#                     LIST every language server file is listed, with a reminder to compare.
#   --upload-lists DIR
#                     build nothing: print the two upload lists for DIR, a complete output of this
#                     script, and stop.
#
# Two releases receive the files. The language servers are published ONCE, in the release tagged
# "language-servers" that every version of Ferrum downloads them from: their names carry the
# server's own version, so an update of Ferrum finds the same file and downloads nothing again.
# Everything else goes to the release of the version (v<version>). The run prints one upload list
# for each; this script uploads nothing itself.
#
# The script asserts that the manifest holds exactly the ids it set out to build (EXPECTED_IDS
# below): a release can not silently omit a component.
# Writes into DIR:
#   ferrum-server-<version>-x86_64, ferrum-server-<version>-aarch64   scripts/build-server.sh builds
#   SymbolsNerdFontMono-Regular.ttf                                   the symbols font
#   SymbolsNerdFont-*.txt                                             its five licence files (not components)
#   ferrum-grammars-<group>-<version>-<target>.so                     web, systems, scripting, data:
#                                                                     scripts/build-grammars.sh builds them
#   ferrum-grammars-NOTICES.txt                                       the licence notices of the grammar crates and
#                                                                     the Rust standard library (not a component;
#                                                                     scripts/third-party-notices.sh --grammars),
#                                                                     beside the libraries and in the zip
#   ferrum-lsp-<server>-<server's version>-<platform>[.exe]           the language servers of scripts/lsp-servers.tsv,
#                                                                     for EVERY platform whatever --target is
#                                                                     (scripts/fetch-lsp-servers.sh: each is fetched
#                                                                     from its project's release or taken from the
#                                                                     cache, checked against the SHA-256 of that list,
#                                                                     and written unchanged). A server of several
#                                                                     files is one archive on every platform,
#                                                                     ferrum-lsp-<server>-<version>-<platform>.tar.gz,
#                                                                     built there from its project's download; its
#                                                                     manifest line also has the digest of its files
#   ferrum-language-servers-NOTICES.txt                               their names, versions, projects and licence
#                                                                     texts (not a component)
#   components.tsv                                                    the manifest (the one place it lives)
#   ferrum-components-<version>-<target>.zip                          the component files and the font's
#                                                                     licences at the zip's root (no components.tsv);
#                                                                     the grammar libraries and their notices are in it too.
#                                                                     The language servers are NOT in it (they are
#                                                                     several hundred MB): each is installed by itself,
#                                                                     from the release or with Install from File...
# The manifest is computed after the last write to every file, so its hashes are those of the files
# in DIR; those files are the ones to upload (the run prints one list for each release). Then it prints "server lines:" and the
# server lines of the manifest: the Windows and the Linux release are two runs of this script, and
# their server lines must agree before anything is uploaded (build-server.sh is reproducible only
# with the same commit and toolchain). After them it prints "language server lines:" with a SHA-256 of
# those lines: they depend only on scripts/lsp-servers.tsv, so they are the same in every build of a
# release, and the two runs must print the same value.
# Needs: cargo with the musl target(s), sha256sum, objdump (grammars), zip, and what
# scripts/fetch-lsp-servers.sh needs (curl, gzip, tar, od, unzip or python3).
# The network is used only for the language servers, and only for a file that is not yet in the cache
# (FERRUM_LSP_CACHE, default <repo>/dist/lsp-cache); nothing outside DIR and that cache is written or deleted.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT="$REPO/dist/components"
AARCH64=1
GRAMMARS=1
LSP=1
[ -z "${FERRUM_NO_LANGUAGE_SERVERS:-}" ] || LSP=0
ZIP=1
ZIP_TARGET=linux-x86_64
TARGET_DIR=""
SHARED_LIST=""
LISTS_ONLY=""

die() { echo "release-components: $*" >&2; exit 1; }
need_arg() { [ "$1" -ge 2 ] || die "$2 needs a value"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --out) need_arg $# --out; OUT="$2"; shift 2;;
    --out=*) OUT="${1#--out=}"; shift;;
    --no-aarch64) AARCH64=0; shift;;
    --no-language-servers) LSP=0; shift;;
    --no-grammars) GRAMMARS=0; shift;;
    --no-zip) ZIP=0; shift;;
    --target) need_arg $# --target; ZIP_TARGET="$2"; shift 2;;
    --target=*) ZIP_TARGET="${1#--target=}"; shift;;
    --target-dir) need_arg $# --target-dir; TARGET_DIR="$2"; shift 2;;
    --target-dir=*) TARGET_DIR="${1#--target-dir=}"; shift;;
    --shared-release-files) need_arg $# --shared-release-files; SHARED_LIST="$2"; shift 2;;
    --shared-release-files=*) SHARED_LIST="${1#--shared-release-files=}"; shift;;
    --upload-lists) need_arg $# --upload-lists; LISTS_ONLY="$2"; shift 2;;
    --upload-lists=*) LISTS_ONLY="${1#--upload-lists=}"; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) die "unknown argument: $1 (see --help)";;
  esac
done
[ -z "$SHARED_LIST" ] || [ -f "$SHARED_LIST" ] || die "--shared-release-files: no file $SHARED_LIST"

# The tag of the release every language server file is published under: the editor's own constant.
LSP_TAG="$(sed -n 's/^pub const LSP_RELEASE_TAG: &str = "\(.*\)";$/\1/p' "$REPO/crates/ferrum-components/src/rules.rs")"
[[ "$LSP_TAG" =~ ^[a-z0-9-]+$ ]] || die "LSP_RELEASE_TAG not found in crates/ferrum-components/src/rules.rs"

# shared_new_files DIR: the names of the language server files of DIR that the release of the
# language servers does not hold yet, one per line. With no list (--shared-release-files) that is
# every one of them. A file the release holds under the same name with another hash is an error:
# nothing that was published is ever replaced.
shared_new_files() {
  local dir="$1" f name sha line
  local -A have=()
  if [ -n "$SHARED_LIST" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      line="${line%$'\r'}"
      case "$line" in ""|"#"*) continue;; esac
      [[ "$line" =~ ^([0-9a-f]{64})[[:space:]]+\*?([A-Za-z0-9._+-]+)$ ]] || die "--shared-release-files: bad line '$line' (expected '<sha256>  <file name>')"
      sha="${BASH_REMATCH[1]}"; name="${BASH_REMATCH[2]}"
      [ -z "${have[$name]:-}" ] || [ "${have[$name]}" = "$sha" ] || die "--shared-release-files: $name is listed twice, with two hashes"
      have[$name]="$sha"
    done < "$SHARED_LIST"
  fi
  for f in "$dir"/ferrum-lsp-*; do
    [ -f "$f" ] || continue
    name="$(basename "$f")"
    if [ -n "${have[$name]:-}" ]; then
      sha="$(sha256sum "$f" | cut -d' ' -f1)"
      [ "$sha" = "${have[$name]}" ] || die "the release $LSP_TAG already holds $name with another hash (${have[$name]}; this build has $sha). A published file is never replaced: give the server a new version in scripts/lsp-servers.tsv, or find out why the file differs"
      continue
    fi
    printf '%s\n' "$name"
  done
}

# print_upload_lists DIR NEW: the upload list of each release. NEW: the output of shared_new_files.
print_upload_lists() {
  local dir="$1" new="$2"
  echo "upload exactly these files to the release v$VERSION: $(cd "$dir" && ls ferrum-server-* SymbolsNerdFontMono-Regular.ttf ferrum-grammars-*.so ferrum-grammars-NOTICES.txt ferrum-language-servers-NOTICES.txt ferrum-components-*.zip 2>/dev/null | tr '\n' ' ')"
  if [ -z "$new" ]; then
    echo "upload nothing to the release $LSP_TAG: it already holds every language server file of this build"
  else
    echo "upload exactly these files to the release $LSP_TAG (shared by every version; never replace a file that is there): $(printf '%s\n' "$new" | tr '\n' ' ')"
    [ -n "$SHARED_LIST" ] || echo "no --shared-release-files list was given, so that is every language server file: upload only those the release $LSP_TAG does not hold yet"
  fi
}

VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
[ -n "$VERSION" ] || die "no version in crates/ferrum/Cargo.toml"
if [ -n "$LISTS_ONLY" ]; then
  [ -f "$LISTS_ONLY/.ferrum-components" ] && [ -s "$LISTS_ONLY/components.tsv" ] || die "--upload-lists: $LISTS_ONLY is not an output of this script"
  [ ! -e "$LISTS_ONLY/.incomplete" ] || die "--upload-lists: $LISTS_ONLY is a development output (see its .incomplete): nothing of it is uploaded"
  ls "$LISTS_ONLY"/ferrum-lsp-* >/dev/null 2>&1 || die "--upload-lists: $LISTS_ONLY holds no language server file"
  NEW_SHARED="$(shared_new_files "$LISTS_ONLY")" || exit 1
  print_upload_lists "$LISTS_ONLY" "$NEW_SHARED"
  exit 0
fi
[ -n "$OUT" ] || die "--out is empty"
[[ "$ZIP_TARGET" =~ ^[A-Za-z0-9._+-]+$ ]] || die "bad --target '$ZIP_TARGET'"

FONT="$REPO/crates/ferrum-gfx/fonts/SymbolsNerdFontMono-Regular.ttf"
[ -s "$FONT" ] || die "no symbols font at $FONT"

# ---- the output directory: a fresh one, moved into place at the end -------------------------------
[ -n "${OUT%%/}" ] || die "refusing to use / as the output directory"
OUT_PARENT="$(dirname "$OUT")"
mkdir -p "$OUT_PARENT"
OUT="$(cd "$OUT_PARENT" && pwd -P)/$(basename "$OUT")"
case "$OUT" in /|"$REPO"|"$HOME"|"$REPO/dist") die "refusing to use $OUT as the output directory";; esac
if [ -e "$OUT" ]; then
  [ -d "$OUT" ] || die "$OUT exists and is not a directory"
  if [ -n "$(ls -A "$OUT")" ] && [ ! -f "$OUT/.ferrum-components" ]; then
    die "$OUT is not empty and was not written by this script (no .ferrum-components marker); choose another --out"
  fi
fi
# ---- preflight: everything that can be missing, before a long build -----------------------------
# A non-login shell (wsl.exe -e bash script) may not have rustup's directory on PATH.
if ! command -v cargo >/dev/null 2>&1 && [ -x "${CARGO_HOME:-$HOME/.cargo}/bin/cargo" ]; then
  PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"; export PATH
fi
NEED_TOOLS=(cargo sha256sum rustc)
[ "$ZIP" = 0 ] || NEED_TOOLS+=(zip)
[ "$GRAMMARS" = 0 ] || NEED_TOOLS+=(objdump)
# The grammar libraries are built for the host and named with the zip target (x86_64 by default).
[ "$GRAMMARS" = 0 ] || [ "$(uname -m)" = x86_64 ] || die "the grammar libraries are built for the host architecture and named $ZIP_TARGET: run on an x86_64 host (or pass --no-grammars)"
for tool in "${NEED_TOOLS[@]}"; do
  command -v "$tool" >/dev/null 2>&1 || die "'$tool' is not installed (needed to build and zip the components)"
done
SYSROOT="$(cd "$REPO" && rustc --print sysroot)"
# The ids this release consists of: the one place to extend.
EXPECTED_IDS=(server-x86_64 symbols-font)
GROUPS_=(web systems scripting data)
if [ "$GRAMMARS" = 1 ]; then
  for g in "${GROUPS_[@]}"; do EXPECTED_IDS+=("grammars-$g"); done
fi
TARGETS=(x86_64-unknown-linux-musl)
if [ "$AARCH64" = 1 ]; then
  TARGETS+=(aarch64-unknown-linux-musl)
  EXPECTED_IDS+=(server-aarch64)
fi
# The language servers: one id per `file` line of scripts/lsp-servers.tsv, for every platform.
LSP_IDS=()
if [ "$LSP" = 1 ]; then
  mapfile -t LSP_IDS < <(bash "$REPO/scripts/check-lsp-pins.sh" --ids) || true
  [ "${#LSP_IDS[@]}" -gt 0 ] || die "scripts/check-lsp-pins.sh found a problem in the list of language servers, or the list is empty (see above)"
  EXPECTED_IDS+=("${LSP_IDS[@]}")
else
  echo "WARNING: --no-language-servers: this build will have NO language servers to install. Development only." >&2
fi
for t in "${TARGETS[@]}"; do
  [ -d "$SYSROOT/lib/rustlib/$t" ] || die "the Rust target $t is not installed: run 'rustup target add $t' (user level; the aarch64 build links with the toolchain's rust-lld and needs no cross C compiler), or pass --no-aarch64 for an x86_64-only test build"
done

NEW="$(mktemp -d "$OUT.new.XXXXXX")"
BUILD="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-components-build.XXXXXX")"
trap 'rm -rf "$NEW" "$BUILD"' EXIT

# ---- the language servers: fetched (or taken from the cache), checked, written unchanged -------------
# First: a download that fails or does not match stops the run before the long builds.
if [ "$LSP" = 1 ]; then
  echo "==> language servers (scripts/fetch-lsp-servers.sh)"
  bash "$REPO/scripts/fetch-lsp-servers.sh" --out "$NEW" || die "could not fetch the language servers (see above); nothing was written to $OUT"
  [ -s "$NEW/ferrum-language-servers-NOTICES.txt" ] || die "the language servers' notices are empty"
  # Before the long builds: a file that differs from the published one of its name stops the run.
  NEW_SHARED="$(shared_new_files "$NEW")" || die "the language server files do not agree with the release $LSP_TAG (see above); nothing was written to $OUT"
fi

# ---- the servers -----------------------------------------------------------------------------------
BS_ARGS=()
[ -z "$TARGET_DIR" ] || BS_ARGS+=(--target-dir "$TARGET_DIR")
echo "==> x86_64 server (scripts/build-server.sh)"
bash "$REPO/scripts/build-server.sh" "${BS_ARGS[@]+"${BS_ARGS[@]}"}" --out "$BUILD/x86_64"
cp -f "$BUILD/x86_64/ferrum-server" "$NEW/ferrum-server-$VERSION-x86_64"
if [ "$AARCH64" = 1 ]; then
  echo "==> aarch64 server (scripts/build-server.sh)"
  bash "$REPO/scripts/build-server.sh" "${BS_ARGS[@]+"${BS_ARGS[@]}"}" --target aarch64-unknown-linux-musl --out "$BUILD/aarch64"
  cp -f "$BUILD/aarch64/ferrum-server-aarch64" "$NEW/ferrum-server-$VERSION-aarch64"
fi
if [ "$GRAMMARS" = 1 ]; then
  echo "==> grammar libraries (scripts/build-grammars.sh)"
  BG_ARGS=()
  [ -z "$TARGET_DIR" ] || BG_ARGS+=(--target-dir "$TARGET_DIR/grammars")
  bash "$REPO/scripts/build-grammars.sh" "${BG_ARGS[@]+"${BG_ARGS[@]}"}" --target "$ZIP_TARGET" --out "$BUILD/grammars"
  for g in "${GROUPS_[@]}"; do
    [ -f "$BUILD/grammars/ferrum-grammars-$g-$VERSION-$ZIP_TARGET.so" ] || die "build-grammars.sh wrote no file for grammars-$g"
    cp -f "$BUILD/grammars/ferrum-grammars-$g-$VERSION-$ZIP_TARGET.so" "$NEW/"
  done
  # The libraries contain the grammar crates and the Rust standard library: their notices travel with them.
  echo "==> grammar notices (scripts/third-party-notices.sh --grammars)"
  bash "$REPO/scripts/third-party-notices.sh" --grammars --out "$NEW/ferrum-grammars-NOTICES.txt" || die "could not write the grammar notices"
  [ -s "$NEW/ferrum-grammars-NOTICES.txt" ] || die "the grammar notices are empty"
fi
cp -f "$FONT" "$NEW/SymbolsNerdFontMono-Regular.ttf"
# The font's licences travel with it: in this directory and in the offline zip (they are not
# components: the manifest ignores them, and Install from Folder looks only for manifest files).
cp -f "$REPO"/crates/ferrum-gfx/fonts/SymbolsNerdFont-*.txt "$NEW/"
chmod 644 "$NEW"/ferrum-server-* "$NEW/SymbolsNerdFontMono-Regular.ttf" "$NEW"/SymbolsNerdFont-*.txt
[ "$GRAMMARS" = 0 ] || chmod 644 "$NEW"/ferrum-grammars-*.so "$NEW/ferrum-grammars-NOTICES.txt"

# ---- the offline zip, then the manifest (the zip is not a component and holds no hash) --------------
# Reproducible: fixed order, no extra attributes (-X), best compression, no directory entries (-j),
# one timestamp (the commit's, or SOURCE_DATE_EPOCH) in one time zone.
EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$REPO" log -1 --format=%ct 2>/dev/null || echo 0)}"
[[ "$EPOCH" =~ ^[0-9]+$ ]] || EPOCH=0
FILES=()
for f in "$NEW/ferrum-server-$VERSION-x86_64" "$NEW/ferrum-server-$VERSION-aarch64" "$NEW/SymbolsNerdFontMono-Regular.ttf" "$NEW"/ferrum-grammars-*-"$VERSION"-"$ZIP_TARGET".so; do
  [ -f "$f" ] && FILES+=("$f")
done
for f in "$NEW"/SymbolsNerdFont-*.txt; do FILES+=("$f"); done
[ "$GRAMMARS" = 0 ] || FILES+=("$NEW/ferrum-grammars-NOTICES.txt")
# The language servers stay out of the zip: several hundred MB that most people never need all of.
COMPLETE=1
{ [ "$AARCH64" = 1 ] && [ "$LSP" = 1 ]; } || COMPLETE=0
ZIP_SUFFIX=""
[ "$COMPLETE" = 1 ] || ZIP_SUFFIX="-incomplete"
ZIP_FILE="$NEW/ferrum-components-$VERSION-$ZIP_TARGET$ZIP_SUFFIX.zip"
for f in "${FILES[@]}"; do touch -d "@$EPOCH" "$f"; done
if [ "$ZIP" = 1 ]; then
  ( TZ=UTC zip -X -9 -j -q "$ZIP_FILE" "${FILES[@]}" ) || die "zip failed"
fi

bash "$REPO/scripts/components-manifest.sh" "$VERSION" "$NEW" > "$NEW/components.tsv.tmp" || die "could not write the manifest"
mv -f "$NEW/components.tsv.tmp" "$NEW/components.tsv"
[ -s "$NEW/components.tsv" ] || die "the manifest is empty"
# The manifest must hold exactly the ids this release is made of.
GOT_IDS="$(grep -v '^#' "$NEW/components.tsv" | cut -f1 | LC_ALL=C sort | tr '\n' ' ')"
WANT_IDS="$(printf '%s\n' "${EXPECTED_IDS[@]}" | LC_ALL=C sort | tr '\n' ' ')"
[ "$GOT_IDS" = "$WANT_IDS" ] || die "the manifest holds the ids [${GOT_IDS% }] but this release must hold exactly [${WANT_IDS% }]"
: > "$NEW/.ferrum-components"
if [ "$AARCH64" = 0 ]; then
  echo "server-aarch64: not built (--no-aarch64); this directory is a development output, not a release" >> "$NEW/.incomplete"
fi
if [ "$LSP" = 0 ]; then
  echo "language servers: not fetched (--no-language-servers); this directory is a development output, not a release" >> "$NEW/.incomplete"
fi
chmod 755 "$NEW"

# ---- into place ----------------------------------------------------------------------------------------
if [ -e "$OUT" ]; then rm -rf "$OUT"; fi   # empty, or marked as ours (checked above); never outside $OUT
mv "$NEW" "$OUT"
trap 'rm -rf "$BUILD"' EXIT

echo
echo "components written to $OUT:"
ls -l "$OUT"
echo
if [ "$COMPLETE" = 1 ]; then
  print_upload_lists "$OUT" "$NEW_SHARED"
  echo "build the editor with: FERRUM_COMPONENTS_MANIFEST=$OUT/components.tsv"
else
  [ "$AARCH64" = 1 ] || echo "WARNING: --no-aarch64: this is a DEVELOPMENT output (server-aarch64 is missing). Do not upload or release it; see $OUT/.incomplete" >&2
  [ "$LSP" = 1 ] || echo "WARNING: --no-language-servers: this is a DEVELOPMENT output (it has NO language servers: an editor built with it can install none). Do not upload or release it; see $OUT/.incomplete" >&2
fi
[ "$ZIP" = 0 ] || [ "$LSP" = 0 ] || echo "the offline zip holds no language server: each one is installed by itself (from the release, or with Install from File... and its ferrum-lsp-* file)"
echo
echo "server lines:"
grep -E '^server-' "$OUT/components.tsv" || die "no server line in the manifest"
if [ "$LSP" = 1 ]; then
  # The same in every build of a release (Linux, Windows, macOS): they come from scripts/lsp-servers.tsv alone.
  echo
  LSP_LINES="$(grep -E '^lsp-' "$OUT/components.tsv")" || die "no language server line in the manifest"
  LSP_BYTES="$(printf '%s\n' "$LSP_LINES" | awk -F'\t' '{ n += $3 } END { printf "%.0f\n", n }')"
  echo "language server lines: $(printf '%s\n' "$LSP_LINES" | wc -l | tr -d ' ') lines, $LSP_BYTES bytes ($((LSP_BYTES / 1048576)) MB), SHA-256 of the lines $(printf '%s\n' "$LSP_LINES" | sha256sum | cut -d' ' -f1)"
  printf '%s\n' "$LSP_LINES"
fi
