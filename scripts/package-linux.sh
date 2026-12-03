#!/usr/bin/env bash
# Linux packages for Ferrum, written to <repo>/dist:
#   ferrum-<version>-x86_64.tar.gz   binary + features/ (markers) + components/<id>/<file> + desktop files + icons +
#                                    README + licenses/ + install.sh (per-user, ~/.local/lib/ferrum, symlink in
#                                    ~/.local/bin; install.sh --without symbols-font,server leaves components out)
#   ferrum_<version>_amd64.deb       the binary at /usr/lib/ferrum/ferrum, the markers in /usr/lib/ferrum/features/;
#                                    Recommends ferrum-symbols-font, Suggests ferrum-server
#   ferrum-symbols-font_<version>_all.deb    /usr/lib/ferrum/components/symbols-font/<file> and its licences
#   ferrum-server_<version>_amd64.deb        /usr/lib/ferrum/components/server-x86_64/<file>
#                                    (the .debs are built with dpkg-deb: nothing else needed on Ubuntu / Debian)
#   .rpm                             only when `rpmbuild` exists (it is skipped with a note otherwise)
#   AppImage                         never built here: needs `appimagetool`
#
# Usage: scripts/package-linux.sh (--components DIR | --dev-no-components) [--allow-incomplete]
#                                 [--check] [--bin PATH] [--no-build] [--out DIR] [--target-dir DIR]
#   --components DIR      DIR holds components.tsv, written by scripts/release-components.sh. It is
#                         the component list compiled into the binary (FERRUM_COMPONENTS_MANIFEST).
#                         The package fails without that file; after the build,
#                         scripts/check-built-manifest.sh runs the binary once and fails unless it
#                         carries exactly that list (every line, hashes included).
#   --dev-no-components   build a DEVELOPMENT package with no component list; prints a warning that
#                         the package has no downloads. One of the two flags is required: a package
#                         without a list is never produced by accident.
#   --allow-incomplete    accept a --components directory marked .incomplete (made with
#                         release-components.sh --no-aarch64): development packages only
#   --check               after writing, verify the packages: dpkg-deb -c of each lists the expected paths (markers
#                         included, no features/collaboration), the tar.gz lists features/ and components/,
#                         install.sh into a temporary PREFIX (--without leaves no font) and the packaged binary
#                         carries the component list. Exit non-zero on the first failure. Touches nothing outside
#                         temporary directories.
#   --bin PATH            use this ferrum binary instead of building target/release/ferrum
#   --no-build            do not run cargo (the binary must already exist)
#   --out DIR             output directory (default <repo>/dist)
#   --target-dir DIR      cargo target directory (default <repo>/target)
# The server and the symbols font are never embedded in the editor: they are components (see
# release-components.sh); the binary is built with --no-default-features --features gpu.
# With --dev-no-components only the ferrum .deb and the tar.gz (without components/) are written.
# Every package that carries the binary carries features/installed and a marker per feature except
# Collaboration (the ids of crates/ferrum/src/features.rs).
# The version comes from crates/ferrum/Cargo.toml. Nothing is installed and no root is needed
# (the .deb is built with fakeroot when available so the files are owned by root:root inside).
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT="$REPO/dist"
TARGET_DIR="$REPO/target"
BIN=""
BUILD=1
COMPONENTS=""
HAVE_COMPONENTS=0
DEV_NO_COMPONENTS=0
ALLOW_INCOMPLETE=0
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
    --check) CHECK=1; shift;;
    -h|--help) sed -n '2,41p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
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
    echo "$COMPONENTS is marked .incomplete ($(tr '\n' ' ' < "$COMPONENTS/.incomplete")): it is a development output, not a release. Rebuild it without --no-aarch64, or pass --allow-incomplete for a development package" >&2
    exit 1
  fi
  MANIFEST="$COMPONENTS/components.tsv"
  [ -s "$MANIFEST" ] || { echo "no component list: $MANIFEST is missing or empty (run scripts/release-components.sh --out $COMPONENTS)" >&2; exit 1; }
  MANIFEST="$(cd "$COMPONENTS" && pwd -P)/components.tsv"
