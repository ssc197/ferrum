#!/usr/bin/env bash
# Linux packages for Ferrum, written to <repo>/dist:
#   ferrum-<version>-x86_64.tar.gz   binary + features/ (markers) + components/<id>/<file> + desktop files + icons +
#                                    README + licenses/ (with THIRD-PARTY-NOTICES.txt) + install.sh (per-user,
#                                    ~/.local/lib/ferrum, symlink in ~/.local/bin;
#                                    install.sh --without symbols-font,server,grammars leaves components out)
#   ferrum_<version>_amd64.deb       the binary at /usr/lib/ferrum/ferrum, the markers in /usr/lib/ferrum/features/;
#                                    Recommends ferrum-symbols-font and ferrum-grammars, Suggests ferrum-server
#   ferrum-symbols-font_<version>_all.deb    /usr/lib/ferrum/components/symbols-font/<file> and its licences
#   ferrum-server_<version>_amd64.deb        /usr/lib/ferrum/components/server-x86_64/<file>
#   ferrum-grammars_<version>_amd64.deb      /usr/lib/ferrum/components/grammars-<group>/<file> for web, systems,
#                                    scripting and data (x86_64 only), their notices; Depends on the glibc
#                                    version the libraries need
#                                    (the .debs are built with dpkg-deb: nothing else needed on Ubuntu / Debian)
#   .rpm                             only when `rpmbuild` exists (it is skipped with a note otherwise)
#   AppImage                         never built here: needs `appimagetool`
#
# Usage: scripts/package-linux.sh (--components DIR | --dev-no-components) [--allow-incomplete]
#                                 [--allow-no-license] [--check] [--bin PATH] [--no-build] [--out DIR]
#                                 [--target-dir DIR]
#   --components DIR      DIR holds components.tsv, written by scripts/release-components.sh. It is
#                         the component list compiled into the binary (FERRUM_COMPONENTS_MANIFEST).
#                         The package fails without that file; after the build,
#                         scripts/check-built-manifest.sh runs the binary once and fails unless it
#                         carries exactly that list (every line, hashes included).
#   --dev-no-components   build a DEVELOPMENT package with no component list; prints a warning that
#                         the package has no downloads. One of the two flags is required: a package
#                         without a list is never produced by accident.
#   --allow-incomplete    accept a --components directory marked .incomplete (made with
#                         release-components.sh --no-aarch64 or --no-language-servers): development
#                         packages only
#   --allow-no-license    a release (--components) needs the project's LICENSE file at the repository root and
#                         fails without it ("Add the project's LICENSE file before packaging a release.").
#                         This flag lets a LOCAL TEST RUN (--check) go on without it; it prints a loud warning
#                         and the packages must not be released. Never the default.
#   --check               after writing, verify the packages: dpkg-deb -c of each lists the expected paths (markers
#                         included, no features/collaboration), the tar.gz lists features/ and components/,
#                         install.sh into a temporary PREFIX (--without leaves no font, no grammar library) and
#                         the packaged binary carries the component list; then every packaged grammar group is
#                         loaded by the INSTALLED binary (script mode, fresh isolated profile): a file of the group
#                         is opened, /components/grammars/<id> must become "loaded" and the document get tokens.
#                         Exit non-zero on the first failure. Touches nothing outside temporary directories.
#   --bin PATH            use this ferrum binary instead of building target/release/ferrum
#   --no-build            do not run cargo (the binary must already exist)
#   --out DIR             output directory (default <repo>/dist)
#   --target-dir DIR      cargo target directory (default <repo>/target)
# The server, the symbols font and the grammars are never embedded in the editor: they are components
# (see release-components.sh); the binary is built with --no-default-features --features gpu.
# The language servers Ferrum can install are in no package: Ferrum downloads the one a language needs
# from the release (the list names them, for every platform). Their licence notices
# (ferrum-language-servers-NOTICES.txt of the --components directory) are in the ferrum .deb and the tar.gz.
# THIRD-PARTY-NOTICES.txt (scripts/third-party-notices.sh) is the committed file at the repository root;
# the packages carry it, and the grammar packages the notice beside the libraries.
# With --dev-no-components only the ferrum .deb and the tar.gz (without components/) are written.
# Every package that carries the binary carries features/installed and a marker per feature except
# Collaboration (the ids of crates/ferrum/src/features.rs).
# The version comes from crates/ferrum/Cargo.toml. Nothing is installed and no root is needed
# (the .deb is built with fakeroot when available so the files are owned by root:root inside).
set -euo pipefail
umask 022

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT="$REPO/dist"
TARGET_DIR="$REPO/target"
BIN=""
BUILD=1
COMPONENTS=""
HAVE_COMPONENTS=0
DEV_NO_COMPONENTS=0
ALLOW_INCOMPLETE=0
ALLOW_NO_LICENSE=0
CHECK=0
while [ $# -gt 0 ]; do
  case "$1" in
    --bin) [ $# -ge 2 ] || { echo "--bin needs a path" >&2; exit 2; }; BIN="$2"; BUILD=0; shift 2;;
    --no-build) BUILD=0; shift;;
    --out) [ $# -ge 2 ] || { echo "--out needs a directory" >&2; exit 2; }; OUT="$2"; shift 2;;
    --target-dir) [ $# -ge 2 ] || { echo "--target-dir needs a directory" >&2; exit 2; }; TARGET_DIR="$2"; shift 2;;
    --components)
      { [ $# -ge 2 ] && [ -n "$2" ]; } || { echo "--components needs a non-empty directory" >&2; exit 2; }
      COMPONENTS="$2"; HAVE_COMPONENTS=1; shift 2;;
    --dev-no-components) DEV_NO_COMPONENTS=1; shift;;
    --allow-incomplete) ALLOW_INCOMPLETE=1; shift;;
    --allow-no-license) ALLOW_NO_LICENSE=1; shift;;
    --check) CHECK=1; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) echo "unknown argument: $1" >&2; exit 2;;
  esac
done

VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
[ -n "$VERSION" ] || { echo "no version in crates/ferrum/Cargo.toml" >&2; exit 1; }
ARCH="$(uname -m)"
[ "$ARCH" = x86_64 ] || { echo "package-linux.sh only packages x86_64 (this machine is $ARCH)" >&2; exit 1; }

MANIFEST=""
if [ "$HAVE_COMPONENTS" = 1 ] && [ "$DEV_NO_COMPONENTS" = 1 ]; then
  echo "--components and --dev-no-components exclude each other" >&2; exit 2
fi
if [ "$HAVE_COMPONENTS" = 0 ] && [ "$DEV_NO_COMPONENTS" = 0 ]; then
  echo "no component list: pass --components DIR (from scripts/release-components.sh), or --dev-no-components for a development package that cannot download components" >&2
  exit 2
fi
if [ "$HAVE_COMPONENTS" = 1 ]; then
  if [ -f "$COMPONENTS/.incomplete" ] && [ "$ALLOW_INCOMPLETE" = 0 ]; then
    echo "$COMPONENTS is marked .incomplete ($(tr '\n' ' ' < "$COMPONENTS/.incomplete")): it is a development output, not a release. Rebuild it without --no-aarch64 and --no-language-servers, or pass --allow-incomplete for a development package" >&2
    exit 1
  fi
  MANIFEST="$COMPONENTS/components.tsv"
  [ -s "$MANIFEST" ] || { echo "no component list: $MANIFEST is missing or empty (run scripts/release-components.sh --out $COMPONENTS)" >&2; exit 1; }
  MANIFEST="$(cd "$COMPONENTS" && pwd -P)/components.tsv"
fi

# A release carries the project's licence. The file needs the copyright holder's name and year, which only
# the maintainer can give: until it exists a release is refused (a development package is not).
LICENSE_FILE=""
if [ "$HAVE_COMPONENTS" = 1 ]; then
  if [ -f "$REPO/LICENSE" ]; then
    LICENSE_FILE="$REPO/LICENSE"
    # LICENSE names the two licence texts (MIT OR Apache-2.0): a release carries both.
    for f in LICENSE-MIT LICENSE-APACHE; do
      [ -f "$REPO/$f" ] || { echo "$REPO/$f does not exist: LICENSE names it, a release carries both licence texts." >&2; exit 1; }
    done
  elif [ "$ALLOW_NO_LICENSE" = 1 ]; then
    if [ "$CHECK" = 0 ]; then
      echo "--allow-no-license is for a local test run: it needs --check (the packages are named ...-nolicense and must not be released)" >&2
      exit 2
    fi
    echo "WARNING: --allow-no-license: the repository has no LICENSE file. These packages are for LOCAL TESTING ONLY; do not release them." >&2
  else
    echo "$REPO/LICENSE does not exist. Add the project's LICENSE file before packaging a release. (--allow-no-license lets a local test run go on without it; the result must not be released.)" >&2
    exit 1
  fi
fi

if [ -z "$BIN" ]; then
  if [ "$BUILD" = 1 ]; then
    echo "==> cargo build --release -p ferrum --locked --no-default-features --features gpu"
    (cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" FERRUM_COMPONENTS_MANIFEST="$MANIFEST" cargo build --release -p ferrum --locked --no-default-features --features gpu)
  fi
  BIN="$TARGET_DIR/release/ferrum"
fi
[ -x "$BIN" ] || { echo "no ferrum binary at $BIN" >&2; exit 1; }
# ferrum_dump BIN DIR: run BIN once in script mode with HOME, config, state and components
# directories fresh inside DIR (and no XDG variables), so nothing of the user's is read or written;
# DIR/state.json is the dump. A genuine first start writes the feature defaults into DIR/config.
ferrum_dump() {
  local bin="$1" dir="$2"
  mkdir -p "$dir/home" "$dir/config" "$dir/state" "$dir/components"
  printf 'dump-state %s\n' "$dir/state.json" > "$dir/script.txt"
  env -u XDG_CONFIG_HOME -u XDG_STATE_HOME -u XDG_DATA_HOME -u XDG_DATA_DIRS -u FERRUM_INSTALL_DIR -u FERRUM_TEST_COMPONENTS_MANIFEST \
    HOME="$dir/home" FERRUM_CONFIG_DIR="$dir/config" FERRUM_STATE_DIR="$dir/state" FERRUM_COMPONENTS_DIR="$dir/components" \
    timeout 120 "$bin" --no-render --script "$dir/script.txt" > "$dir/run.log" 2>&1 || { echo "$bin did not run cleanly:" >&2; tail -n 20 "$dir/run.log" >&2; return 1; }
  [ -s "$dir/state.json" ] || { echo "$bin wrote no state dump" >&2; return 1; }
}
# jget FILE /json/pointer: the value as text (a boolean as true / false)
jget() {
  python3 -I -c '
import json, sys
v = json.load(open(sys.argv[1]))
for k in sys.argv[2].strip("/").split("/"):
    v = v[int(k)] if isinstance(v, list) else v[k]
print(json.dumps(v) if not isinstance(v, str) else v)' "$1" "$2"
}
# The ferrum package carries no copy of the Nerd Font licence: a binary with the font inside would
# be a licence breach.
no_bundled_font() {
  local d
  d="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-font-check.XXXXXX")"
  if ! ferrum_dump "$1" "$d"; then rm -rf "$d"; return 1; fi
  local src
  src="$(jget "$d/state.json" /fonts/symbols)" || { rm -rf "$d"; echo "$1: /fonts/symbols cannot be read from its state dump" >&2; return 1; }
  rm -rf "$d"
  # only a binary that looks for the font as a component (or finds none) is acceptable
  case "$src" in
    component|none) ;;
    *)
      echo "$1 reports /fonts/symbols \"$src\" (want \"component\" or \"none\"; \"bundled\" means the font is compiled in): build with --no-default-features --features gpu" >&2
      return 1;;
  esac
}
if [ -n "$MANIFEST" ]; then
  echo "==> checking the component list the binary carries"
  bash "$REPO/scripts/check-built-manifest.sh" "$BIN" "$MANIFEST"
