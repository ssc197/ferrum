#!/usr/bin/env bash
# Tests for scripts/draft-release.sh. Everything happens in a temporary directory; the files are
# small stand-ins and `gh` is a stand-in on PATH that answers from files and writes every call
# into a log, so the network is never used and no release is read or written.
#
# Usage: scripts/test-draft-release.sh
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
T="$(mktemp -d "${TMPDIR:-/tmp}/test-draft-release.XXXXXX")"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok: $*"; }
# expect_fail <message fragment> <command...>: the command must fail AND say why.
expect_fail() {
  local why="$1"; shift
  if "$@" > "$T/xout" 2>&1; then fail "succeeded, should have failed with '$why': $*"; fi
  grep -qF -- "$why" "$T/xout" || { cat "$T/xout" >&2; fail "failed, but not with '$why': $*"; }
}
V="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
COMMIT=0123456789abcdef0123456789abcdef01234567
OTHER_COMMIT=89abcdef0123456789abcdef0123456789abcdef
sha() { sha256sum "$1" | cut -d' ' -f1; }

# ---- the stand-in gh ---------------------------------------------------------------------------------
# Answers from $FAKE_GH: lsp-release.json, lsp-assets.json, releases.json, tagref.json, tagobj.json
# (a missing file is an HTTP 404), dl/<name> for a download. Every call is one line of $FAKE_GH/log.
mkdir "$T/bin"
cat > "$T/bin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$FAKE_GH/log"
answer() { if [ -f "$FAKE_GH/$1" ]; then cat "$FAKE_GH/$1"; else echo "gh: Not Found (HTTP 404)" >&2; exit 1; fi; }
case "$1 ${2:-}" in
  "api --paginate")
    case "$3" in
      repos/*/releases/*/assets\?per_page=100) answer lsp-assets.json;;
      repos/*/releases\?per_page=100) answer releases.json;;
      *) echo "stand-in gh: unexpected $*" >&2; exit 2;;
    esac;;
  "api repos/"*)
    case "$2" in
      repos/*/releases/tags/*) answer lsp-release.json;;
      repos/*/git/ref/tags/*) answer tagref.json;;
      repos/*/git/tags/*) answer tagobj.json;;
      *) echo "stand-in gh: unexpected $*" >&2; exit 2;;
    esac;;
  "release download")
    name=""; dir=""
    shift 2
    while [ $# -gt 0 ]; do
      case "$1" in --pattern) name="$2"; shift 2;; --dir) dir="$2"; shift 2;; *) shift;; esac
    done
    cp "$FAKE_GH/dl/$name" "$dir/$name";;
  "release upload"|"release create")
    [ ! -f "$FAKE_GH/fail-writes" ] || { echo "stand-in gh: write refused" >&2; exit 1; }
    # the notes a draft is created with are kept, to be looked at
    prev=""; for a in "$@"; do if [ "$prev" = --notes-file ]; then cp "$a" "$FAKE_GH/notes"; fi; prev="$a"; done;;
  *) echo "stand-in gh: unexpected $*" >&2; exit 2;;
esac
GH
chmod 755 "$T/bin/gh"
export PATH="$T/bin:$PATH"

# ---- the stand-in build --------------------------------------------------------------------------------
C="$T/components"; W="$T/wincomp"; P="$T/pkg"
mkdir -p "$C" "$W" "$P/linux" "$P/windows" "$P/macos" "$T/dlls"
printf 'server x86_64' > "$C/ferrum-server-$V-x86_64"; printf 'server aarch64' > "$C/ferrum-server-$V-aarch64"
printf 'font' > "$C/SymbolsNerdFontMono-Regular.ttf"
for g in web systems scripting data; do
  printf 'so %s' "$g" > "$C/ferrum-grammars-$g-$V-linux-x86_64.so"
  printf 'dll %s' "$g" > "$T/dlls/ferrum-grammars-$g-$V-windows-x86_64.dll"
done
printf 'grammar notices' > "$C/ferrum-grammars-NOTICES.txt"; printf 'server notices' > "$C/ferrum-language-servers-NOTICES.txt"
printf 'zip' > "$C/ferrum-components-$V-linux-x86_64.zip"
LSP=(ferrum-lsp-taplo-0.0.1-linux-x86_64 ferrum-lsp-taplo-0.0.1-windows-x86_64.exe ferrum-lsp-ty-9.8.7-macos-aarch64)
for f in "${LSP[@]}"; do printf 'program %s' "$f" > "$C/$f"; done
bash "$REPO/scripts/components-manifest.sh" "$V" "$C" > "$C/components.tsv"
: > "$C/.ferrum-components"
[ "$(wc -l < "$C/components.tsv")" = 10 ] || fail "the stand-in list should have 10 lines"
# the Windows directory: the same server, font and language server lines, the four DLLs, its zip
cp "$C/ferrum-server-$V-x86_64" "$C/ferrum-server-$V-aarch64" "$C/SymbolsNerdFontMono-Regular.ttf" "$T/dlls"/*.dll "$W/"
printf 'windows zip' > "$W/ferrum-components-$V-windows-x86_64.zip"
{ grep -v '^grammars-' "$C/components.tsv"; bash "$REPO/scripts/components-manifest.sh" "$V" "$T/dlls"; } > "$W/components.tsv"
for f in "ferrum-$V-x86_64.tar.gz" "ferrum_${V}_amd64.deb" "ferrum-symbols-font_${V}_all.deb" "ferrum-server_${V}_amd64.deb" "ferrum-grammars_${V}_amd64.deb"; do printf 'linux %s' "$f" > "$P/linux/$f"; done
for f in "ferrum-$V-windows-x86_64.msi" "ferrum-$V-windows-x86_64.zip"; do printf 'windows %s' "$f" > "$P/windows/$f"; done
for f in "ferrum-$V-macos-arm64.dmg" "ferrum-$V-macos-arm64.zip"; do printf 'macos %s' "$f" > "$P/macos/$f"; done

# fresh_gh: an answer directory for a repository whose shared release exists and is empty, with
# no release and no tag of this version.
fresh_gh() {
  rm -rf "$T/gh"; mkdir -p "$T/gh/dl"
  export FAKE_GH="$T/gh"
  : > "$FAKE_GH/log"
  echo '{"id": 77, "draft": false, "tag_name": "language-servers"}' > "$FAKE_GH/lsp-release.json"
  echo '[]' > "$FAKE_GH/lsp-assets.json"
  echo '[{"id": 1, "tag_name": "v0.0.1", "draft": false, "assets": []}]' > "$FAKE_GH/releases.json"
}
asset() { # <name> <digest or null> [<file the size is taken from>]
  local from="${3:-$C/$1}" d="null"
  [ "$2" = null ] || d="\"sha256:$2\""
  printf '{"name": "%s", "size": %s, "digest": %s, "state": "uploaded"}' "$1" "$(wc -c < "$from" | tr -d ' ')" "$d"
}
N=0
RUN() { # [extra arguments]: one run into a new --out directory
  N=$((N + 1)); O="$T/out$N"
  bash "$REPO/scripts/draft-release.sh" --repo example/ferrum --commit "$COMMIT" --components "$C" --windows-components "$W" \
    --packages "$P/linux" --packages "$P/windows" --packages "$P/macos" --out "$O" --notes-dir "$NOTES" "$@"
}
# the stand-in notes: a frame with both marks, and what is new in this version
NOTES="$T/notes"; mkdir "$NOTES"
printf 'Ferrum {{VERSION}}\n\n{{WHATS_NEW}}\n\nfile ferrum-{{VERSION}}-x86_64.tar.gz\n' > "$NOTES/frame.md"
printf -- '- a new thing\n- $HOME and `code` stay as written\n\n' > "$NOTES/$V.md"
writes() { grep -c -E '^release (upload|create) ' "$FAKE_GH/log" || true; }

# 1. --dry-run: the lists and SHA256SUMS.txt, and not one call that writes
fresh_gh
RUN --dry-run > "$T/dry.out" 2>&1 || { cat "$T/dry.out" >&2; fail "--dry-run"; }
[ "$(writes)" = 0 ] || fail "--dry-run called gh to upload or create"
[ "$(wc -l < "$O/SHA256SUMS.txt")" = 24 ] || fail "SHA256SUMS.txt should name the 24 files of a release"
( cd "$O" && sha256sum -c --quiet SHA256SUMS.txt ) || fail "SHA256SUMS.txt does not describe the collected files"
[ "$(ls "$O" | wc -l)" = 25 ] || fail "the collected files are not the 24 files and SHA256SUMS.txt"
if ls "$O" | grep -q '^ferrum-lsp-'; then fail "a language server file was collected for the version's release"; fi
grep -q "^release language-servers: 3 new file(s): ${LSP[*]}\$" "$T/dry.out" || { cat "$T/dry.out" >&2; fail "--dry-run does not list the three new language server files"; }
grep -q "^release v$V (a new draft, commit $COMMIT, the tag is created when the draft is published):" "$T/dry.out" || fail "--dry-run does not say a new draft would be created"
grep -q 'nothing was uploaded and no release was created' "$T/dry.out" || fail "--dry-run does not say that it wrote nothing"
pass "--dry-run: the 24 files, SHA256SUMS.txt, both lists, and no call that writes"

# 2. a first run: the new language servers go to their release without --clobber, then a draft is created
fresh_gh
RUN > "$T/run.out" 2>&1 || { cat "$T/run.out" >&2; fail "a first run"; }
[ "$(writes)" = 2 ] || fail "a first run should upload once and create once"
UP="$(grep -n '^release upload language-servers ' "$FAKE_GH/log")" || fail "no upload to the release language-servers"
CR="$(grep -n "^release create v$V " "$FAKE_GH/log")" || fail "no draft was created"
[ "${UP%%:*}" -lt "${CR%%:*}" ] || fail "the draft was created before the language servers were uploaded"
case "$UP" in *--clobber*) fail "the upload to the release language-servers may replace a file (--clobber)";; esac
for f in "${LSP[@]}"; do case "$UP" in *"$C/$f"*) ;; *) fail "the upload to the release language-servers lacks $f";; esac; done
case "$CR" in *" --draft --target $COMMIT "*) ;; *) fail "the release was not created as a draft of the commit: $CR";; esac
case "$CR" in *"$O/SHA256SUMS.txt"*"ferrum-lsp-"*|*"ferrum-lsp-"*"$O/SHA256SUMS.txt"*) fail "the draft was given a language server file";; esac
case "$CR" in *"$O/ferrum-$V-macos-arm64.dmg"*) ;; *) fail "the draft lacks the macOS disk image";; esac
if grep -q -- '--prerelease\|--latest\|release edit' "$FAKE_GH/log"; then fail "the run did more than create a draft"; fi
grep -q 'It is NOT published' "$T/run.out" || fail "the run does not say that the draft is not published"
case "$CR" in *" --notes-file "*) ;; *) fail "the draft was created without its notes";; esac
printf 'Ferrum %s\n\n- a new thing\n- $HOME and `code` stay as written\n\nfile ferrum-%s-x86_64.tar.gz\n' "$V" "$V" > "$T/notes.want"
cmp -s "$T/notes.want" "$FAKE_GH/notes" || { diff "$T/notes.want" "$FAKE_GH/notes" >&2 || true; fail "the draft's notes are not the frame with this version and what is new in it"; }
pass "a first run: the language servers first and never replaced, then a draft of the commit; nothing is published"

# 3. the shared release holds two of the three: one with its SHA-256 reported, one without (downloaded
#    and hashed); only the third is uploaded
fresh_gh
printf '[%s, %s, %s]' "$(asset "${LSP[0]}" "$(sha "$C/${LSP[0]}")")" "$(asset "${LSP[1]}" null)" \
  '{"name": "ferrum-language-servers-NOTICES.txt", "size": 3, "digest": null, "state": "uploaded"}' > "$FAKE_GH/lsp-assets.json"
cp "$C/${LSP[1]}" "$FAKE_GH/dl/"
RUN > "$T/run.out" 2>&1 || { cat "$T/run.out" >&2; fail "a run with a part of the language servers published"; }
[ "$(grep -c '^release download ' "$FAKE_GH/log")" = 1 ] || fail "exactly the file without a reported SHA-256 is downloaded"
UP="$(grep '^release upload language-servers ' "$FAKE_GH/log")"
case "$UP" in *"${LSP[0]}"*|*"${LSP[1]}"*) fail "a published language server file is uploaded again";; esac
case "$UP" in *"$C/${LSP[2]}"*) ;; *) fail "the one new language server file is not uploaded";; esac
# all three are there: no upload to the shared release at all
printf '[%s, %s, %s]' "$(asset "${LSP[0]}" "$(sha "$C/${LSP[0]}")")" "$(asset "${LSP[1]}" "$(sha "$C/${LSP[1]}")")" "$(asset "${LSP[2]}" "$(sha "$C/${LSP[2]}")")" > "$FAKE_GH/lsp-assets.json"
: > "$FAKE_GH/log"
RUN > "$T/run.out" 2>&1 || { cat "$T/run.out" >&2; fail "a run with every language server published"; }
if grep -q '^release upload language-servers' "$FAKE_GH/log"; then fail "an upload to the release language-servers although it holds everything"; fi
grep -q '^release language-servers: nothing to upload' "$T/run.out" || fail "the run does not say that the shared release holds everything"
pass "only the language server files the shared release lacks are uploaded; a file without a reported SHA-256 is downloaded and hashed"

# 4. a published language server file with other bytes stops the run before anything is written
fresh_gh
printf '[%s]' "$(asset "${LSP[0]}" "$(printf 'other' | sha256sum | cut -d' ' -f1)")" > "$FAKE_GH/lsp-assets.json"
expect_fail "already holds ${LSP[0]} with another hash" RUN
[ "$(writes)" = 0 ] || fail "a changed published file did not stop the run before a write"
fresh_gh
printf 'other bytes' > "$FAKE_GH/dl/${LSP[1]}"
printf '[%s]' "$(asset "${LSP[1]}" null "$FAKE_GH/dl/${LSP[1]}")" > "$FAKE_GH/lsp-assets.json"
expect_fail "already holds ${LSP[1]} with another hash" RUN
[ "$(writes)" = 0 ] || fail "a changed published file (hashed after download) did not stop the run before a write"
fresh_gh
printf '[{"name": "%s", "size": 1, "digest": null, "state": "starter"}]' "${LSP[0]}" > "$FAKE_GH/lsp-assets.json"
expect_fail "an upload that did not finish" RUN
pass "a published language server file with other bytes, or a half upload, stops the run and nothing is written"

# 5. the shared release is missing or a draft: it is never created here
fresh_gh; rm "$FAKE_GH/lsp-release.json"
expect_fail "the release language-servers does not exist" RUN
grep -qF "created by hand" "$T/xout" || fail "a missing shared release does not say that it is created by hand"
[ "$(writes)" = 0 ] || fail "a missing shared release did not stop the run before a write"
fresh_gh; echo '{"id": 77, "draft": true}' > "$FAKE_GH/lsp-release.json"
expect_fail "the release language-servers is a draft" RUN
pass "a missing or unpublished release of the language servers stops the run"

# 6. the version's release: a published one is never touched; a draft gets its files replaced
fresh_gh
printf '[{"id": 5, "tag_name": "v%s", "draft": false, "assets": []}]' "$V" > "$FAKE_GH/releases.json"
expect_fail "the release v$V is already PUBLISHED" RUN
[ "$(writes)" = 0 ] || fail "a published release did not stop the run before a write (the language servers included)"
printf '[{"id": 5, "tag_name": "v%s", "draft": true, "assets": []}][{"id": 6, "tag_name": "v%s", "draft": false, "assets": []}]' "$V" "$V" > "$FAKE_GH/releases.json"
expect_fail "the release v$V is already PUBLISHED" RUN
fresh_gh
printf '[{"id": 5, "tag_name": "v%s", "draft": true, "assets": [{"name": "SHA256SUMS.txt"}, {"name": "ferrum-%s-x86_64.tar.gz"}]}]' "$V" "$V" > "$FAKE_GH/releases.json"
RUN > "$T/run.out" 2>&1 || { cat "$T/run.out" >&2; fail "a run into an existing draft"; }
if grep -q '^release create ' "$FAKE_GH/log"; then fail "a second draft was created beside the existing one"; fi
grep -q "^release upload v$V --repo example/ferrum --clobber -- " "$FAKE_GH/log" || fail "the files of the existing draft were not replaced"
if grep -q -e '^release edit' -e '--notes' "$FAKE_GH/log"; then fail "the notes of an existing draft were touched"; fi
grep -q '^notes: the draft keeps the notes it has$' "$T/run.out" || fail "the run does not say that an existing draft keeps its notes"
printf '[{"id": 5, "tag_name": "v%s", "draft": true, "assets": [{"name": "ferrum-0.0.1-x86_64.tar.gz"}]}]' "$V" > "$FAKE_GH/releases.json"
: > "$FAKE_GH/log"
expect_fail "holds files this build does not have: ferrum-0.0.1-x86_64.tar.gz" RUN
[ "$(writes)" = 0 ] || fail "a draft with a stray file did not stop the run before a write"
printf '[{"id": 5, "tag_name": "v%s", "draft": true, "assets": []}, {"id": 6, "tag_name": "v%s", "draft": true, "assets": []}]' "$V" "$V" > "$FAKE_GH/releases.json"
expect_fail "several draft releases named v$V" RUN
pass "a published release is refused untouched; one draft is refilled; a stray file or a second draft stops the run"

# 7. the tag: it may exist only for the commit the packages were built from
fresh_gh
printf '{"object": {"type": "commit", "sha": "%s"}}' "$COMMIT" > "$FAKE_GH/tagref.json"
RUN --dry-run > "$T/dry.out" 2>&1 || { cat "$T/dry.out" >&2; fail "a tag of the built commit"; }
grep -q 'the tag exists' "$T/dry.out" || fail "the run does not say that the tag exists"
printf '{"object": {"type": "tag", "sha": "%s"}}' "$OTHER_COMMIT" > "$FAKE_GH/tagref.json"
printf '{"object": {"type": "commit", "sha": "%s"}}' "$COMMIT" > "$FAKE_GH/tagobj.json"
RUN --dry-run > /dev/null 2>&1 || fail "an annotated tag of the built commit"
printf '{"object": {"type": "commit", "sha": "%s"}}' "$OTHER_COMMIT" > "$FAKE_GH/tagref.json"
expect_fail "the tag v$V names the commit $OTHER_COMMIT" RUN
[ "$(writes)" = 0 ] || fail "a tag of another commit did not stop the run before a write"
pass "a tag of the version must name the built commit"

# 8. the files: none missing, none stray, none changed since the list was written
fresh_gh
mv "$P/macos/ferrum-$V-macos-arm64.dmg" "$T/"
expect_fail "Missing: ferrum-$V-macos-arm64.dmg" RUN
mv "$T/ferrum-$V-macos-arm64.dmg" "$P/macos/"
# --without-macos: the 22 other files, notes that say the macOS package follows, and a macOS file is a stray
expect_fail "Not part of a release: ferrum-$V-macos-arm64.dmg" RUN --without-macos
mv "$P/macos" "$T/macos-aside"; mkdir "$T/none"; NOTES_BEFORE="$NOTES"
NOTES="$T/notes-macos"; mkdir "$NOTES"; cp "$NOTES_BEFORE/$V.md" "$NOTES/"
printf '{{WHATS_NEW}}\n\n| **macOS** 11 | `ferrum-{{VERSION}}-macos-arm64.dmg` | Open. |\n| | `ferrum-{{VERSION}}-macos-arm64.zip` | Zipped. |\n| **Linux** | x | y |\n' > "$NOTES/frame.md"
fresh_gh; O="$T/out-without-macos"
bash "$REPO/scripts/draft-release.sh" --repo example/ferrum --commit "$COMMIT" --components "$C" --windows-components "$W" \
  --packages "$P/linux" --packages "$P/windows" --out "$O" --notes-dir "$NOTES" --without-macos > "$T/run.out" 2>&1 || { cat "$T/run.out" >&2; fail "--without-macos"; }
[ "$(wc -l < "$O/SHA256SUMS.txt")" = 22 ] || fail "--without-macos should collect 22 files"
grep -q "The package of $V follows" "$FAKE_GH/notes" && ! grep -q 'macos-arm64' "$FAKE_GH/notes" && grep -q '^| \*\*Linux' "$FAKE_GH/notes" || { cat "$FAKE_GH/notes" >&2; fail "the notes do not say that the macOS package follows"; }
mv "$T/macos-aside" "$P/macos"; NOTES="$NOTES_BEFORE"; fresh_gh
pass "--without-macos: 22 files and notes that say the macOS package follows"
printf 'x' > "$P/linux/notes.txt"
expect_fail "Not part of a release: notes.txt" RUN
rm "$P/linux/notes.txt"
cp "$P/linux/ferrum_${V}_amd64.deb" "$P/macos/"
expect_fail "two files are named ferrum_${V}_amd64.deb" RUN
rm "$P/macos/ferrum_${V}_amd64.deb"
cp "$W/components.tsv" "$T/win.tsv"
sed "1s/[0-9a-f]\{64\}\$/$(printf 'another server' | sha256sum | cut -d' ' -f1)/" "$T/win.tsv" > "$W/components.tsv"
expect_fail "does not hold the files its list describes" RUN
cp "$T/win.tsv" "$W/components.tsv"
grep -v '^lsp-ty-' "$T/win.tsv" > "$W/components.tsv"
expect_fail "the Windows build was not made from these components" RUN
cp "$T/win.tsv" "$W/components.tsv"
printf 'changed' > "$C/SymbolsNerdFontMono-Regular.ttf"
expect_fail "is not a complete components directory" RUN
printf 'font' > "$C/SymbolsNerdFontMono-Regular.ttf"
[ "$(writes)" = 0 ] || fail "a wrong set of files did not stop the run before a write"
mkdir "$T/used"; : > "$T/used/file"
expect_fail "is not an empty directory" bash "$REPO/scripts/draft-release.sh" --repo example/ferrum --commit "$COMMIT" --components "$C" --windows-components "$W" --packages "$P/linux" --out "$T/used"
expect_fail "is not a full commit SHA" bash "$REPO/scripts/draft-release.sh" --repo example/ferrum --commit abc --components "$C" --windows-components "$W" --packages "$P/linux" --out "$T/o"
expect_fail "is not OWNER/NAME" bash "$REPO/scripts/draft-release.sh" --repo 'x y' --commit "$COMMIT" --components "$C" --windows-components "$W" --packages "$P/linux" --out "$T/o"
RUN --dry-run > /dev/null 2>&1 || fail "the stand-in build no longer passes after the checks above"
pass "a missing package, a stray or doubled file, a changed component and a Windows list of other components stop the run"

# 9. a write that fails is an error of the run
fresh_gh; : > "$FAKE_GH/fail-writes"
expect_fail "the upload to the release language-servers failed" RUN
if grep -q '^release create ' "$FAKE_GH/log"; then fail "the draft was created although the language servers could not be uploaded"; fi
pass "a failed upload of the language servers stops the run before the draft"

# 10. the notes: a version without them stops the run before anything is read; an existing draft keeps its own
fresh_gh
mv "$NOTES/$V.md" "$NOTES/kept.md"
expect_fail "$NOTES/$V.md is missing" RUN
[ ! -s "$FAKE_GH/log" ] || fail "a run without notes called gh"
: > "$NOTES/$V.md"
expect_fail "holds no text" RUN
printf 'new {{VERSION}}\n' > "$NOTES/$V.md"
expect_fail "those marks belong to the frame only" RUN
mv "$NOTES/kept.md" "$NOTES/$V.md"
printf 'no mark here\n' > "$NOTES/frame.md"
expect_fail "must hold the line {{WHATS_NEW}} exactly once" RUN
printf 'Ferrum {{VERSION}}\n\n{{WHATS_NEW}}\n\nfile ferrum-{{VERSION}}-x86_64.tar.gz\n' > "$NOTES/frame.md"
[ ! -s "$FAKE_GH/log" ] || fail "a run with unusable notes called gh"
expect_fail "is not a version" bash "$REPO/scripts/release-notes.sh" --version 1.2 --dir "$NOTES"
bash "$REPO/scripts/release-notes.sh" --version "$V" --dir "$NOTES" > "$T/notes.printed" || fail "release-notes.sh"
cmp -s "$T/notes.want" "$T/notes.printed" || fail "release-notes.sh prints other notes than the draft was given"
# the notes kept in the repository: every <version>.md goes through the frame, and no mark is left
for f in "$REPO"/packaging/release-notes/[0-9]*.md; do
  [ -e "$f" ] || continue
  v="$(basename "$f" .md)"
  bash "$REPO/scripts/release-notes.sh" --version "$v" > "$T/real.notes" || fail "the notes of $v in packaging/release-notes"
  grep -q "ferrum-$v-windows-x86_64.msi" "$T/real.notes" || fail "the notes of $v do not name its Windows installer"
done
pass "notes: required before anything is read, put together from the frame, marks only in the frame"
echo "all checks passed"
