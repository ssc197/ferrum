#!/usr/bin/env bash
# macOS package for Ferrum, written to <repo>/dist:
#   Ferrum.app                             the app bundle: Contents/MacOS/ferrum, Contents/Info.plist,
#                                          Contents/Resources/Ferrum.icns (from assets/brand/png) and
#                                          Contents/Resources/licenses/ (LICENSE*, THIRD-PARTY-NOTICES.txt)
#   ferrum-<version>-macos-<arch>.zip      Ferrum.app zipped with ditto (keeps the bundle's metadata)
#   ferrum-<version>-macos-<arch>.dmg      only with --dmg: a compressed disk image with Ferrum.app and a link
#                                          to /Applications
#
# Usage: scripts/package-macos.sh (--components DIR | --dev-no-components) [--check] [--dmg] [--bin PATH]
#                                 [--no-build] [--out DIR] [--target-dir DIR]
#   --components DIR      DIR holds components.tsv, written by scripts/release-components.sh (on Linux, from the
#                         same commit). Its server-x86_64 and server-aarch64 lines and its language server
#                         lines (lsp-*, for every platform) become the component list compiled into the binary
#                         (FERRUM_COMPONENTS_MANIFEST): the remote server that SSH, WSL and container windows
#                         install, and the language server a language needs, are downloaded from the release
#                         and checked against them. The grammars and the symbols font are inside the macOS
#                         binary, so their lines are left out. Fails unless DIR has both server lines and
#                         language server lines with their notices (ferrum-language-servers-NOTICES.txt, which
#                         goes into Contents/Resources/licenses/).
#   --dev-no-components   build a DEVELOPMENT package with no component list (a warning says so): it can
#                         download nothing, so remote windows need FERRUM_SERVER_BIN. One of the two flags is
#                         required: a package without a list is never produced by accident.
#   --check               after writing, verify the bundle: Info.plist parses and names the executable and
#                         icon, the icon and licences are there, the binary is a Mach-O for this machine's
#                         architecture, the ad-hoc signature verifies, and the PACKAGED binary runs once in
#                         script mode (no window, fresh isolated profile) and writes a state dump; with
#                         --components, scripts/check-built-manifest.sh also proves the packaged binary
#                         carries exactly those lines.
#                         Exit non-zero on the first failure. Touches nothing outside temporary directories.
#   --dmg                 also write a .dmg (hdiutil)
#   --bin PATH            use this ferrum binary instead of building target/release/ferrum
#   --no-build            do not run cargo (the binary must already exist)
#   --out DIR             output directory (default <repo>/dist)
#   --target-dir DIR      cargo target directory (default <repo>/target)
#
# The binary is built with the default features (`cargo build --release -p ferrum --locked`): grammars and the
# symbols font are inside it (macOS cannot load grammar libraries from files). It is built for this machine's
# architecture only: no universal binary. With --bin or --no-build the binary must already carry the list.
# The bundle is signed AD-HOC (codesign --sign -) so the bundle's signature matches its contents; that is
# not a Developer ID signature and the app is not notarized. On another Mac, Gatekeeper blocks it until
# it is opened with right-click > Open (or the quarantine attribute is removed).
# The version comes from crates/ferrum/Cargo.toml. Nothing is installed.
set -euo pipefail
umask 022

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT="$REPO/dist"
TARGET_DIR="$REPO/target"
BIN=""
BUILD=1
COMPONENTS=""
DEV_NO_COMPONENTS=0
CHECK=0
DMG=0

while [ $# -gt 0 ]; do
  case "$1" in
    --bin) [ $# -ge 2 ] || { echo "--bin needs a path" >&2; exit 2; }; BIN="$2"; BUILD=0; shift 2;;
    --no-build) BUILD=0; shift;;
    --out) [ $# -ge 2 ] || { echo "--out needs a directory" >&2; exit 2; }; OUT="$2"; shift 2;;
    --target-dir) [ $# -ge 2 ] || { echo "--target-dir needs a directory" >&2; exit 2; }; TARGET_DIR="$2"; shift 2;;
    --components)
      { [ $# -ge 2 ] && [ -n "$2" ]; } || { echo "--components needs a non-empty directory" >&2; exit 2; }
      COMPONENTS="$2"; shift 2;;
    --dev-no-components) DEV_NO_COMPONENTS=1; shift;;
    --check) CHECK=1; shift;;
    --dmg) DMG=1; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) echo "unknown argument: $1 (see --help)" >&2; exit 2;;
  esac
done

if [ -n "$COMPONENTS" ] && [ "$DEV_NO_COMPONENTS" = 1 ]; then
  echo "--components and --dev-no-components exclude each other" >&2; exit 2
fi
if [ -z "$COMPONENTS" ] && [ "$DEV_NO_COMPONENTS" = 0 ]; then
  echo "pass --components DIR (a release: the server download list) or --dev-no-components (a development package)" >&2; exit 2