else
  echo "WARNING: --dev-no-components: this binary has no component list, so these packages have no downloads (no symbols font, no server download). Development only; do not release them." >&2
fi
echo "==> checking the binary has no bundled symbols font"
no_bundled_font "$BIN" || exit 1
if [ "$HAVE_COMPONENTS" = 1 ]; then
  echo "==> checking the licences of the components"
  LIC_OUT="$(bash "$REPO/scripts/check-licenses.sh" --components "$COMPONENTS" 2>&1)" || { printf '%s\n' "$LIC_OUT" >&2; echo "scripts/check-licenses.sh --components $COMPONENTS failed (see above)" >&2; exit 1; }
  # ... and THIRD-PARTY-NOTICES.txt, which every package carries, is what scripts/third-party-notices.sh writes today
  LIC_OUT="$(bash "$REPO/scripts/check-licenses.sh" 2>&1)" || { printf '%s\n' "$LIC_OUT" >&2; echo "scripts/check-licenses.sh failed (see above)" >&2; exit 1; }
fi
if [ "$HAVE_COMPONENTS" = 1 ] && [ -f "$COMPONENTS/.incomplete" ]; then
  echo "WARNING: --allow-incomplete: the component list is incomplete; do not release these packages." >&2
fi

FINAL_STAGE=""
trap 'rm -rf "${WORK:-}" "${FINAL_STAGE:-}"' EXIT
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-pkg.XXXXXX")"
FINAL_OUT="$OUT"
mkdir -p "$FINAL_OUT"
# A staging directory an earlier run left (it was killed between creating and removing it): only a
# directory of exactly that name pattern, directly inside the output directory.
find "$FINAL_OUT" -mindepth 1 -maxdepth 1 -type d -name '.ferrum-pkg.??????' -exec rm -rf {} + 2>/dev/null || true
# Everything is written into the work directory and moved to the output directory only when the
# run (and --check) succeeded: a failed run leaves no half set of packages there.
OUT="$WORK/out"
mkdir -p "$OUT"
# A development package is named so it cannot be mistaken for a release.
SUF=""
DEB_VERSION="$VERSION"
[ "$DEV_NO_COMPONENTS" = 1 ] && SUF="-dev"
# and its Version sorts before the release of the same version (dpkg orders ~ first): apt never
# prefers a development deb over a release
[ "$DEV_NO_COMPONENTS" = 1 ] && DEB_VERSION="$VERSION~dev"
# A release-shaped run without the project's LICENSE (--allow-no-license, --check only) is named so it cannot pass for one.
[ "$HAVE_COMPONENTS" = 1 ] && [ -z "$LICENSE_FILE" ] && SUF="-nolicense"

# ---- shared pieces: stripped binary, desktop entry, icons -------------------------------------
STAGE="$WORK/stage"
mkdir -p "$STAGE"
cp "$BIN" "$STAGE/ferrum"
strip --strip-unneeded "$STAGE/ferrum" 2>/dev/null || true
chmod 755 "$STAGE/ferrum"

cat > "$STAGE/ferrum.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Ferrum
GenericName=Code Editor
Comment=A native, lightweight code editor
Exec=ferrum %F
Icon=ferrum
Terminal=false
Categories=Development;TextEditor;IDE;
MimeType=text/plain;text/x-rust;text/x-csrc;text/x-python;application/json;inode/directory;
StartupWMClass=ferrum
Keywords=editor;code;programming;
Actions=agent;

[Desktop Action agent]
Name=Agent Mode
Exec=ferrum --agent
EOF

# Agent Mode: a second launcher for the same binary, same icon and
# window class, so the taskbar groups both kinds of window as Ferrum.
cat > "$STAGE/ferrum-agent.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Ferrum Agent
GenericName=AI Coding Agent
Comment=Ferrum in Agent Mode: a chat-first window for Claude Code and Codex
Exec=ferrum --agent
Icon=ferrum
Terminal=false
Categories=Development;TextEditor;IDE;
StartupWMClass=ferrum
Keywords=agent;chat;claude;codex;ai;
EOF

# The ferrum:// URL handler (collaboration invite links): a hidden entry
# for x-scheme-handler/ferrum. %u is one argument and comes last; Ferrum validates the link
# strictly and only shows the join prompt (nothing joins by itself).
cat > "$STAGE/ferrum-url-handler.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Ferrum - URL Handler
Comment=Open Ferrum collaboration links
Exec=ferrum --open-url %u
Icon=ferrum
Terminal=false
NoDisplay=true
MimeType=x-scheme-handler/ferrum;
StartupWMClass=ferrum
EOF

# Icons: the committed files generated from crates/ferrum/src/brand.rs
# (`cargo run -p ferrum --example gen_icons`): one PNG per hicolor size and the scalable SVG.
ICONS="$STAGE/icons"
for n in 16 24 32 48 64 128 256 512; do
  src="$REPO/assets/brand/png/ferrum-$n.png"
  [ -f "$src" ] || { echo "missing $src (run: cargo run -p ferrum --example gen_icons)" >&2; exit 1; }
  mkdir -p "$ICONS/${n}x${n}"
  cp "$src" "$ICONS/${n}x${n}/ferrum.png"
done
mkdir -p "$ICONS/scalable"
cp "$REPO/assets/brand/ferrum.svg" "$ICONS/scalable/ferrum.svg"

cat > "$STAGE/README.txt" <<EOF
Ferrum $VERSION  (Linux x86_64)

A native, lightweight code editor.

Install for your user (no root):   ./install.sh          (into ~/.local/lib/ferrum, with ~/.local/bin/ferrum linking to it;
                                                         make sure ~/.local/bin is on PATH)
Leave components out:              ./install.sh --without symbols-font,server,grammars   (grammars: the four syntax-
                                                         highlighting libraries; Ferrum offers to download them)
Uninstall:                         ~/.local/share/ferrum/uninstall.sh   (or ./install.sh --uninstall)
Run without installing:            ./ferrum [FOLDER-OR-FILE...]
Agent Mode (chat-first window):    ./ferrum --agent   (the "Ferrum Agent" menu entry after install)

features/ holds the choices of this package (Ferrum reads them at its first start); components/ holds the
optional components (the symbols font, the remote server, the syntax-highlighting grammars for x86_64). Both sit
next to the ferrum binary. licenses/THIRD-PARTY-NOTICES.txt lists the licences of the software inside.
Settings live in ~/.config/ferrum; nothing is removed from there on uninstall.
Full instructions: INSTALL.md (shipped beside this file).
EOF

# ---- feature markers and components -----------------------------------------------------------
# The marker file names are the ids of crates/ferrum/src/features.rs (Feature::id), read from there so
# they cannot drift. Every package that carries the binary carries features/installed and a marker for
# every feature except Collaboration (it is chosen later), as the MSI and the portable zip do.
ID_FN="$(sed -n '/pub fn id(self)/,/^    }/p' "$REPO/crates/ferrum/src/features.rs")"
mapfile -t ALL_FEATURE_IDS < <(printf '%s\n' "$ID_FN" | grep -o '=> "[A-Za-z0-9-]*"' | sed 's/=> "\(.*\)"/\1/')
[ "${#ALL_FEATURE_IDS[@]}" = "$(printf '%s\n' "$ID_FN" | grep -c 'Feature::')" ] || { echo "the feature ids read from crates/ferrum/src/features.rs (${ALL_FEATURE_IDS[*]}) are not all of Feature::id's arms" >&2; exit 1; }
FEATURE_IDS=()
SAW_COLLAB=0
for id in "${ALL_FEATURE_IDS[@]}"; do
  if [ "$id" = collaboration ]; then SAW_COLLAB=1; else FEATURE_IDS+=("$id"); fi
done
{ [ "$SAW_COLLAB" = 1 ] && [ "${#FEATURE_IDS[@]}" -ge 1 ]; } || { echo "could not read the feature ids from crates/ferrum/src/features.rs (Feature::id)" >&2; exit 1; }

# put_markers DIR: DIR/installed and one empty file per feature id but Collaboration.
put_markers() {
  mkdir -p "$1"
  : > "$1/installed"
  for id in "${FEATURE_IDS[@]}"; do : > "$1/$id"; done
}

# put_component ID ROOT: ROOT/<id>/<file> from the --components directory, only when the file is the
# one the manifest (and so the binary) lists: same size and hash.
put_component() {
  local id="$1" root="$2" line file size sha src
  line="$(awk -F'\t' -v id="$id" '$1 == id { print; exit }' "$MANIFEST")"
  [ -n "$line" ] || { echo "the component list has no '$id'" >&2; exit 1; }
  file="$(printf '%s' "$line" | cut -f2)"; size="$(printf '%s' "$line" | cut -f3)"; sha="$(printf '%s' "$line" | cut -f4)"
  src="$COMPONENTS/$file"
  [ -f "$src" ] || { echo "component $id: no $src" >&2; exit 1; }
  { [ "$(wc -c < "$src" | tr -d ' ')" = "$size" ] && [ "$(sha256sum "$src" | cut -d' ' -f1)" = "$sha" ]; } || { echo "component $id: $src is not the file the component list describes (size or hash)" >&2; exit 1; }
  install -D -m 644 "$src" "$root/$id/$file"
}
COMPONENT_IDS=()
GRAMMAR_GROUPS=(web systems scripting data)
GRAMMAR_IDS=()
for g in "${GRAMMAR_GROUPS[@]}"; do GRAMMAR_IDS+=("grammars-$g"); done
[ "$HAVE_COMPONENTS" = 1 ] && COMPONENT_IDS=(symbols-font server-x86_64 "${GRAMMAR_IDS[@]}")
# The notices: THIRD-PARTY-NOTICES.txt is committed and checked current (scripts/check-licenses.sh); the grammar
# libraries' own notice is beside them in the --components directory (release-components.sh writes it).
NOTICES="$REPO/THIRD-PARTY-NOTICES.txt"
[ -s "$NOTICES" ] || { echo "no $NOTICES: run scripts/third-party-notices.sh --out THIRD-PARTY-NOTICES.txt" >&2; exit 1; }
GRAMMAR_NOTICES=""
if [ "$HAVE_COMPONENTS" = 1 ]; then
  GRAMMAR_NOTICES="$COMPONENTS/ferrum-grammars-NOTICES.txt"
  [ -s "$GRAMMAR_NOTICES" ] || { echo "no $GRAMMAR_NOTICES (release-components.sh writes it beside the grammar libraries)" >&2; exit 1; }