fi

if [ -z "$BIN" ]; then
  if [ "$BUILD" = 1 ]; then
    echo "==> cargo build --release -p ferrum --locked --no-default-features --features gpu"
    (cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" FERRUM_COMPONENTS_MANIFEST="$MANIFEST" cargo build --release -p ferrum --locked --no-default-features --features gpu)
  fi
  BIN="$TARGET_DIR/release/ferrum"
fi
[ -x "$BIN" ] || { echo "no ferrum binary at $BIN" >&2; exit 1; }
if [ -n "$MANIFEST" ]; then
  echo "==> checking the component list the binary carries"
  bash "$REPO/scripts/check-built-manifest.sh" "$BIN" "$MANIFEST"
else
  echo "WARNING: --dev-no-components: this binary has no component list, so these packages have no downloads (no symbols font, no server download). Development only; do not release them." >&2
fi
if [ "$HAVE_COMPONENTS" = 1 ] && [ -f "$COMPONENTS/.incomplete" ]; then
  echo "WARNING: --allow-incomplete: the component list is incomplete; do not release these packages." >&2
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-pkg.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"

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
Leave components out:              ./install.sh --without symbols-font,server
Uninstall:                         ~/.local/share/ferrum/uninstall.sh   (or ./install.sh --uninstall)
Run without installing:            ./ferrum [FOLDER-OR-FILE...]
Agent Mode (chat-first window):    ./ferrum --agent   (the "Ferrum Agent" menu entry after install)

features/ holds the choices of this package (Ferrum reads them at its first start); components/ holds the
optional components (the symbols font, the remote server). Both sit next to the ferrum binary.
Settings live in ~/.config/ferrum; nothing is removed from there on uninstall.
Full instructions: INSTALL.md (shipped beside this file).
EOF

# ---- feature markers and components -----------------------------------------------------------
# The marker file names are the ids of crates/ferrum/src/features.rs (Feature::id), read from there so
# they cannot drift. Every package that carries the binary carries features/installed and a marker for
# every feature except Collaboration (it is chosen later), as the MSI and the portable zip do.
mapfile -t ALL_FEATURE_IDS < <(sed -n '/pub fn id(self)/,/^    }/p' "$REPO/crates/ferrum/src/features.rs" | grep -o '=> "[A-Za-z]*"' | sed 's/=> "\(.*\)"/\1/')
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
[ "$HAVE_COMPONENTS" = 1 ] && COMPONENT_IDS=(symbols-font server-x86_64)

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
cat > "$T/install.sh" <<'EOF'
#!/bin/sh
# Per-user install of Ferrum (no root). Usage: ./install.sh [--without LIST] | --uninstall
#   Ferrum goes to PREFIX/lib/ferrum (the binary, features/ and components/ together: Ferrum reads
#   both next to itself) and PREFIX/bin/ferrum is a symlink to it. PREFIX defaults to ~/.local.
#   --without LIST   leave components out; LIST is comma separated: symbols-font, server
#   --uninstall      remove Ferrum from PREFIX (both the symlink layout and an older plain-file one)
# FERRUM_NO_DESKTOP_REGISTER=1 skips the desktop-database, icon-cache and xdg-mime calls.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd -P)"
PREFIX="${PREFIX:-${HOME:?HOME is not set}/.local}"
BIN="$PREFIX/bin"
LIB="$PREFIX/lib/ferrum"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor"
SHARE="$PREFIX/share/ferrum"

UNINSTALL=0
WITHOUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --uninstall) UNINSTALL=1; shift;;
    --without)
      [ $# -ge 2 ] || { echo "--without needs a list: symbols-font, server" >&2; exit 2; }
      WITHOUT="$WITHOUT,$2"; shift 2;;
    --without=*) WITHOUT="$WITHOUT,${1#--without=}"; shift;;
    -h|--help) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit 0;;
    *) echo "unknown argument: $1 (see --help)" >&2; exit 2;;
  esac