fi
[ "$(uname -s)" = Darwin ] || { echo "scripts/package-macos.sh runs on macOS only" >&2; exit 1; }
for tool in iconutil plutil codesign ditto lipo; do
  command -v "$tool" > /dev/null || { echo "$tool not found (install the Xcode command line tools: xcode-select --install)" >&2; exit 1; }
done

VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
[ -n "$VERSION" ] || { echo "no version in crates/ferrum/Cargo.toml" >&2; exit 1; }
ARCH="$(uname -m)"   # arm64 or x86_64

mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd -P)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-package-macos.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# The macOS list: the two server lines and the language server lines of the release's components.tsv,
# nothing else.
LSP_NOTICES=""
MANIFEST=""
if [ -n "$COMPONENTS" ]; then
  [ -f "$COMPONENTS/components.tsv" ] || { echo "no components.tsv in $COMPONENTS (run scripts/release-components.sh on Linux)" >&2; exit 1; }
  [ ! -e "$COMPONENTS/.incomplete" ] || { echo "$COMPONENTS is marked .incomplete (built with --no-aarch64 or --no-language-servers): not for a release" >&2; exit 1; }
  MANIFEST="$WORK/components-macos.tsv"
  awk -F '\t' '$1 == "server-x86_64" || $1 == "server-aarch64" || $1 ~ /^lsp-/' "$COMPONENTS/components.tsv" > "$MANIFEST"
  for id in server-x86_64 server-aarch64; do
    grep -q "^$id"$'\t' "$MANIFEST" || { echo "$COMPONENTS/components.tsv has no $id line" >&2; exit 1; }
  done
  grep -q '^lsp-' "$MANIFEST" || { echo "$COMPONENTS/components.tsv has no language server line (lsp-*)" >&2; exit 1; }
  LSP_NOTICES="$COMPONENTS/ferrum-language-servers-NOTICES.txt"
  [ -s "$LSP_NOTICES" ] || { echo "no $LSP_NOTICES (release-components.sh writes it beside the language servers)" >&2; exit 1; }
  echo "==> component list: $(cut -f2 "$MANIFEST" | tr '\n' ' ')"
  # The same in every build of a release: compare with the value release-components.sh printed.
  echo "==> language server lines: $(grep -c '^lsp-' "$MANIFEST") lines, SHA-256 of the lines $(grep '^lsp-' "$MANIFEST" | shasum -a 256 | cut -d' ' -f1)"
else
  echo "WARNING: --dev-no-components: a DEVELOPMENT package with no component list (no server download)" >&2
fi

if [ -z "$BIN" ]; then
  if [ "$BUILD" = 1 ]; then
    echo "==> cargo build --release -p ferrum --locked"
    (cd "$REPO" && CARGO_TARGET_DIR="$TARGET_DIR" FERRUM_COMPONENTS_MANIFEST="$MANIFEST" cargo build --release -p ferrum --locked)
  fi
  BIN="$TARGET_DIR/release/ferrum"
fi
[ -x "$BIN" ] || { echo "no ferrum binary at $BIN" >&2; exit 1; }

APP="$WORK/Ferrum.app"
echo "==> Ferrum.app ($VERSION, $ARCH)"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/licenses"
cp "$BIN" "$APP/Contents/MacOS/ferrum"
chmod 755 "$APP/Contents/MacOS/ferrum"

# Icon: the brand PNGs at the sizes an .icns needs (the 1024 px slot is left out: there is no 1024 px PNG).
PNG="$REPO/assets/brand/png"
ICONSET="$WORK/Ferrum.iconset"
mkdir -p "$ICONSET"
while read -r src dst; do
  [ -f "$PNG/$src" ] || { echo "missing icon $PNG/$src" >&2; exit 1; }
  cp "$PNG/$src" "$ICONSET/$dst"
done <<'EOF'
ferrum-16.png icon_16x16.png
ferrum-32.png icon_16x16@2x.png
ferrum-32.png icon_32x32.png
ferrum-64.png icon_32x32@2x.png
ferrum-128.png icon_128x128.png
ferrum-256.png icon_128x128@2x.png
ferrum-256.png icon_256x256.png
ferrum-512.png icon_256x256@2x.png
ferrum-512.png icon_512x512.png
EOF
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Ferrum.icns"

for f in LICENSE LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt; do
  [ -f "$REPO/$f" ] || { echo "missing $REPO/$f" >&2; exit 1; }
  cp "$REPO/$f" "$APP/Contents/Resources/licenses/"
done
# The language servers are downloads, not part of the bundle; their notices travel with the app that offers them.
[ -z "$LSP_NOTICES" ] || cp "$LSP_NOTICES" "$APP/Contents/Resources/licenses/ferrum-language-servers-NOTICES.txt"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Ferrum</string>
  <key>CFBundleDisplayName</key><string>Ferrum</string>
  <key>CFBundleIdentifier</key><string>io.github.ssc197.ferrum</string>
  <key>CFBundleExecutable</key><string>ferrum</string>
  <key>CFBundleIconFile</key><string>Ferrum</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