fi
# The language servers are downloads, never part of a package; their notices travel with every package
# whose binary can download them (its list has lsp- lines).
LSP_NOTICES=""
if [ "$HAVE_COMPONENTS" = 1 ] && grep -q '^lsp-' "$MANIFEST"; then
  LSP_NOTICES="$COMPONENTS/ferrum-language-servers-NOTICES.txt"
  [ -s "$LSP_NOTICES" ] || { echo "no $LSP_NOTICES (release-components.sh writes it beside the language servers)" >&2; exit 1; }
fi

# ---- tar.gz -----------------------------------------------------------------------------------
TARNAME="ferrum-$VERSION-x86_64"
T="$WORK/$TARNAME"
mkdir -p "$T"
cp "$STAGE/ferrum" "$STAGE/ferrum.desktop" "$STAGE/ferrum-agent.desktop" "$STAGE/ferrum-url-handler.desktop" "$STAGE/README.txt" "$T/"
cp -r "$ICONS" "$T/icons"
cp "$REPO/packaging/guides/INSTALL.md" "$T/INSTALL.md"
put_markers "$T/features"
for id in "${COMPONENT_IDS[@]+"${COMPONENT_IDS[@]}"}"; do put_component "$id" "$T/components"; done
# The licences of the fonts compiled into the binary travel with it: OFL-1.1 (Inter,
# JetBrains Mono); the Symbols Nerd Font's licences with its attribution NOTICE travel with the
# archive because the archive carries the font as a component.
mkdir -p "$T/licenses"
cp "$REPO"/crates/ferrum-gfx/fonts/OFL-*.txt "$REPO"/crates/ferrum-gfx/fonts/SymbolsNerdFont-*.txt "$T/licenses/"
cp "$NOTICES" "$T/licenses/THIRD-PARTY-NOTICES.txt"
[ -z "$GRAMMAR_NOTICES" ] || cp "$GRAMMAR_NOTICES" "$T/licenses/ferrum-grammars-NOTICES.txt"
[ -z "$LSP_NOTICES" ] || cp "$LSP_NOTICES" "$T/licenses/ferrum-language-servers-NOTICES.txt"
[ -z "$LICENSE_FILE" ] || cp "$LICENSE_FILE" "$REPO/LICENSE-MIT" "$REPO/LICENSE-APACHE" "$T/licenses/"
chmod 644 "$T"/licenses/*
cat > "$T/install.sh" <<'EOF'
#!/bin/sh
# Per-user install of Ferrum (no root). Usage: ./install.sh [--without LIST] | --uninstall
#   Ferrum goes to PREFIX/lib/ferrum (the binary, features/, components/ and licenses/ together:
#   Ferrum reads them next to itself) and PREFIX/bin/ferrum is a symlink to it. PREFIX defaults
#   to ~/.local.
#   --without LIST   leave components out; LIST is comma separated: symbols-font, server, grammars
#                    (grammars: all four syntax-highlighting libraries; grammars-web, grammars-systems,
#                    grammars-scripting and grammars-data name one group). Only what this installer puts
#                    in PREFIX/lib/ferrum is affected: the components Ferrum downloaded (PREFIX/share/ferrum)
#                    are never touched.
#   --uninstall      remove what this installer put in PREFIX (the symlink layout and an older
#                    plain-file one); components Ferrum downloaded and settings stay
# FERRUM_NO_DESKTOP_REGISTER=1 skips the desktop-database and icon-cache calls.
set -eu
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)"
PREFIX="${PREFIX:-${HOME:?HOME is not set}/.local}"
# an absolute PREFIX: a relative one would make the symlink and the menu entries point nowhere
case "$PREFIX" in
  /*) ;;
  *) PREFIX="$(pwd -P)/$PREFIX";;
esac
# /x/ and /x are the same prefix (and so are /x//y and /x/y): the ownership test below compares paths.
while :; do
  case "$PREFIX" in
    *//*) PREFIX="$(printf '%s\n' "$PREFIX" | sed 's|//*|/|g')";;
    ?*/) PREFIX="${PREFIX%/}";;
    *) break;;
  esac
done
# The generated files (menu entries, uninstall.sh) cannot carry these characters.
case "$PREFIX" in
  *'"'*|*'$'*|*'`'*|*'|'*|*'&'*|*'\'*|*'%'*|*'
'*)
    echo "PREFIX contains a character the generated files cannot carry (newline, \" \$ \` | & \\ %): choose another PREFIX" >&2
    exit 2;;
esac
BIN="$PREFIX/bin"
LIB="$PREFIX/lib/ferrum"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor"
SHARE="$PREFIX/share/ferrum"

UNINSTALL=0
WITHOUT=""
WITHOUT_GIVEN=0
while [ $# -gt 0 ]; do
  case "$1" in
    --uninstall) UNINSTALL=1; shift;;
    --without)
      [ $# -ge 2 ] || { echo "--without needs a list: symbols-font, server, grammars" >&2; exit 2; }
      WITHOUT="$WITHOUT,$2"; WITHOUT_GIVEN=1; shift 2;;
    --without=*) WITHOUT="$WITHOUT,${1#--without=}"; WITHOUT_GIVEN=1; shift;;
    -h|--help) sed -n '2,/^set -eu/{/^set -eu/!p;}' "$0" | sed 's/^# \{0,1\}//'; exit 0;;
    *) echo "unknown argument: $1 (see --help)" >&2; exit 2;;
  esac
done

# The component ids to leave out (server is the x86_64 server).
SKIP=","
NAMED=0
set -f
OLDIFS="$IFS"; IFS=","
for w in $WITHOUT; do
  case "$w" in
    "") ;;
    symbols-font) SKIP="${SKIP}symbols-font,"; NAMED=1;;
    server|server-x86_64) SKIP="${SKIP}server-x86_64,"; NAMED=1;;
    grammars) SKIP="${SKIP}grammars-web,grammars-systems,grammars-scripting,grammars-data,"; NAMED=1;;
    grammars-web|grammars-systems|grammars-scripting|grammars-data) SKIP="${SKIP}${w},"; NAMED=1;;
    *) IFS="$OLDIFS"; echo "--without: unknown component '$w' (symbols-font, server, grammars)" >&2; exit 2;;
  esac
done
IFS="$OLDIFS"
set +f
if [ "$WITHOUT_GIVEN" = 1 ] && [ "$NAMED" = 0 ]; then
  echo "--without needs at least one component: symbols-font, server, grammars" >&2
  exit 2
fi

register() {
  [ "${FERRUM_NO_DESKTOP_REGISTER:-}" = 1 ] && return 0
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS" 2>/dev/null || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICONS" 2>/dev/null || true
}

# Whether PREFIX/bin/ferrum is ours: a symlink to the binary in LIB, or (an older install) a plain
# file next to the uninstall.sh that install wrote.
bin_is_ours() {
  if [ -L "$BIN/ferrum" ]; then
    [ "$(readlink "$BIN/ferrum" | sed 's|//*|/|g')" = "$(printf '%s\n' "$LIB/ferrum" | sed 's|//*|/|g')" ]
  elif [ -f "$BIN/ferrum" ]; then
    # an older install: its uninstall.sh is there and the current layout's LIB is not
    [ -f "$SHARE/uninstall.sh" ] && [ ! -e "$LIB" ]
  else
    return 1
  fi
}

