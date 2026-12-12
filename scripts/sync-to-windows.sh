#!/usr/bin/env bash
# One-way mirror of this WSL repository to a Windows-side build copy (default
# <your Windows user folder>/ferrum-win, found with `cmd.exe /c echo %USERPROFILE%` and
# `wslpath`). Never edit the copy; never sync back.
# Excludes target/, .work/, .git/, ferrum-preview and screenshots; deletes files that
# were removed here. Usage: scripts/sync-to-windows.sh [DEST]
set -euo pipefail
SRC="$(cd "$(dirname "$0")/.." && pwd)"
if [ $# -ge 1 ]; then
  DEST="$1"
else
  # the Windows user folder, asked from Windows itself (never written into this script)
  WINPROFILE="$(cmd.exe /c echo %USERPROFILE% 2>/dev/null | tr -d '\r')"
  if [ -z "$WINPROFILE" ] || [ "$WINPROFILE" = "%USERPROFILE%" ]; then
    echo "sync-to-windows: could not ask Windows for the user folder (cmd.exe); pass DEST" >&2
    exit 1
  fi
  DEST="$(wslpath -u "$WINPROFILE")/ferrum-win"
fi
mkdir -p "$DEST"
# tools/, nuget/, dist/ exist only on the Windows side (local WiX install, packages).
EXCL=(--exclude=/target --exclude=/.work --exclude=/.claude --exclude=/.git --exclude=/ferrum-preview --exclude=screenshots --exclude=/tools --exclude=/nuget --exclude=/dist)
if command -v rsync >/dev/null 2>&1; then
  rsync -a --delete --checksum "${EXCL[@]}" "$SRC"/ "$DEST"/
  exit 0
fi
# Fallback without rsync: copy changed files, then delete files missing in the source.
python3 -I - "$SRC" "$DEST" <<'PY'
import os, sys, shutil, filecmp
src, dst = sys.argv[1], sys.argv[2]
skip_top = {"target", ".work", ".claude", ".git", "ferrum-preview", "tools", "nuget", "dist"}
def skipped(rel):
    parts = rel.split(os.sep)
    return parts[0] in skip_top or "screenshots" in parts
keep = set()
for root, dirs, files in os.walk(src):
    rel_root = os.path.relpath(root, src)
    dirs[:] = [d for d in dirs if not skipped(os.path.normpath(os.path.join(rel_root, d)))]
    for f in files:
        rel = os.path.normpath(os.path.join(rel_root, f))
        if skipped(rel):
            continue
        keep.add(rel)
        s, d = os.path.join(src, rel), os.path.join(dst, rel)
        if not os.path.exists(d) or not filecmp.cmp(s, d, shallow=False):
            os.makedirs(os.path.dirname(d), exist_ok=True)
            shutil.copy2(s, d)
for root, dirs, files in os.walk(dst, topdown=False):
    rel_root = os.path.relpath(root, dst)
    if rel_root != "." and skipped(rel_root):
        continue
    for f in files:
        rel = os.path.normpath(os.path.join(rel_root, f))
        if not skipped(rel) and rel not in keep:
            os.remove(os.path.join(dst, rel))
    if rel_root != "." and not skipped(rel_root) and not os.listdir(root):
        os.rmdir(root)
PY
