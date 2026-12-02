#!/usr/bin/env bash
# Linux packages for Ferrum, written to <repo>/dist:
#   ferrum-<version>-x86_64.tar.gz   binary + desktop file + icons + README + licenses/ + install.sh (per-user, ~/.local)
#   ferrum_<version>_amd64.deb       built with dpkg-deb (nothing else needed on Ubuntu / Debian)
#   .rpm                             only when `rpmbuild` exists (it is skipped with a note otherwise)
#   AppImage                         never built here: needs `appimagetool`
#
# Usage: scripts/package-linux.sh (--components DIR | --dev-no-components) [--allow-incomplete]
#                                 [--bin PATH] [--no-build] [--out DIR] [--target-dir DIR]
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
#   --bin PATH            use this ferrum binary instead of building target/release/ferrum
#   --no-build            do not run cargo (the binary must already exist)
#   --out DIR             output directory (default <repo>/dist)
#   --target-dir DIR      cargo target directory (default <repo>/target)
# The server is never embedded in the editor: it is a component (see release-components.sh).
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
    -h|--help) sed -n '2,25p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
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
    echo "==> cargo build --release -p ferrum --locked"
    (cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" FERRUM_COMPONENTS_MANIFEST="$MANIFEST" cargo build --release -p ferrum --locked)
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

Install for your user (no root):   ./install.sh          (into ~/.local; make sure ~/.local/bin is on PATH)
Uninstall:                         ~/.local/share/ferrum/uninstall.sh   (or ./install.sh --uninstall)
Run without installing:            ./ferrum [FOLDER-OR-FILE...]
Agent Mode (chat-first window):    ./ferrum --agent   (the "Ferrum Agent" menu entry after install)

Settings live in ~/.config/ferrum; nothing is removed from there on uninstall.
Full instructions: INSTALL.md (shipped beside this file).
EOF

# ---- tar.gz -----------------------------------------------------------------------------------
TARNAME="ferrum-$VERSION-x86_64"
T="$WORK/$TARNAME"
mkdir -p "$T"
cp "$STAGE/ferrum" "$STAGE/ferrum.desktop" "$STAGE/ferrum-agent.desktop" "$STAGE/ferrum-url-handler.desktop" "$STAGE/README.txt" "$T/"
cp -r "$ICONS" "$T/icons"
cp "$REPO/packaging/guides/INSTALL.md" "$T/INSTALL.md"
# The licences of the fonts compiled into the binary travel with it: OFL-1.1 (Inter,
# JetBrains Mono) and the Symbols Nerd Font's licences with its attribution NOTICE.
mkdir -p "$T/licenses"
cp "$REPO"/crates/ferrum-gfx/fonts/OFL-*.txt "$REPO"/crates/ferrum-gfx/fonts/SymbolsNerdFont-*.txt "$T/licenses/"
cat > "$T/install.sh" <<'EOF'
#!/bin/sh
# Per-user install of Ferrum into ~/.local (no root). Usage: ./install.sh [--uninstall]
set -eu
HERE="$(cd "$(dirname "$0")" && pwd -P)"
PREFIX="${PREFIX:-${HOME:?HOME is not set}/.local}"
BIN="$PREFIX/bin"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor"
SHARE="$PREFIX/share/ferrum"

if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$BIN/ferrum" "$APPS/ferrum.desktop" "$APPS/ferrum-agent.desktop" "$APPS/ferrum-url-handler.desktop"
  for d in "$HERE"/icons/*; do
    [ -d "$d" ] && rm -f "$ICONS/$(basename "$d")/apps/ferrum.png" "$ICONS/$(basename "$d")/apps/ferrum.svg"
  done
  rm -rf "$SHARE"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS" 2>/dev/null || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICONS" 2>/dev/null || true
  echo "Ferrum removed from $PREFIX (settings in ~/.config/ferrum were left alone)."
  exit 0
fi

mkdir -p "$BIN" "$APPS" "$SHARE"
install -m 755 "$HERE/ferrum" "$BIN/ferrum"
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
command -v xdg-mime >/dev/null 2>&1 && xdg-mime default ferrum-url-handler.desktop x-scheme-handler/ferrum 2>/dev/null || true
# a small uninstaller that needs no unpacked archive
cat > "$SHARE/uninstall.sh" <<UN
#!/bin/sh
rm -f "$BIN/ferrum" "$APPS/ferrum.desktop" "$APPS/ferrum-agent.desktop" "$APPS/ferrum-url-handler.desktop"
for s in 16x16 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do rm -f "$ICONS/\$s/apps/ferrum.png"; done
rm -f "$ICONS/scalable/apps/ferrum.svg"
rm -rf "$SHARE"
echo "Ferrum removed from $PREFIX (settings in ~/.config/ferrum were left alone)."
UN
chmod 755 "$SHARE/uninstall.sh"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICONS" 2>/dev/null || true
echo "Ferrum installed: $BIN/ferrum"
case ":$PATH:" in
  *":$BIN:"*) ;;
  *) echo "Note: $BIN is not on your PATH. Add it (for example in ~/.profile) to run 'ferrum' from a terminal." ;;
esac
EOF
chmod 755 "$T/install.sh"
tar --owner=0 --group=0 --numeric-owner --sort=name -C "$WORK" -czf "$OUT/$TARNAME.tar.gz" "$TARNAME"
echo "tar.gz: $OUT/$TARNAME.tar.gz"

# ---- .deb -------------------------------------------------------------------------------------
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

D="$WORK/deb"
mkdir -p "$D/DEBIAN" "$D/usr/lib/ferrum" "$D/usr/bin" "$D/usr/share/applications" "$D/usr/share/doc/ferrum"
install -m 755 "$STAGE/ferrum" "$D/usr/lib/ferrum/ferrum"
ln -s ../lib/ferrum/ferrum "$D/usr/bin/ferrum"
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
install -m 644 "$REPO"/crates/ferrum-gfx/fonts/OFL-*.txt "$REPO"/crates/ferrum-gfx/fonts/SymbolsNerdFont-*.txt "$D/usr/share/doc/ferrum/"
cat > "$D/usr/share/doc/ferrum/copyright" <<EOF
Ferrum $VERSION. MIT licence (see the source repository).

Bundled fonts (compiled into the binary), SIL Open Font License 1.1:
  Inter (InterVariable.ttf), Copyright (c) 2016 The Inter Project Authors
    licence: /usr/share/doc/ferrum/OFL-Inter.txt
  JetBrains Mono (Regular, Italic, Bold, Bold Italic), Copyright 2020 The JetBrains Mono
    Project Authors; licence: /usr/share/doc/ferrum/OFL-JetBrainsMono.txt

Bundled symbol font (compiled into the binary, the terminal's symbol fallback):
  Symbols Nerd Font Mono (SymbolsNerdFontMono-Regular.ttf), Nerd Fonts v3.5.1,
    Copyright (c) 2014 Ryan L McIntyre; MIT: /usr/share/doc/ferrum/SymbolsNerdFont-LICENSE.txt
  Its icon sets keep their own licences: MIT, Apache-2.0, CC BY 4.0 (Codicons, Font
  Awesome), SIL OFL 1.1 and the Unlicense. Every set and its authors are credited in
    /usr/share/doc/ferrum/SymbolsNerdFont-NOTICE.txt
  with the licence texts SymbolsNerdFont-Apache-2.0.txt, SymbolsNerdFont-CC-BY-4.0.txt
  and SymbolsNerdFont-OFL-1.1.txt in the same directory.
EOF
SIZE_KB="$(du -sk "$D" | cut -f1)"
cat > "$D/DEBIAN/control" <<EOF
Package: ferrum
Version: $VERSION
Section: editors
Priority: optional
Architecture: amd64
Depends: $DEPENDS
Recommends: libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-egl1, libegl1
Installed-Size: $SIZE_KB
Maintainer: Ferrum contributors <noreply@invalid>
Description: Native, lightweight code editor
 Ferrum is a native code editor with VS Code's layout and keybindings, built for
 low idle CPU and energy use. Settings are in ~/.config/ferrum.
EOF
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
find "$D" -type d -exec chmod 755 {} +
DEB="$OUT/ferrum_${VERSION}_amd64.deb"
rm -f "$DEB"
if command -v fakeroot >/dev/null 2>&1; then
  fakeroot dpkg-deb --build -Zxz "$D" "$DEB" >/dev/null
else
  dpkg-deb --root-owner-group --build -Zxz "$D" "$DEB" >/dev/null
fi
echo "deb: $DEB  (Depends: $DEPENDS)"

# ---- .rpm / AppImage --------------------------------------------------------------------------
if command -v rpmbuild >/dev/null 2>&1; then
  echo "rpmbuild found, but no .spec is maintained yet: .rpm not built"
else
  echo "rpm: skipped (rpmbuild not installed)"
fi
echo "AppImage: not built (needs appimagetool)"
ls -l "$OUT"/ferrum-"$VERSION"-x86_64.tar.gz "$DEB"