if [ "$UNINSTALL" = 1 ]; then
  # Only a prefix this installer wrote: its uninstall.sh, or bin/ferrum as its link. A .deb install
  # (or anything else) in the same prefix is never touched.
  if [ ! -f "$SHARE/uninstall.sh" ] && ! bin_is_ours; then
    echo "nothing installed by this installer in $PREFIX (no $SHARE/uninstall.sh, and $BIN/ferrum is not its link to $LIB/ferrum): nothing was removed" >&2
    exit 1
  fi
  if bin_is_ours; then rm -f "$BIN/ferrum"; fi
  rm -f "$APPS/ferrum.desktop" "$APPS/ferrum-agent.desktop" "$APPS/ferrum-url-handler.desktop"
  rm -rf "$LIB"
  for d in "$HERE"/icons/*; do
    [ -d "$d" ] && rm -f "$ICONS/$(basename "$d")/apps/ferrum.png" "$ICONS/$(basename "$d")/apps/ferrum.svg"
  done
  # only what this installer wrote: PREFIX/share/ferrum is also where Ferrum keeps downloaded components
  rm -f "$SHARE/uninstall.sh"
  rmdir "$SHARE" 2>/dev/null || true
  register
  echo "Ferrum removed from $PREFIX (settings in ~/.config/ferrum and downloaded components were left alone)."
  exit 0
fi

if [ -e "$BIN/ferrum" ] || [ -L "$BIN/ferrum" ]; then
  if ! bin_is_ours; then
    echo "$BIN/ferrum exists and was not put there by this installer (not a link to $LIB/ferrum): move it away or choose another PREFIX" >&2
    exit 1
  fi
fi

mkdir -p "$BIN" "$APPS" "$SHARE" "$LIB"
# A fresh copy of what this archive carries: features/, components/ and licenses/ of an earlier
# install go, so a component left out now is not left behind.
rm -rf "$LIB/features" "$LIB/components" "$LIB/licenses"
install -m 755 "$HERE/ferrum" "$LIB/ferrum"
if [ -d "$HERE/features" ]; then
  mkdir -p "$LIB/features"
  for f in "$HERE"/features/*; do
    [ -f "$f" ] && install -m 644 "$f" "$LIB/features/$(basename "$f")"
  done
fi
if [ -d "$HERE/licenses" ]; then
  mkdir -p "$LIB/licenses"
  for f in "$HERE"/licenses/*; do
    [ -f "$f" ] && install -m 644 "$f" "$LIB/licenses/$(basename "$f")"
  done
fi
if [ -d "$HERE/components" ]; then
  for d in "$HERE"/components/*; do
    [ -d "$d" ] || continue
    id="$(basename "$d")"
    case "$SKIP" in *",$id,"*) continue;; esac
    mkdir -p "$LIB/components/$id"
    for f in "$d"/*; do
      [ -f "$f" ] && install -m 644 "$f" "$LIB/components/$id/$(basename "$f")"
    done
  done
fi
# PREFIX/bin/ferrum -> the binary in the install directory; Ferrum finds features/ and components/
# from where the link leads. (An older install left a plain file here: replaced.)
rm -f "$BIN/ferrum"
ln -s "$LIB/ferrum" "$BIN/ferrum"
for d in "$HERE"/icons/*; do
  [ -d "$d" ] || continue
  mkdir -p "$ICONS/$(basename "$d")/apps"
  for f in "$d"/ferrum.png "$d"/ferrum.svg; do
    [ -f "$f" ] && install -m 644 "$f" "$ICONS/$(basename "$d")/apps/$(basename "$f")"
  done
done
# The Exec line names the installed binary by absolute path (quoted, as the desktop-entry
# specification requires for a path with spaces), so the menu entry works even when
# ~/.local/bin is not on PATH.
# (every Exec line of an entry: the main one and the "Agent Mode" action)
for f in ferrum.desktop ferrum-agent.desktop ferrum-url-handler.desktop; do
  sed "s|^Exec=ferrum|Exec=\"$BIN/ferrum\"|" "$HERE/$f" > "$APPS/$f"
  chmod 644 "$APPS/$f"
done
# ferrum:// links (collaboration invites) open Ferrum's join prompt: the url-handler entry's
# MimeType registers it (update-desktop-database below); no other application's choice is changed.
# a small uninstaller that needs no unpacked archive; it removes only what this installer wrote
cat > "$SHARE/uninstall.sh" <<UN
#!/bin/sh
if [ -L "$BIN/ferrum" ]; then
  if [ "\$(readlink "$BIN/ferrum")" = "$LIB/ferrum" ]; then rm -f "$BIN/ferrum"; fi
fi
rm -f "$APPS/ferrum.desktop" "$APPS/ferrum-agent.desktop" "$APPS/ferrum-url-handler.desktop"
rm -rf "$LIB"
for s in 16x16 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do rm -f "$ICONS/\$s/apps/ferrum.png"; done
rm -f "$ICONS/scalable/apps/ferrum.svg"
rm -f "$SHARE/uninstall.sh"
rmdir "$SHARE" 2>/dev/null || true
echo "Ferrum removed from $PREFIX (settings in ~/.config/ferrum and downloaded components were left alone)."
UN
chmod 755 "$SHARE/uninstall.sh"
register
echo "Ferrum installed: $BIN/ferrum -> $LIB/ferrum"
case ":$PATH:" in
  *":$BIN:"*) ;;
  *) echo "Note: $BIN is not on your PATH. Add it (for example in ~/.profile) to run 'ferrum' from a terminal." ;;
esac
EOF
chmod 755 "$T/install.sh"
sh -n "$T/install.sh" || { echo "install.sh has a syntax error" >&2; exit 1; }
TAR="$OUT/$TARNAME$SUF.tar.gz"
tar --owner=0 --group=0 --numeric-owner --sort=name -C "$WORK" -czf "$TAR" "$TARNAME"
echo "tar.gz: $FINAL_OUT/$(basename "$TAR")"

# ---- .deb packages ----------------------------------------------------------------------------
# ferrum               the binary at /usr/lib/ferrum/ferrum, /usr/bin/ferrum -> it, the markers in
#                      /usr/lib/ferrum/features/; Recommends ferrum-symbols-font and ferrum-grammars, Suggests ferrum-server
# ferrum-symbols-font  /usr/lib/ferrum/components/symbols-font/<file> and its licences
# ferrum-server        /usr/lib/ferrum/components/server-x86_64/<file>
# ferrum-grammars      /usr/lib/ferrum/components/grammars-<group>/<file> (four), x86_64 only (the libraries are
#                      built for x86_64 only), Depends: libc6 (>= the newest GLIBC_x.y the four libraries use)
# Components exist only with --components (the split packages need the list that names their files).
# Depends: the shared libraries the binary is linked against (objdump NEEDED) -> glibc and libgcc.
# glibc floor: the newest GLIBC_x.y symbol version the binary references (so it follows the
# machine that built it: build on the oldest distribution you want to support).
# The window-system libraries are loaded at run time (dlopen, so they are not in NEEDED). The ones
# no start can do without are Depends: xkbcommon, xkbcommon-x11 (winit PANICS on an X11 start without
# it: Ferrum now stops with a clear line, but the package must not allow it) and, as an honest
# alternative group, Wayland or X11 (`libwayland-client0 | libx11-6`). The rest are Recommends:
# the other X11 libraries (XCB bridge, Xcursor, Xi), Wayland EGL and EGL.
NEEDED="$(objdump -p "$BIN" | awk '/NEEDED/ {print $2}')"
GLIBC="$(objdump -T "$BIN" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -1)"
DEPENDS="libc6 (>= ${GLIBC:-2.31})"
echo "$NEEDED" | grep -q '^libgcc_s' && DEPENDS="$DEPENDS, libgcc-s1"
DEPENDS="$DEPENDS, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0 | libx11-6"
echo "$NEEDED" | grep -v -E '^(libc|libm|libgcc_s|libdl|libpthread|librt|ld-linux)' | grep -q . && \
  echo "warning: the binary needs more libraries than the .deb declares: $(echo "$NEEDED" | tr '\n' ' ')" >&2

# pack_deb DIR FILE: DEBIAN/control is already in DIR; directories 755; owned by root inside.
pack_deb() {
  find "$1" -type d -exec chmod 755 {} +
  rm -f "$2"
  if command -v fakeroot >/dev/null 2>&1; then
    fakeroot dpkg-deb --build -Zxz "$1" "$2" >/dev/null
  else
    dpkg-deb --root-owner-group --build -Zxz "$1" "$2" >/dev/null
  fi
}

D="$WORK/deb"
mkdir -p "$D/DEBIAN" "$D/usr/lib/ferrum" "$D/usr/bin" "$D/usr/share/applications" "$D/usr/share/doc/ferrum"
install -m 755 "$STAGE/ferrum" "$D/usr/lib/ferrum/ferrum"
ln -s ../lib/ferrum/ferrum "$D/usr/bin/ferrum"
put_markers "$D/usr/lib/ferrum/features"
install -m 644 "$STAGE/ferrum.desktop" "$D/usr/share/applications/ferrum.desktop"
install -m 644 "$STAGE/ferrum-agent.desktop" "$D/usr/share/applications/ferrum-agent.desktop"
install -m 644 "$STAGE/ferrum-url-handler.desktop" "$D/usr/share/applications/ferrum-url-handler.desktop"
for s in "$ICONS"/*; do
  mkdir -p "$D/usr/share/icons/hicolor/$(basename "$s")/apps"
  for f in "$s"/ferrum.png "$s"/ferrum.svg; do
    [ -f "$f" ] && install -m 644 "$f" "$D/usr/share/icons/hicolor/$(basename "$s")/apps/$(basename "$f")"
  done
done
install -m 644 "$STAGE/README.txt" "$D/usr/share/doc/ferrum/README"
install -m 644 "$NOTICES" "$D/usr/share/doc/ferrum/THIRD-PARTY-NOTICES.txt"
[ -z "$LICENSE_FILE" ] || install -m 644 "$LICENSE_FILE" "$REPO/LICENSE-MIT" "$REPO/LICENSE-APACHE" "$D/usr/share/doc/ferrum/"
install -m 644 "$REPO/packaging/guides/INSTALL.md" "$D/usr/share/doc/ferrum/INSTALL.md"
install -m 644 "$REPO"/crates/ferrum-gfx/fonts/OFL-*.txt "$D/usr/share/doc/ferrum/"
# Ferrum can download the symbols font into an install that has only this package: its licences travel with it.
install -m 644 "$REPO"/crates/ferrum-gfx/fonts/SymbolsNerdFont-*.txt "$D/usr/share/doc/ferrum/"
# ... and the language servers it offers to install: their notices travel with it too.
[ -z "$LSP_NOTICES" ] || install -m 644 "$LSP_NOTICES" "$D/usr/share/doc/ferrum/ferrum-language-servers-NOTICES.txt"
cat > "$D/usr/share/doc/ferrum/copyright" <<EOF
Ferrum $VERSION. MIT OR Apache-2.0 (see the source repository).

Bundled fonts (compiled into the binary), SIL Open Font License 1.1:
  Inter (InterVariable.ttf), Copyright (c) 2016 The Inter Project Authors
    licence: /usr/share/doc/ferrum/OFL-Inter.txt
  JetBrains Mono (Regular, Italic, Bold, Bold Italic), Copyright 2020 The JetBrains Mono
    Project Authors; licence: /usr/share/doc/ferrum/OFL-JetBrainsMono.txt

The Symbols Nerd Font (the terminal's symbol fallback) is not part of this package: it is the
ferrum-symbols-font package, or a download from inside Ferrum. Its licences are here too, because
Ferrum can download the font into an install that has only this package:
  /usr/share/doc/ferrum/SymbolsNerdFont-LICENSE.txt (MIT, Nerd Fonts), SymbolsNerdFont-NOTICE.txt
  (every icon set and its licence), SymbolsNerdFont-OFL-1.1.txt, SymbolsNerdFont-Apache-2.0.txt
  and SymbolsNerdFont-CC-BY-4.0.txt.

The licences of the third-party software inside this package (Rust crates and the Rust standard
library): /usr/share/doc/ferrum/THIRD-PARTY-NOTICES.txt
EOF
[ -z "$LSP_NOTICES" ] || cat >> "$D/usr/share/doc/ferrum/copyright" <<EOF

The language servers Ferrum offers to install are not part of this package: each is a download from
inside Ferrum, the program its project published. Their licences:
  /usr/share/doc/ferrum/ferrum-language-servers-NOTICES.txt
EOF
RECOMMENDS="libx11-6, libx11-xcb1, libxcursor1, libxi6, libwayland-client0, libwayland-egl1, libegl1"
[ "$HAVE_COMPONENTS" = 1 ] && RECOMMENDS="ferrum-symbols-font, ferrum-grammars, $RECOMMENDS"
SUGGESTS_LINE=""
[ "$HAVE_COMPONENTS" = 1 ] && SUGGESTS_LINE="Suggests: ferrum-server"
SIZE_KB="$(du -sk "$D" | cut -f1)"
{
  cat <<EOF
Package: ferrum
Version: $DEB_VERSION
Section: editors
Priority: optional
Architecture: amd64
Depends: $DEPENDS
Recommends: $RECOMMENDS
EOF
  [ -n "$SUGGESTS_LINE" ] && echo "$SUGGESTS_LINE"
  cat <<EOF
Installed-Size: $SIZE_KB
Maintainer: Ferrum contributors <noreply@invalid>
Description: Native, lightweight code editor
 Ferrum is a native code editor with VS Code's layout and keybindings, built for
 low idle CPU and energy use. Settings are in ~/.config/ferrum. The symbols font, the
 syntax-highlighting grammars and the remote server are separate packages
 (ferrum-symbols-font, ferrum-grammars, ferrum-server).
EOF
} > "$D/DEBIAN/control"
cat > "$D/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
EOF
cat > "$D/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
case "$1" in
  remove|purge)
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
    ;;
esac
exit 0
EOF
chmod 755 "$D/DEBIAN/postinst" "$D/DEBIAN/postrm"
DEB="$OUT/ferrum_${VERSION}_amd64$SUF.deb"
pack_deb "$D" "$DEB"
echo "deb: $FINAL_OUT/$(basename "$DEB")  (Depends: $DEPENDS)"
DEBS=("$DEB")

if [ "$HAVE_COMPONENTS" = 1 ]; then
  # ferrum-symbols-font: the font under the install directory, its licences and attribution
  FD="$WORK/deb-font"
  mkdir -p "$FD/DEBIAN" "$FD/usr/share/doc/ferrum-symbols-font"
  put_component symbols-font "$FD/usr/lib/ferrum/components"
  install -m 644 "$REPO"/crates/ferrum-gfx/fonts/SymbolsNerdFont-*.txt "$FD/usr/share/doc/ferrum-symbols-font/"
  cat > "$FD/usr/share/doc/ferrum-symbols-font/copyright" <<EOF
Symbols Nerd Font Mono (SymbolsNerdFontMono-Regular.ttf), Nerd Fonts v3.5.1,
  Copyright (c) 2014 Ryan L McIntyre; MIT: /usr/share/doc/ferrum-symbols-font/SymbolsNerdFont-LICENSE.txt
Its icon sets keep their own licences: MIT, Apache-2.0, CC BY 4.0 (Codicons, Font
Awesome), SIL OFL 1.1 and the Unlicense. Every set and its authors are credited in
  /usr/share/doc/ferrum-symbols-font/SymbolsNerdFont-NOTICE.txt
with the licence texts SymbolsNerdFont-Apache-2.0.txt, SymbolsNerdFont-CC-BY-4.0.txt
and SymbolsNerdFont-OFL-1.1.txt in the same directory.
EOF
  chmod 644 "$FD/usr/share/doc/ferrum-symbols-font/copyright"
  cat > "$FD/DEBIAN/control" <<EOF
Package: ferrum-symbols-font
Version: $VERSION
Section: fonts
Priority: optional
Architecture: all
Depends: ferrum (= $VERSION)
Installed-Size: $(du -sk "$FD" | cut -f1)
Maintainer: Ferrum contributors <noreply@invalid>
Description: Nerd Font symbols for the Ferrum editor
 The icon font Ferrum's terminal and file icons use as a symbol fallback. Without it
 Ferrum still runs; those icons are missing until the font is installed or downloaded.
EOF
  FONT_DEB="$OUT/ferrum-symbols-font_${VERSION}_all$SUF.deb"
  pack_deb "$FD" "$FONT_DEB"
  echo "deb: $FINAL_OUT/$(basename "$FONT_DEB")"
  DEBS+=("$FONT_DEB")

  # ferrum-server: the static remote server for x86_64 hosts
  SD="$WORK/deb-server"
  mkdir -p "$SD/DEBIAN" "$SD/usr/share/doc/ferrum-server"
  put_component server-x86_64 "$SD/usr/lib/ferrum/components"
  cat > "$SD/usr/share/doc/ferrum-server/copyright" <<EOF
ferrum-server $VERSION. MIT OR Apache-2.0 (see the source repository).
The licences of the third-party software inside it: /usr/share/doc/ferrum-server/THIRD-PARTY-NOTICES.txt
EOF
  chmod 644 "$SD/usr/share/doc/ferrum-server/copyright"
  install -m 644 "$NOTICES" "$SD/usr/share/doc/ferrum-server/THIRD-PARTY-NOTICES.txt"
  cat > "$SD/DEBIAN/control" <<EOF
Package: ferrum-server
Version: $VERSION
Section: editors
Priority: optional
Architecture: amd64
Depends: ferrum (= $VERSION)
Installed-Size: $(du -sk "$SD" | cut -f1)
Maintainer: Ferrum contributors <noreply@invalid>
Description: Remote server for the Ferrum editor
 The static ferrum-server Ferrum starts on remote machines, WSL distributions and in
 containers. Ferrum otherwise downloads it the first time it is needed.
EOF
  SERVER_DEB="$OUT/ferrum-server_${VERSION}_amd64$SUF.deb"
  pack_deb "$SD" "$SERVER_DEB"
  echo "deb: $FINAL_OUT/$(basename "$SERVER_DEB")"
  DEBS+=("$SERVER_DEB")

  # ferrum-grammars: the four syntax-highlighting libraries (x86_64 only). They need glibc >= the newest
  # GLIBC_x.y symbol version any of them references (as built on this machine), and libgcc_s.
  GD="$WORK/deb-grammars"
  mkdir -p "$GD/DEBIAN" "$GD/usr/share/doc/ferrum-grammars"
  for gid in "${GRAMMAR_IDS[@]}"; do put_component "$gid" "$GD/usr/lib/ferrum/components"; done
  GRAMMAR_GLIBC=""
  for so in "$GD"/usr/lib/ferrum/components/grammars-*/*.so; do
    gl="$(objdump -T "$so" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -1)"
    GRAMMAR_GLIBC="$(printf '%s\n%s\n' "$GRAMMAR_GLIBC" "$gl" | sort -Vu | tail -1)"
    if objdump -p "$so" | awk '$1 == "NEEDED" {print $2}' | grep -v -E '^(libc\.so|libm\.so|libgcc_s\.so|libdl\.so|libpthread\.so|ld-linux)' | grep -q .; then
      echo "$so needs a library the ferrum-grammars package does not declare" >&2; exit 1
    fi
  done
  [ -n "$GRAMMAR_GLIBC" ] || { echo "could not read the glibc version the grammar libraries need" >&2; exit 1; }
  install -m 644 "$GRAMMAR_NOTICES" "$GD/usr/share/doc/ferrum-grammars/ferrum-grammars-NOTICES.txt"
  cat > "$GD/usr/share/doc/ferrum-grammars/copyright" <<EOF