EOF
plutil -lint "$APP/Contents/Info.plist" > /dev/null

echo "==> codesign (ad-hoc)"
codesign --force --sign - --timestamp=none "$APP"

rm -rf "$OUT/Ferrum.app"
ditto "$APP" "$OUT/Ferrum.app"
ZIP="$OUT/ferrum-$VERSION-macos-$ARCH.zip"
rm -f "$ZIP"
ditto -c -k --sequesterRsrc --keepParent "$OUT/Ferrum.app" "$ZIP"
echo "wrote $OUT/Ferrum.app"
echo "wrote $ZIP"

if [ "$DMG" = 1 ]; then
  command -v hdiutil > /dev/null || { echo "hdiutil not found" >&2; exit 1; }
  DMGFILE="$OUT/ferrum-$VERSION-macos-$ARCH.dmg"
  STAGE="$WORK/dmg"
  mkdir -p "$STAGE"
  ditto "$APP" "$STAGE/Ferrum.app"
  ln -s /Applications "$STAGE/Applications"
  rm -f "$DMGFILE"
  hdiutil create -quiet -volname "Ferrum $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMGFILE"
  echo "wrote $DMGFILE"
fi

if [ "$CHECK" = 1 ]; then
  echo "==> check"
  A="$OUT/Ferrum.app"
  fail() { echo "check failed: $*" >&2; exit 1; }
  [ "$(plutil -extract CFBundleExecutable raw "$A/Contents/Info.plist")" = ferrum ] || fail "CFBundleExecutable is not ferrum"
  [ "$(plutil -extract CFBundleIconFile raw "$A/Contents/Info.plist")" = Ferrum ] || fail "CFBundleIconFile is not Ferrum"
  [ "$(plutil -extract CFBundleShortVersionString raw "$A/Contents/Info.plist")" = "$VERSION" ] || fail "version is not $VERSION"
  [ -s "$A/Contents/Resources/Ferrum.icns" ] || fail "no Ferrum.icns"
  for f in LICENSE LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt; do
    [ -s "$A/Contents/Resources/licenses/$f" ] || fail "no licenses/$f"
  done
  [ -z "$LSP_NOTICES" ] || [ -s "$A/Contents/Resources/licenses/ferrum-language-servers-NOTICES.txt" ] || fail "no licenses/ferrum-language-servers-NOTICES.txt"
  lipo -archs "$A/Contents/MacOS/ferrum" | grep -qw "$ARCH" || fail "binary is not built for $ARCH"
  codesign --verify --strict "$A" || fail "codesign --verify"
  # Listed into a variable first: `unzip -l | grep -q` fails under pipefail when grep stops reading early.
  ZIPLIST="$(unzip -l "$ZIP")"
  case "$ZIPLIST" in *"Ferrum.app/Contents/MacOS/ferrum"*) ;; *) fail "zip has no Ferrum.app/Contents/MacOS/ferrum";; esac
  # The packaged binary, once, in script mode: no window, every directory fresh inside $D.
  D="$WORK/run"
  mkdir -p "$D/home" "$D/config" "$D/state" "$D/components"
  printf 'dump-state %s\n' "$D/state.json" > "$D/script.txt"
  # perl's alarm stands in for `timeout`, which macOS does not have.
  env -u XDG_CONFIG_HOME -u XDG_STATE_HOME -u XDG_DATA_HOME -u XDG_DATA_DIRS -u FERRUM_INSTALL_DIR \
    HOME="$D/home" FERRUM_CONFIG_DIR="$D/config" FERRUM_STATE_DIR="$D/state" FERRUM_COMPONENTS_DIR="$D/components" \
    perl -e 'alarm shift; exec @ARGV or die "exec: $!"' 120 \
    "$A/Contents/MacOS/ferrum" --no-render --script "$D/script.txt" > "$D/run.log" 2>&1 \
    || { tail -n 20 "$D/run.log" >&2; fail "the packaged binary did not run cleanly in script mode"; }
  [ -s "$D/state.json" ] || { tail -n 20 "$D/run.log" >&2; fail "the packaged binary wrote no state dump"; }
  if [ -n "$MANIFEST" ]; then
    # check-built-manifest.sh calls `timeout`, which macOS does not have: a stand-in on PATH.
    if ! command -v timeout > /dev/null; then
      mkdir -p "$WORK/shim"
      printf '#!/bin/sh\nsecs="${1%%s}"; shift\nexec perl -e '"'"'alarm shift; exec @ARGV or die "exec: $!"'"'"' "$secs" "$@"\n' > "$WORK/shim/timeout"
      chmod 755 "$WORK/shim/timeout"
      PATH="$WORK/shim:$PATH"
    fi
    "$REPO/scripts/check-built-manifest.sh" "$A/Contents/MacOS/ferrum" "$MANIFEST" || fail "the packaged binary does not carry the component list"
  fi
  echo "check passed"
fi