done

# The component ids to leave out (server is the x86_64 server).
SKIP=","
set -f
OLDIFS="$IFS"; IFS=","
for w in $WITHOUT; do
  case "$w" in
    "") ;;
    symbols-font) SKIP="${SKIP}symbols-font,";;
    server|server-x86_64) SKIP="${SKIP}server-x86_64,";;
    *) IFS="$OLDIFS"; echo "--without: unknown component '$w' (symbols-font, server)" >&2; exit 2;;
  esac
done
IFS="$OLDIFS"
set +f

register() {
  [ "${FERRUM_NO_DESKTOP_REGISTER:-}" = 1 ] && return 0
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS" 2>/dev/null || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICONS" 2>/dev/null || true
}

if [ "$UNINSTALL" = 1 ]; then
  # the symlink (or an older install's plain file), the install directory, the menu entries, the icons
  rm -f "$BIN/ferrum" "$APPS/ferrum.desktop" "$APPS/ferrum-agent.desktop" "$APPS/ferrum-url-handler.desktop"
  rm -rf "$LIB"
  for d in "$HERE"/icons/*; do
    [ -d "$d" ] && rm -f "$ICONS/$(basename "$d")/apps/ferrum.png" "$ICONS/$(basename "$d")/apps/ferrum.svg"
  done
  rm -rf "$SHARE"
  register
  echo "Ferrum removed from $PREFIX (settings in ~/.config/ferrum were left alone)."
  exit 0
fi

mkdir -p "$BIN" "$APPS" "$SHARE" "$LIB"
# A fresh copy of what this archive carries: features/ and components/ of an earlier install go, so
# a component left out now is not left behind.
rm -rf "$LIB/features" "$LIB/components"
install -m 755 "$HERE/ferrum" "$LIB/ferrum"
if [ -d "$HERE/features" ]; then
  mkdir -p "$LIB/features"
  for f in "$HERE"/features/*; do
    [ -f "$f" ] && install -m 644 "$f" "$LIB/features/$(basename "$f")"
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
# from where the link leads. (rm first: an older install left a plain file here.)
rm -f "$BIN/ferrum"
ln -s "$LIB/ferrum" "$BIN/ferrum"
for d in "$HERE"/icons/*; do
  [ -d "$d" ] || continue
  mkdir -p "$ICONS/$(basename "$d")/apps"
  for f in "$d"/ferrum.png "$d"/ferrum.svg; do
    [ -f "$f" ] && install -m 644 "$f" "$ICONS/$(basename "$d")/apps/$(basename "$f")"
  done
done
# The Exec line names the installed binary by absolute path, so the menu entry works even when
# ~/.local/bin is not on PATH.
# (every Exec line of an entry: the main one and the "Agent Mode" action)
for f in ferrum.desktop ferrum-agent.desktop; do
  sed "s|^Exec=ferrum|Exec=$BIN/ferrum|" "$HERE/$f" > "$APPS/$f"
  chmod 644 "$APPS/$f"
done
# ferrum:// links (collaboration invites) open Ferrum's join prompt.
sed "s|^Exec=ferrum|Exec=$BIN/ferrum|" "$HERE/ferrum-url-handler.desktop" > "$APPS/ferrum-url-handler.desktop"
chmod 644 "$APPS/ferrum-url-handler.desktop"
if [ "${FERRUM_NO_DESKTOP_REGISTER:-}" != 1 ]; then
  command -v xdg-mime >/dev/null 2>&1 && xdg-mime default ferrum-url-handler.desktop x-scheme-handler/ferrum 2>/dev/null || true
fi
# a small uninstaller that needs no unpacked archive
cat > "$SHARE/uninstall.sh" <<UN
#!/bin/sh
rm -f "$BIN/ferrum" "$APPS/ferrum.desktop" "$APPS/ferrum-agent.desktop" "$APPS/ferrum-url-handler.desktop"
rm -rf "$LIB"
for s in 16x16 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do rm -f "$ICONS/\$s/apps/ferrum.png"; done
rm -f "$ICONS/scalable/apps/ferrum.svg"
rm -rf "$SHARE"
echo "Ferrum removed from $PREFIX (settings in ~/.config/ferrum were left alone)."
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
TAR="$OUT/$TARNAME.tar.gz"
tar --owner=0 --group=0 --numeric-owner --sort=name -C "$WORK" -czf "$TAR" "$TARNAME"
echo "tar.gz: $TAR"

# ---- .deb packages ----------------------------------------------------------------------------
# ferrum               the binary at /usr/lib/ferrum/ferrum, /usr/bin/ferrum -> it, the markers in
#                      /usr/lib/ferrum/features/; Recommends ferrum-symbols-font, Suggests ferrum-server
# ferrum-symbols-font  /usr/lib/ferrum/components/symbols-font/<file> and its licences
# ferrum-server        /usr/lib/ferrum/components/server-x86_64/<file>
# Components exist only with --components (the split packages need the list that names their files).
# Depends: the shared libraries the binary is linked against (objdump NEEDED) -> glibc and libgcc.
# glibc floor: the newest GLIBC_x.y symbol version the binary references (so it follows the
# machine that built it: build on the oldest distribution you want to support).
# Recommends: the window-system libraries the binary loads at run time (dlopen, so they are not
# in NEEDED): X11, XCB, Xcursor, Xi, xkbcommon, Wayland, EGL.
NEEDED="$(objdump -p "$BIN" | awk '/NEEDED/ {print $2}')"
GLIBC="$(objdump -T "$BIN" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -1)"
DEPENDS="libc6 (>= ${GLIBC:-2.31})"
echo "$NEEDED" | grep -q '^libgcc_s' && DEPENDS="$DEPENDS, libgcc-s1"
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
install -m 644 "$REPO/packaging/guides/INSTALL.md" "$D/usr/share/doc/ferrum/INSTALL.md"
install -m 644 "$REPO"/crates/ferrum-gfx/fonts/OFL-*.txt "$D/usr/share/doc/ferrum/"
cat > "$D/usr/share/doc/ferrum/copyright" <<EOF
Ferrum $VERSION. MIT licence (see the source repository).

Bundled fonts (compiled into the binary), SIL Open Font License 1.1:
  Inter (InterVariable.ttf), Copyright (c) 2016 The Inter Project Authors
    licence: /usr/share/doc/ferrum/OFL-Inter.txt
  JetBrains Mono (Regular, Italic, Bold, Bold Italic), Copyright 2020 The JetBrains Mono
    Project Authors; licence: /usr/share/doc/ferrum/OFL-JetBrainsMono.txt

The Symbols Nerd Font (the terminal's symbol fallback) is not part of this package: it is the
ferrum-symbols-font package, with its own licences.
EOF
RECOMMENDS="libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-egl1, libegl1"
[ "$HAVE_COMPONENTS" = 1 ] && RECOMMENDS="ferrum-symbols-font, $RECOMMENDS"
SUGGESTS_LINE=""
[ "$HAVE_COMPONENTS" = 1 ] && SUGGESTS_LINE="Suggests: ferrum-server"
SIZE_KB="$(du -sk "$D" | cut -f1)"
{
  cat <<EOF
Package: ferrum
Version: $VERSION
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
 low idle CPU and energy use. Settings are in ~/.config/ferrum. The symbols font and
 the remote server are separate packages (ferrum-symbols-font, ferrum-server).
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
cp "$D/DEBIAN/postinst" "$D/DEBIAN/postrm"
chmod 755 "$D/DEBIAN/postinst" "$D/DEBIAN/postrm"
DEB="$OUT/ferrum_${VERSION}_amd64.deb"
pack_deb "$D" "$DEB"
echo "deb: $DEB  (Depends: $DEPENDS)"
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
Installed-Size: $(du -sk "$FD" | cut -f1)
Maintainer: Ferrum contributors <noreply@invalid>
Description: Nerd Font symbols for the Ferrum editor
 The icon font Ferrum's terminal and file icons use as a symbol fallback. Without it
 Ferrum still runs; those icons are missing until the font is installed or downloaded.
EOF
  FONT_DEB="$OUT/ferrum-symbols-font_${VERSION}_all.deb"
  pack_deb "$FD" "$FONT_DEB"
  echo "deb: $FONT_DEB"
  DEBS+=("$FONT_DEB")

  # ferrum-server: the static remote server for x86_64 hosts
  SD="$WORK/deb-server"
  mkdir -p "$SD/DEBIAN" "$SD/usr/share/doc/ferrum-server"
  put_component server-x86_64 "$SD/usr/lib/ferrum/components"
  cat > "$SD/usr/share/doc/ferrum-server/copyright" <<EOF
ferrum-server $VERSION. MIT licence (see the source repository).
EOF
  chmod 644 "$SD/usr/share/doc/ferrum-server/copyright"
  cat > "$SD/DEBIAN/control" <<EOF
Package: ferrum-server
Version: $VERSION
Section: editors
Priority: optional
Architecture: amd64
Installed-Size: $(du -sk "$SD" | cut -f1)
Maintainer: Ferrum contributors <noreply@invalid>
Description: Remote server for the Ferrum editor
 The static ferrum-server Ferrum starts on remote machines, WSL distributions and in
 containers. Ferrum otherwise downloads it the first time it is needed.
EOF
  SERVER_DEB="$OUT/ferrum-server_${VERSION}_amd64.deb"
  pack_deb "$SD" "$SERVER_DEB"
  echo "deb: $SERVER_DEB"
  DEBS+=("$SERVER_DEB")
fi

# ---- .rpm / AppImage --------------------------------------------------------------------------
if command -v rpmbuild >/dev/null 2>&1; then
  echo "rpmbuild found, but no .spec is maintained yet: .rpm not built"
else
  echo "rpm: skipped (rpmbuild not installed)"
fi
echo "AppImage: not built (needs appimagetool)"
ls -l "$TAR" "${DEBS[@]}"

# ---- --check ----------------------------------------------------------------------------------
# Looks at what was just written; installs nothing outside a temporary directory (PREFIX and HOME
# there, the desktop registration off, no XDG variables).
if [ "$CHECK" = 1 ]; then
  echo "==> --check"
  fail() { echo "CHECK FAILED: $*" >&2; exit 1; }
  CK="$WORK/check"
  mkdir -p "$CK"

  # deb_paths FILE: the paths the package holds, one per line, without "./" and a trailing "/".
  deb_paths() { dpkg-deb -c "$1" | awk '{ $1 = $2 = $3 = $4 = $5 = ""; sub(/^ +/, ""); sub(/ -> .*/, ""); print }' | sed -e 's|^\./||' -e 's|/$||'; }
  has() { printf '%s\n' "$1" | grep -qxF -- "$2"; }
  want() { has "$1" "$2" || fail "$3 lacks $2"; }
  unwanted() { if has "$1" "$2"; then fail "$3 holds $2"; fi; }

  P="$(deb_paths "$DEB")"
  want "$P" usr/lib/ferrum/ferrum "ferrum.deb"
  want "$P" usr/bin/ferrum "ferrum.deb"
  want "$P" usr/lib/ferrum/features/installed "ferrum.deb"
  for id in "${FEATURE_IDS[@]}"; do want "$P" "usr/lib/ferrum/features/$id" "ferrum.deb"; done
  unwanted "$P" usr/lib/ferrum/features/collaboration "ferrum.deb"
  [ "$(printf '%s\n' "$P" | grep -c '^usr/lib/ferrum/features/')" = "$(( ${#FEATURE_IDS[@]} + 1 ))" ] || fail "ferrum.deb holds other files under features/ than installed and ${FEATURE_IDS[*]}"
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    dpkg-deb -f "$DEB" Recommends | grep -q 'ferrum-symbols-font' || fail "ferrum.deb does not Recommend ferrum-symbols-font"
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
    unwanted "$SP" usr/lib/ferrum/ferrum "ferrum-server.deb"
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
  fi

  # install.sh into a temporary PREFIX and HOME (never the real ones)
  tar -xzf "$TAR" -C "$CK"
  XDGLESS=(env -u XDG_CONFIG_HOME -u XDG_STATE_HOME -u XDG_DATA_HOME -u XDG_DATA_DIRS)
  run_install() { # PREFIX args...
    local pfx="$1"; shift
    mkdir -p "$pfx.home"
    "${XDGLESS[@]}" HOME="$pfx.home" PREFIX="$pfx" FERRUM_NO_DESKTOP_REGISTER=1 sh "$CK/$TARNAME/install.sh" "$@" > "$pfx.log" 2>&1 || { cat "$pfx.log" >&2; fail "install.sh $* failed"; }
  }
  if [ "$HAVE_COMPONENTS" = 1 ]; then
    run_install "$CK/p-all"
    [ -f "$CK/p-all/lib/ferrum/components/symbols-font/$FONT_FILE" ] || fail "install.sh left out the font without --without"
    [ -f "$CK/p-all/lib/ferrum/components/server-x86_64/$SERVER_FILE" ] || fail "install.sh left out the server without --without"
    run_install "$CK/p-nofont" --without symbols-font
    [ ! -e "$CK/p-nofont/lib/ferrum/components/symbols-font" ] || fail "install.sh --without symbols-font left the font"
    [ -f "$CK/p-nofont/lib/ferrum/components/server-x86_64/$SERVER_FILE" ] || fail "install.sh --without symbols-font removed the server"
    run_install "$CK/p-none" --without symbols-font,server
    [ -z "$(ls -A "$CK/p-none/lib/ferrum/components" 2>/dev/null)" ] || fail "install.sh --without symbols-font,server left components"
    # an upgrade over a full install honours --without
    run_install "$CK/p-all" --without=symbols-font
    [ ! -e "$CK/p-all/lib/ferrum/components/symbols-font" ] || fail "install.sh --without over an earlier install left the font"
  else
    run_install "$CK/p-all"
  fi
  { [ -f "$CK/p-all/lib/ferrum/features/installed" ] && [ ! -e "$CK/p-all/lib/ferrum/features/collaboration" ]; } || fail "install.sh: the markers are wrong"
  { [ -L "$CK/p-all/bin/ferrum" ] && [ "$(readlink -f "$CK/p-all/bin/ferrum")" = "$(readlink -f "$CK/p-all/lib/ferrum/ferrum")" ]; } || fail "install.sh: bin/ferrum is not a symlink to lib/ferrum/ferrum"
  if "${XDGLESS[@]}" HOME="$CK/p-bad.home" PREFIX="$CK/p-bad" sh "$CK/$TARNAME/install.sh" --without nonsense >/dev/null 2>&1; then fail "install.sh accepted an unknown --without name"; fi
  [ ! -e "$CK/p-bad" ] || fail "install.sh wrote files before it refused an unknown --without name"
  # --uninstall removes both layouts: this one and an older plain-file install
  mkdir -p "$CK/p-old/bin"; printf 'old' > "$CK/p-old/bin/ferrum"
  run_install "$CK/p-old" --uninstall
  [ ! -e "$CK/p-old/bin/ferrum" ] || fail "install.sh --uninstall left an older plain-file install"
  run_install "$CK/p-all" --uninstall
  { [ ! -e "$CK/p-all/bin/ferrum" ] && [ ! -L "$CK/p-all/bin/ferrum" ] && [ ! -e "$CK/p-all/lib/ferrum" ]; } || fail "install.sh --uninstall left files"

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