ferrum-grammars $VERSION: the tree-sitter grammars of Ferrum's syntax highlighting, as four
libraries (web, systems, scripting, data), x86_64 only. Ferrum is MIT OR Apache-2.0 licensed (see the source
repository); the grammars are MIT licensed crates. The licences of everything inside the
libraries (the grammar crates and the Rust standard library):
  /usr/share/doc/ferrum-grammars/ferrum-grammars-NOTICES.txt
EOF
  chmod 644 "$GD/usr/share/doc/ferrum-grammars/copyright"
  cat > "$GD/DEBIAN/control" <<EOF
Package: ferrum-grammars
Version: $VERSION
Section: editors
Priority: optional
Architecture: amd64
Depends: ferrum (= $VERSION), libc6 (>= $GRAMMAR_GLIBC), libgcc-s1
Installed-Size: $(du -sk "$GD" | cut -f1)
Maintainer: Ferrum contributors <noreply@invalid>
Description: Syntax-highlighting grammars for the Ferrum editor
 The tree-sitter grammars Ferrum uses to highlight code (web, systems, scripting and
 data languages) as four libraries. Without them Ferrum shows plain text and offers
 to download them. Available for x86_64 only.
EOF
  GRAMMARS_DEB="$OUT/ferrum-grammars_${VERSION}_amd64$SUF.deb"
  pack_deb "$GD" "$GRAMMARS_DEB"
  echo "deb: $FINAL_OUT/$(basename "$GRAMMARS_DEB")  (Depends: libc6 (>= $GRAMMAR_GLIBC))"
  DEBS+=("$GRAMMARS_DEB")
fi

# ---- .rpm / AppImage --------------------------------------------------------------------------
if command -v rpmbuild >/dev/null 2>&1; then
  echo "rpmbuild found, but no .spec is maintained yet: .rpm not built"
else
  echo "rpm: skipped (rpmbuild not installed)"
fi
echo "AppImage: not built (needs appimagetool)"

# ---- --check ----------------------------------------------------------------------------------
# Looks at what was just written; installs nothing outside a temporary directory (PREFIX and HOME
# there, the desktop registration off, no XDG variables).
if [ "$CHECK" = 1 ]; then
  echo "==> --check"
  fail() { echo "CHECK FAILED: $*" >&2; exit 1; }
  CK="$WORK/check"
  mkdir -p "$CK"
  # a run without the project's LICENSE is named so it cannot pass for a release
  if [ "$HAVE_COMPONENTS" = 1 ] && [ -z "$LICENSE_FILE" ]; then
    for pkg in "$TAR" "${DEBS[@]}"; do
      case "$(basename "$pkg")" in *-nolicense.tar.gz|*-nolicense.deb) ;; *) fail "$(basename "$pkg") has no -nolicense suffix although there is no LICENSE";; esac
    done
  fi

  # deb_paths FILE: the paths the package holds, one per line, without "./" and a trailing "/".
  deb_paths() { dpkg-deb -c "$1" | awk '{ $1 = $2 = $3 = $4 = $5 = ""; sub(/^ +/, ""); sub(/ -> .*/, ""); print }' | sed -e 's|^\./||' -e 's|/$||'; }
  has() { printf '%s\n' "$1" | grep -qxF -- "$2"; }
  want() { has "$1" "$2" || fail "$3 lacks $2"; }
  unwanted() { if has "$1" "$2"; then fail "$3 holds $2"; fi; }

  # owners and modes: root/root inside, nothing group- or other-writable (symlinks excepted)
  modes_ok() { # LISTING (dpkg-deb -c or tar -tv lines)
    printf '%s\n' "$1" | awk '$1 !~ /^l/ && ($2 !~ /^(root\/root|0\/0)$/ || substr($1, 6, 1) == "w" || substr($1, 9, 1) == "w") { bad = 1; print "  " $0 } END { exit bad }'
  }
  for pkg in "${DEBS[@]}"; do
    modes_ok "$(dpkg-deb -c "$pkg")" || fail "$(basename "$pkg") holds a file not owned by root/root or writable by group or others"
  done
  modes_ok "$(tar -tvzf "$TAR")" || fail "the tar.gz holds a file not owned by root or writable by group or others"

  P="$(deb_paths "$DEB")"
  [ "$(dpkg-deb -f "$DEB" Version)" = "$DEB_VERSION" ] || fail "ferrum.deb has Version $(dpkg-deb -f "$DEB" Version), not $DEB_VERSION"
  want "$P" usr/lib/ferrum/ferrum "ferrum.deb"
  want "$P" usr/bin/ferrum "ferrum.deb"
  want "$P" usr/lib/ferrum/features/installed "ferrum.deb"
  for id in "${FEATURE_IDS[@]}"; do want "$P" "usr/lib/ferrum/features/$id" "ferrum.deb"; done
  unwanted "$P" usr/lib/ferrum/features/collaboration "ferrum.deb"
  want "$P" usr/share/doc/ferrum/THIRD-PARTY-NOTICES.txt "ferrum.deb"
  # no language server is in a package; their notices are, when the binary can download them
  [ -z "$LSP_NOTICES" ] || want "$P" usr/share/doc/ferrum/ferrum-language-servers-NOTICES.txt "ferrum.deb"
  if printf '%s\n' "$P" | grep -q 'ferrum-lsp-'; then fail "ferrum.deb holds a language server"; fi
  # Ferrum can download the symbols font into an install that has only this package: its licences are here too
  for f in LICENSE NOTICE OFL-1.1 Apache-2.0 CC-BY-4.0; do want "$P" "usr/share/doc/ferrum/SymbolsNerdFont-$f.txt" "ferrum.deb"; done
  # the libraries a start cannot do without are Depends, not Recommends
  for lib in libxkbcommon0 libxkbcommon-x11-0 'libwayland-client0 | libx11-6'; do
    dpkg-deb -f "$DEB" Depends | grep -qF "$lib" || fail "ferrum.deb does not Depend on $lib"
  done
  ! dpkg-deb -f "$DEB" Recommends | grep -q 'libxkbcommon' || fail "ferrum.deb Recommends libxkbcommon (it is a Depends)"
  [ "$(printf '%s\n' "$P" | grep -c '^usr/lib/ferrum/features/')" = "$(( ${#FEATURE_IDS[@]} + 1 ))" ] || fail "ferrum.deb holds other files under features/ than installed and ${FEATURE_IDS[*]}"
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    dpkg-deb -f "$DEB" Recommends | grep -q 'ferrum-symbols-font' || fail "ferrum.deb does not Recommend ferrum-symbols-font"
    dpkg-deb -f "$DEB" Recommends | grep -q 'ferrum-grammars' || fail "ferrum.deb does not Recommend ferrum-grammars"
    dpkg-deb -f "$DEB" Suggests | grep -q 'ferrum-server' || fail "ferrum.deb does not Suggest ferrum-server"
    unwanted "$P" usr/lib/ferrum/components "ferrum.deb"
    FONT_FILE="$(awk -F'\t' '$1 == "symbols-font" { print $2; exit }' "$MANIFEST")"
    SERVER_FILE="$(awk -F'\t' '$1 == "server-x86_64" { print $2; exit }' "$MANIFEST")"
    FP="$(deb_paths "$FONT_DEB")"
    want "$FP" "usr/lib/ferrum/components/symbols-font/$FONT_FILE" "ferrum-symbols-font.deb"
    want "$FP" usr/share/doc/ferrum-symbols-font/SymbolsNerdFont-NOTICE.txt "ferrum-symbols-font.deb"
    want "$FP" usr/share/doc/ferrum-symbols-font/SymbolsNerdFont-LICENSE.txt "ferrum-symbols-font.deb"
    unwanted "$FP" usr/lib/ferrum/ferrum "ferrum-symbols-font.deb"
    SP="$(deb_paths "$SERVER_DEB")"
    want "$SP" "usr/lib/ferrum/components/server-x86_64/$SERVER_FILE" "ferrum-server.deb"
    want "$SP" usr/share/doc/ferrum-server/THIRD-PARTY-NOTICES.txt "ferrum-server.deb"
    unwanted "$SP" usr/lib/ferrum/ferrum "ferrum-server.deb"
    # the grammars package: four libraries, their notice, x86_64 only, a glibc floor
    GP="$(deb_paths "$GRAMMARS_DEB")"
    for g in "${GRAMMAR_GROUPS[@]}"; do
      gfile="$(awk -F'\t' -v id="grammars-$g" '$1 == id { print $2; exit }' "$MANIFEST")"
      want "$GP" "usr/lib/ferrum/components/grammars-$g/$gfile" "ferrum-grammars.deb"
    done
    [ "$(printf '%s\n' "$GP" | grep -c '^usr/lib/ferrum/components/grammars-[a-z]*/.')" = 4 ] || fail "ferrum-grammars.deb does not hold exactly four libraries"
    want "$GP" usr/share/doc/ferrum-grammars/ferrum-grammars-NOTICES.txt "ferrum-grammars.deb"
    want "$GP" usr/share/doc/ferrum-grammars/copyright "ferrum-grammars.deb"
    unwanted "$GP" usr/lib/ferrum/ferrum "ferrum-grammars.deb"
    [ "$(dpkg-deb -f "$GRAMMARS_DEB" Architecture)" = amd64 ] || fail "ferrum-grammars.deb is not Architecture: amd64"
    dpkg-deb -f "$GRAMMARS_DEB" Depends | grep -qE 'libc6 \(>= [0-9.]+\)' || fail "ferrum-grammars.deb has no libc6 (>= ...) dependency"
    dpkg-deb -f "$GRAMMARS_DEB" Depends | grep -q "ferrum (= $VERSION)" || fail "ferrum-grammars.deb does not depend on ferrum (= $VERSION)"
  fi

  TP="$(tar -tzf "$TAR" | sed 's|/$||')"
  want "$TP" "$TARNAME/ferrum" "the tar.gz"
  want "$TP" "$TARNAME/install.sh" "the tar.gz"
  want "$TP" "$TARNAME/features" "the tar.gz"
  want "$TP" "$TARNAME/features/installed" "the tar.gz"
  for id in "${FEATURE_IDS[@]}"; do want "$TP" "$TARNAME/features/$id" "the tar.gz"; done
  unwanted "$TP" "$TARNAME/features/collaboration" "the tar.gz"
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    want "$TP" "$TARNAME/components" "the tar.gz"
    want "$TP" "$TARNAME/components/symbols-font/$FONT_FILE" "the tar.gz"
    want "$TP" "$TARNAME/components/server-x86_64/$SERVER_FILE" "the tar.gz"
    for g in "${GRAMMAR_GROUPS[@]}"; do
      gfile="$(awk -F'\t' -v id="grammars-$g" '$1 == id { print $2; exit }' "$MANIFEST")"
      want "$TP" "$TARNAME/components/grammars-$g/$gfile" "the tar.gz"
    done
    want "$TP" "$TARNAME/licenses/ferrum-grammars-NOTICES.txt" "the tar.gz"
  fi
  [ -z "$LSP_NOTICES" ] || want "$TP" "$TARNAME/licenses/ferrum-language-servers-NOTICES.txt" "the tar.gz"
  if printf '%s\n' "$TP" | grep -q 'ferrum-lsp-'; then fail "the tar.gz holds a language server"; fi
  want "$TP" "$TARNAME/licenses/THIRD-PARTY-NOTICES.txt" "the tar.gz"

  # install.sh into a temporary PREFIX and HOME (never the real ones)
  tar -xzf "$TAR" -C "$CK"
  XDGLESS=(env -u XDG_CONFIG_HOME -u XDG_STATE_HOME -u XDG_DATA_HOME -u XDG_DATA_DIRS)
  run_install() { # PREFIX args...
    local pfx="$1" h; shift
    h="$(printf '%s' "$pfx" | sed 's|/*$||')"   # the helper files stay outside a PREFIX written with a trailing slash
    mkdir -p "$h.home"
    "${XDGLESS[@]}" HOME="$h.home" PREFIX="$pfx" FERRUM_NO_DESKTOP_REGISTER=1 sh "$CK/$TARNAME/install.sh" "$@" > "$h.log" 2>&1 || { cat "$h.log" >&2; fail "install.sh $* failed"; }
  }
  # refuses_install PREFIX args...: install.sh exits non-zero (and writes nothing of its own)
  refuses_install() {
    local pfx="$1"; shift
    mkdir -p "$CK/refuse.home"
    if "${XDGLESS[@]}" HOME="$CK/refuse.home" PREFIX="$pfx" FERRUM_NO_DESKTOP_REGISTER=1 sh "$CK/$TARNAME/install.sh" "$@" >/dev/null 2>&1; then return 1; fi
  }
  run_install "$CK/p-run"
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    [ -f "$CK/p-run/lib/ferrum/components/symbols-font/$FONT_FILE" ] || fail "install.sh left out the font without --without"
    [ -f "$CK/p-run/lib/ferrum/components/server-x86_64/$SERVER_FILE" ] || fail "install.sh left out the server without --without"
    run_install "$CK/p-nofont" --without symbols-font
    [ ! -e "$CK/p-nofont/lib/ferrum/components/symbols-font" ] || fail "install.sh --without symbols-font left the font"
    [ -f "$CK/p-nofont/lib/ferrum/components/server-x86_64/$SERVER_FILE" ] || fail "install.sh --without symbols-font removed the server"
    for g in "${GRAMMAR_GROUPS[@]}"; do
      gfile="$(awk -F'\t' -v id="grammars-$g" '$1 == id { print $2; exit }' "$MANIFEST")"
      [ -f "$CK/p-run/lib/ferrum/components/grammars-$g/$gfile" ] || fail "install.sh left out grammars-$g without --without"
    done
    run_install "$CK/p-none" --without symbols-font,server,grammars
    [ -z "$(ls -A "$CK/p-none/lib/ferrum/components" 2>/dev/null)" ] || fail "install.sh --without symbols-font,server,grammars left components"
    # --without grammars: no grammar library of this installer is left (the others stay), and what Ferrum
    # downloaded into PREFIX/share/ferrum/components (the user's component store) is never touched
    mkdir -p "$CK/p-nogram/share/ferrum/components/grammars-web/$VERSION"
    printf 'downloaded' > "$CK/p-nogram/share/ferrum/components/grammars-web/$VERSION/stored.so"
    run_install "$CK/p-nogram" --without grammars
    [ -z "$(find "$CK/p-nogram/lib/ferrum" -name 'ferrum-grammars-*.so' 2>/dev/null)" ] || fail "install.sh --without grammars left a grammar library"
    [ ! -e "$CK/p-nogram/lib/ferrum/components/grammars-web" ] || fail "install.sh --without grammars left a grammar folder"
    { [ -f "$CK/p-nogram/lib/ferrum/components/symbols-font/$FONT_FILE" ] && [ -f "$CK/p-nogram/lib/ferrum/components/server-x86_64/$SERVER_FILE" ]; } || fail "install.sh --without grammars removed the font or the server"
    [ "$(cat "$CK/p-nogram/share/ferrum/components/grammars-web/$VERSION/stored.so")" = downloaded ] || fail "install.sh --without grammars touched the component store"
    run_install "$CK/p-nogram" --uninstall
    [ "$(cat "$CK/p-nogram/share/ferrum/components/grammars-web/$VERSION/stored.so" 2>/dev/null)" = downloaded ] || fail "install.sh --uninstall touched the component store"
    run_install "$CK/p-one" --without grammars-data
    { [ ! -e "$CK/p-one/lib/ferrum/components/grammars-data" ] && [ -d "$CK/p-one/lib/ferrum/components/grammars-web" ]; } || fail "install.sh --without grammars-data did not leave exactly that group out"
  fi
  [ -f "$CK/p-run/lib/ferrum/licenses/THIRD-PARTY-NOTICES.txt" ] || fail "install.sh did not install the third-party notices"
  [ -f "$CK/p-run/lib/ferrum/licenses/SymbolsNerdFont-NOTICE.txt" ] || fail "install.sh did not install licenses/"
  { [ -f "$CK/p-run/lib/ferrum/features/installed" ] && [ ! -e "$CK/p-run/lib/ferrum/features/collaboration" ]; } || fail "install.sh: the markers are wrong"
  { [ -L "$CK/p-run/bin/ferrum" ] && [ "$(readlink -f "$CK/p-run/bin/ferrum")" = "$(readlink -f "$CK/p-run/lib/ferrum/ferrum")" ]; } || fail "install.sh: bin/ferrum is not a symlink to lib/ferrum/ferrum"
  grep -q '^Exec="'"$CK"'/p-run/bin/ferrum"' "$CK/p-run/share/applications/ferrum.desktop" || fail "install.sh: the Exec line is not the quoted absolute path"

  # The packaged binary, installed under the temporary prefix and started through
  # the symlink as a fresh profile, finds its markers and components next to itself.
  ferrum_dump "$CK/p-run/bin/ferrum" "$CK/run3" || fail "the installed binary did not run"
  [ "$(jget "$CK/run3/state.json" /features/collaboration/on)" = false ] || fail "installed: Collaboration is not off at a first start"
  for id in "${FEATURE_IDS[@]}"; do
    [ "$(jget "$CK/run3/state.json" "/features/$id/on")" = true ] || fail "installed: feature $id is not on at a first start"
  done
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    [ "$(jget "$CK/run3/state.json" /fonts/symbols)" = component ] || fail "installed: /fonts/symbols is not \"component\" ($(jget "$CK/run3/state.json" /fonts/symbols))"
  fi
  [ "$(jget "$CK/run3/state.json" /fonts/symbols)" != bundled ] || fail "the installed binary bundles the symbols font"

  # The release smoke test: every packaged grammar group is loaded by the INSTALLED binary (through the
  # symlink, from the install directory's components/, the store empty) in script mode. Each run has a
  # fresh HOME, config, state and components directory and no XDG variables, like ferrum_dump. A file of
  # the group is opened; the group must become "loaded", be mapped from the install directory, and the
  # document must get syntax tokens. A binary with the grammars inside would leave the group "untried":
  # the check fails for it, so it also proves the release binary was built without bundled-grammars.
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    smoke_group() { # GROUP FILE CONTENT
      local g="$1" file="$2" body="$3" d="$CK/smoke-$1"
      mkdir -p "$d/home" "$d/config" "$d/state" "$d/components" "$d/ws"
      printf '%s' "$body" > "$d/ws/$file"
      # The file is opened from the command line: workbench.test.open is a test-only command, which a
      # release binary does not register.
      {
        printf 'wait-for 15000 /active/loaded == true\n'
        printf 'wait-state 15000 /components/grammars/grammars-%s "loaded"\n' "$g"
        printf 'wait-for 15000 /docs/0/syntax/tokens > 0\n'
        printf 'dump-state %s\n' "$d/state.json"
      } > "$d/script.txt"
      env -u XDG_CONFIG_HOME -u XDG_STATE_HOME -u XDG_DATA_HOME -u XDG_DATA_DIRS -u FERRUM_INSTALL_DIR -u FERRUM_TEST_COMPONENTS_MANIFEST \
        HOME="$d/home" FERRUM_CONFIG_DIR="$d/config" FERRUM_STATE_DIR="$d/state" FERRUM_COMPONENTS_DIR="$d/components" \
        timeout 120 "$CK/p-run/bin/ferrum" --no-render --size 1440x900 --script "$d/script.txt" "$d/ws/$file" > "$d/run.log" 2>&1 \
        || { tail -n 20 "$d/run.log" >&2; fail "smoke test: the installed binary did not load grammars-$g and highlight $file"; }
      [ "$(jget "$d/state.json" "/components/grammars/grammars-$g")" = loaded ] || fail "smoke test: grammars-$g is not loaded"
      [ "$(jget "$d/state.json" "/components/grammarDiscards/grammars-$g")" = 0 ] || fail "smoke test: a copy of grammars-$g was discarded"
      python3 -I -c '
import json, sys
st = json.load(open(sys.argv[1]))
want = sys.argv[2]
maps = [m[1] for m in st["components"]["grammarMappings"]]
sys.exit(0 if maps and all(m.startswith(want) for m in maps) else 1)' "$d/state.json" "$(readlink -f "$CK/p-run/lib/ferrum/components/grammars-$g")/" \
        || fail "smoke test: grammars-$g was not mapped from the install directory"
      [ "$(jget "$d/state.json" /docs/0/syntax/tokens)" -gt 0 ] || fail "smoke test: $file has no syntax tokens"
      echo "check: smoke test: grammars-$g loaded from the installed layout, $file highlighted ($(jget "$d/state.json" /docs/0/syntax/tokens) tokens)"
    }
    smoke_group web a.html '<!doctype html><html><body><p class="a">hi</p></body></html>
'
    smoke_group systems a.rs 'fn main() { let x: u32 = 1; println!("{x}"); }
'
    smoke_group scripting a.py 'def f(x):
    return x + 1
'
    smoke_group data a.json '{"a": [1, 2, true], "b": null}
'
  fi

  # a re-install over a full install honours --without; what Ferrum downloaded into PREFIX/share/ferrum survives
  mkdir -p "$CK/p-run/share/ferrum/components/x"
  printf 'downloaded' > "$CK/p-run/share/ferrum/components/x/y"
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    run_install "$CK/p-run" --without=symbols-font
    [ ! -e "$CK/p-run/lib/ferrum/components/symbols-font" ] || fail "install.sh --without over an earlier install left the font"
  else
    run_install "$CK/p-run"
  fi
  [ -f "$CK/p-run/share/ferrum/components/x/y" ] || fail "a reinstall removed a downloaded component"

  # refusals, each before anything is written
  refuses_install "$CK/p-bad" --without nonsense || fail "install.sh accepted an unknown --without name"
  refuses_install "$CK/p-bad" --without grammars-nope || fail "install.sh accepted an unknown grammar group"
  refuses_install "$CK/p-bad" --without , || fail "install.sh accepted an empty --without list"
  refuses_install "$CK/p-bad" --without= || fail "install.sh accepted an empty --without= list"
  refuses_install "$CK/we\$ird" || fail "install.sh accepted a PREFIX with a dollar sign"
  refuses_install "$CK/we\"ird" || fail "install.sh accepted a PREFIX with a double quote"
  { [ ! -e "$CK/p-bad" ] && [ ! -e "$CK/we\$ird" ] && [ ! -e "$CK/we\"ird" ]; } || fail "install.sh wrote files before it refused"
  if sh "$CK/$TARNAME/install.sh" --help | grep -q '^set -eu'; then fail "install.sh --help prints the script"; fi
  # a bin/ferrum that is not ours is refused on install and survives an uninstall
  mkdir -p "$CK/p-foreign/bin"; ln -s "$CK/elsewhere" "$CK/p-foreign/bin/ferrum"
  refuses_install "$CK/p-foreign" || fail "install.sh replaced a bin/ferrum link that points elsewhere"
  [ ! -e "$CK/p-foreign/lib" ] || fail "install.sh wrote files before it refused a foreign bin/ferrum"
  refuses_install "$CK/p-foreign" --uninstall || fail "install.sh --uninstall went ahead in a prefix it did not install"
  [ "$(readlink "$CK/p-foreign/bin/ferrum")" = "$CK/elsewhere" ] || fail "install.sh --uninstall removed a bin/ferrum link that points elsewhere"
  # a prefix laid out by the deb (bin/ferrum -> ../lib/ferrum/ferrum, no share/ferrum/uninstall.sh):
  # --uninstall refuses with a message and removes nothing
  mkdir -p "$CK/p-deb/bin" "$CK/p-deb/lib/ferrum/features" "$CK/p-deb/share/applications" "$CK/p-deb/share/icons/hicolor/48x48/apps" "$CK/p-deb/share/ferrum"
  printf 'deb' > "$CK/p-deb/lib/ferrum/ferrum"; printf 'on' > "$CK/p-deb/lib/ferrum/features/agents"
  ln -s ../lib/ferrum/ferrum "$CK/p-deb/bin/ferrum"
  for f in ferrum.desktop ferrum-agent.desktop ferrum-url-handler.desktop; do printf 'deb' > "$CK/p-deb/share/applications/$f"; done
  printf 'deb' > "$CK/p-deb/share/icons/hicolor/48x48/apps/ferrum.png"
  DEB_BEFORE="$(cd "$CK/p-deb" && find . | LC_ALL=C sort)"
  mkdir -p "$CK/p-deb.home"
  DEB_OUT="$("${XDGLESS[@]}" HOME="$CK/p-deb.home" PREFIX="$CK/p-deb" FERRUM_NO_DESKTOP_REGISTER=1 sh "$CK/$TARNAME/install.sh" --uninstall 2>&1)" && fail "install.sh --uninstall went ahead in a deb-style prefix"
  [ "$(cd "$CK/p-deb" && find . | LC_ALL=C sort)" = "$DEB_BEFORE" ] || fail "install.sh --uninstall removed files from a deb-style prefix"
  printf '%s' "$DEB_OUT" | grep -q "nothing installed by this installer in $CK/p-deb" || fail "install.sh --uninstall in a deb-style prefix did not say why it refused: $DEB_OUT"
  # a plain file at bin/ferrum is an older install's only with its uninstall.sh and no lib/ferrum: a user's own file
  # next to a current install (lib/ferrum, uninstall.sh) is refused on install and survives --uninstall
  run_install "$CK/p-own"
  rm -f "$CK/p-own/bin/ferrum"; printf 'mine' > "$CK/p-own/bin/ferrum"
  refuses_install "$CK/p-own" || fail "install.sh replaced a user's own plain bin/ferrum next to a current install"
  run_install "$CK/p-own" --uninstall
  [ "$(cat "$CK/p-own/bin/ferrum" 2>/dev/null)" = mine ] || fail "install.sh --uninstall removed a user's own plain bin/ferrum after a current install"
  [ ! -e "$CK/p-own/lib/ferrum" ] || fail "install.sh --uninstall left lib/ferrum beside a user's own bin/ferrum"
  # a trailing slash on PREFIX is the same prefix: reinstall and uninstall own the link made without it
  run_install "$CK/p-slash"
  run_install "$CK/p-slash/"
  run_install "$CK/p-slash//" --uninstall
  { [ ! -e "$CK/p-slash/bin/ferrum" ] && [ ! -L "$CK/p-slash/bin/ferrum" ] && [ ! -e "$CK/p-slash/lib/ferrum" ]; } || fail "a PREFIX with a trailing slash does not own what the same PREFIX without it installed"
  # a doubled slash inside the prefix is the same prefix: install, reinstall and uninstall are clean
  run_install "$CK//p-dbl"
  run_install "$CK/p-dbl//"
  { [ -L "$CK/p-dbl/bin/ferrum" ] && [ -x "$CK/p-dbl/lib/ferrum/ferrum" ]; } || fail "a PREFIX with a doubled slash did not install"
  run_install "$CK//p-dbl" --uninstall
  { [ ! -e "$CK/p-dbl/bin/ferrum" ] && [ ! -L "$CK/p-dbl/bin/ferrum" ] && [ ! -e "$CK/p-dbl/lib/ferrum" ]; } || fail "a PREFIX with a doubled slash left files after --uninstall"
  # a doubled slash at the very start of the prefix (//tmp/x) is the same prefix too
  run_install "/$CK//p-dbl2"
  { [ -L "$CK/p-dbl2/bin/ferrum" ] && [ -x "$CK/p-dbl2/lib/ferrum/ferrum" ]; } || fail "a PREFIX with a leading doubled slash did not install"
  run_install "/$CK/p-dbl2" --uninstall
  { [ ! -e "$CK/p-dbl2/bin/ferrum" ] && [ ! -L "$CK/p-dbl2/bin/ferrum" ] && [ ! -e "$CK/p-dbl2/lib/ferrum" ]; } || fail "a PREFIX with a leading doubled slash left files after --uninstall"
  # a relative PREFIX and a PREFIX with a space
  mkdir -p "$CK/rel.home"
  (cd "$CK" && "${XDGLESS[@]}" HOME="$CK/rel.home" PREFIX=p-rel FERRUM_NO_DESKTOP_REGISTER=1 sh "$CK/$TARNAME/install.sh" >/dev/null 2>&1) || fail "install.sh with a relative PREFIX failed"
  [ -x "$CK/p-rel/bin/ferrum" ] || fail "a relative PREFIX gave a bin/ferrum that does not resolve"
  run_install "$CK/p space"
  grep -q '^Exec="'"$CK"'/p space/bin/ferrum"' "$CK/p space/share/applications/ferrum.desktop" || fail "a PREFIX with a space: the Exec path is not quoted"
  # --uninstall removes both layouts: this one and an older plain-file install (with its uninstall.sh)
  mkdir -p "$CK/p-old/bin" "$CK/p-old/share/ferrum"; printf 'old' > "$CK/p-old/bin/ferrum"; printf '#!/bin/sh\n' > "$CK/p-old/share/ferrum/uninstall.sh"
  run_install "$CK/p-old" --uninstall
  [ ! -e "$CK/p-old/bin/ferrum" ] || fail "install.sh --uninstall left an older plain-file install"
  # the uninstall.sh install wrote does the same as --uninstall (run in a copy of the layout: both ways)
  "${XDGLESS[@]}" HOME="$CK/p-run.home" PREFIX="$CK/p-run" sh "$CK/p-run/share/ferrum/uninstall.sh" > /dev/null || fail "the generated uninstall.sh failed"
  { [ ! -e "$CK/p-run/bin/ferrum" ] && [ ! -L "$CK/p-run/bin/ferrum" ] && [ ! -e "$CK/p-run/lib/ferrum" ] && [ ! -e "$CK/p-run/share/ferrum/uninstall.sh" ]; } || fail "the generated uninstall.sh left files"
  [ -f "$CK/p-run/share/ferrum/components/x/y" ] || fail "the generated uninstall.sh removed a downloaded component"
  run_install "$CK/p-run"
  [ -f "$CK/p-run/share/ferrum/components/x/y" ] || fail "a reinstall removed a downloaded component"
  run_install "$CK/p-run" --uninstall
  { [ ! -e "$CK/p-run/bin/ferrum" ] && [ ! -L "$CK/p-run/bin/ferrum" ] && [ ! -e "$CK/p-run/lib/ferrum" ]; } || fail "install.sh --uninstall left files"
  [ -f "$CK/p-run/share/ferrum/components/x/y" ] || fail "install.sh --uninstall removed a downloaded component"
  [ -z "$(ls -A "$CK/p-old/share" 2>/dev/null)" ] || fail "install.sh --uninstall left share/ferrum of an older install"

  # no_bundled_font accepts only "component" and "none": a stand-in binary that reports "bundled", one
  # whose dump has no /fonts/symbols, and one that reports something else are all refused
  fake_ferrum() { # PATH JSON
    printf '#!/bin/sh\nout="$(awk '"'"'{print $2}'"'"' "$3")"\nprintf '"'"'%%s'"'"' '"'"'%s'"'"' > "$out"\n' "$2" > "$1"
    chmod +x "$1"
  }
  fake_ferrum "$CK/fake-component" '{"fonts":{"symbols":"component"}}'
  fake_ferrum "$CK/fake-none" '{"fonts":{"symbols":"none"}}'
  fake_ferrum "$CK/fake-bundled" '{"fonts":{"symbols":"bundled"}}'
  fake_ferrum "$CK/fake-missing" '{"fonts":{}}'
  fake_ferrum "$CK/fake-other" '{"fonts":{"symbols":"embedded"}}'
  no_bundled_font "$CK/fake-component" 2>/dev/null || fail "no_bundled_font refused a binary that reports component"
  no_bundled_font "$CK/fake-none" 2>/dev/null || fail "no_bundled_font refused a binary that reports none"
  for v in bundled missing other; do
    if no_bundled_font "$CK/fake-$v" 2>/dev/null; then fail "no_bundled_font accepted a binary whose /fonts/symbols is $v"; fi
  done
  # a --dev-no-components run into a directory that holds a release's packages deletes none of them
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    mkdir -p "$CK/devout"
    printf 'release' > "$CK/devout/ferrum-symbols-font_${VERSION}_all.deb"
    printf 'release' > "$CK/devout/ferrum-server_${VERSION}_amd64.deb"
    bash "$REPO/scripts/package-linux.sh" --dev-no-components --bin "$BIN" --out "$CK/devout" > "$CK/devout.log" 2>&1 || { cat "$CK/devout.log" >&2; fail "the nested --dev-no-components run failed"; }
    { [ "$(cat "$CK/devout/ferrum-symbols-font_${VERSION}_all.deb")" = release ] && [ "$(cat "$CK/devout/ferrum-server_${VERSION}_amd64.deb")" = release ]; } || fail "--dev-no-components deleted or replaced a release's component package"
    [ -f "$CK/devout/ferrum_${VERSION}_amd64-dev.deb" ] || fail "the --dev-no-components run wrote no -dev package"
    # apt orders ~dev before the release of the same version: a development deb never replaces a release
    [ "$(dpkg-deb -f "$CK/devout/ferrum_${VERSION}_amd64-dev.deb" Version)" = "${VERSION}~dev" ] || fail "the -dev package's Version is not ${VERSION}~dev"
    [ -z "$(ls -A "$CK/devout" | grep '^\.ferrum-pkg\.')" ] || fail "a staging directory was left in --out"
  fi

  # the packaged binaries carry the component list they were built with
  if [ -n "$MANIFEST" ]; then
    mkdir -p "$CK/debroot"
    dpkg-deb -x "$DEB" "$CK/debroot"
    bash "$REPO/scripts/check-built-manifest.sh" "$CK/debroot/usr/lib/ferrum/ferrum" "$MANIFEST" || fail "the binary in ferrum.deb does not carry the component list"
    bash "$REPO/scripts/check-built-manifest.sh" "$CK/$TARNAME/ferrum" "$MANIFEST" || fail "the binary in the tar.gz does not carry the component list"
  else
    echo "check: --dev-no-components: the component list is not checked" >&2
  fi
  cmp -s "$CK/$TARNAME/ferrum" "$STAGE/ferrum" || fail "the tar.gz binary is not the staged binary"
  echo "check: ok"
fi

# ---- into place -------------------------------------------------------------------------------
# Only now (the run, and --check when asked, succeeded) do the packages reach the output directory.
# The files are first copied into a temporary directory inside the output directory (the same
# filesystem, so each move after that is a rename), then renamed into place one by one. A failure
# while copying (a full disk) leaves nothing in the output directory; only a failure of one
# rename after another has succeeded (very unlikely: a rename inside one directory) could leave a
# mixed set. A development run (names with -dev) leaves a release's packages there alone.
FINAL_STAGE="$(mktemp -d "$FINAL_OUT/.ferrum-pkg.XXXXXX")"
for f in "$TAR" "${DEBS[@]}"; do cp "$f" "$FINAL_STAGE/$(basename "$f")"; done
for f in "$TAR" "${DEBS[@]}"; do mv -f "$FINAL_STAGE/$(basename "$f")" "$FINAL_OUT/$(basename "$f")"; done
rmdir "$FINAL_STAGE"
echo "written to $FINAL_OUT:"
for f in "$TAR" "${DEBS[@]}"; do ls -l "$FINAL_OUT/$(basename "$f")"; done
