#!/usr/bin/env bash
# Collect the files of a release, write SHA256SUMS.txt and put them into a DRAFT release on GitHub.
#
# Usage: scripts/draft-release.sh --components DIR --windows-components DIR --packages DIR...
#                                 --out DIR [--repo OWNER/NAME] [--commit SHA] [--notes-dir DIR]
#                                 [--without-macos] [--dry-run]
#   --components DIR    the complete output of scripts/release-components.sh (Linux): the servers,
#                       the font, the grammar libraries, the notices, the offline zip and every
#                       language server file
#   --windows-components DIR
#                       dist\components of build-windows.ps1 -Package: its components.tsv, the four
#                       grammar DLLs and the Windows offline zip
#   --packages DIR      a directory of finished packages, every file directly in it is a release
#                       file (the tar.gz and the .debs; the MSI and the portable zip; the macOS
#                       .dmg and .zip). Repeat it for each directory.
#   --out DIR           where the files of the version's release are collected, with
#                       SHA256SUMS.txt. Must not exist yet or be empty.
#   --repo OWNER/NAME   the repository (default: $GITHUB_REPOSITORY)
#   --commit SHA        the commit the packages were built from (default: HEAD of this checkout).
#                       A new draft is created for it; an existing tag v<version> must name it.
#   --notes-dir DIR     where the release notes are kept (default <repo>/packaging/release-notes):
#                       <version>.md, what is new in this version, and frame.md, the parts every
#                       release has (scripts/release-notes.sh puts them together)
#   --without-macos     the macOS package is built elsewhere and follows: the two macOS files are
#                       not expected (and not taken), and the notes of a new draft say so
#   --dry-run           do everything that only reads (the checks below, the two releases' state,
#                       the lists) and print what would be uploaded; upload and create nothing.
#
# What is checked before anything is uploaded:
#   - the notes of this version exist (scripts/release-notes.sh): a release is never drafted
#     without them. This is the first check, before any file is looked at;
#   - both components directories hold the files their lists describe
#     (scripts/check-components-dir.sh), and the Windows list has the same server, font and
#     language server lines as the Linux one;
#   - the collected files are exactly the files a release consists of (the list is in this
#     script: a release can neither omit a package nor carry a stray file);
#   - the release of the language servers (the tag LSP_RELEASE_TAG of
#     crates/ferrum-components/src/rules.rs) exists and is published. It is created by hand, once;
#     this script never creates it. Its files are compared with this build's by name
#     (scripts/release-components.sh --upload-lists): a file that is there with the same SHA-256
#     is not uploaded again, and a file that is there with OTHER bytes stops the run: a published
#     language server file is never replaced. The SHA-256 of a published file is the one GitHub
#     reports; when it reports none the file is downloaded and hashed;
#   - the release v<version>: when it is already PUBLISHED the run stops and touches nothing.
#     When a draft exists, its files are replaced by this build's (a draft holding a file this
#     build does not have stops the run) and its notes are left as they are: they may have been
#     edited on GitHub. Otherwise a new draft is created, with the notes of this version.
# Then the new language server files are uploaded to their release, and after that the draft is
# written. A draft is never published here: look it over on GitHub and publish it by hand.
# Needs gh (signed in, or GH_TOKEN, with write access to the repository's contents), python3,
# sha256sum. The version comes from crates/ferrum/Cargo.toml.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
die() { echo "draft-release: $*" >&2; exit 1; }
need_arg() { [ "$1" -ge 2 ] || die "$2 needs a value"; }

COMPONENTS=""
WIN_COMPONENTS=""
PACKAGES=()
OUT=""
GH_REPO_NAME="${GITHUB_REPOSITORY:-}"
COMMIT=""
NOTES_DIR="$REPO/packaging/release-notes"
DRY=0
MACOS=1
while [ $# -gt 0 ]; do
  case "$1" in
    --components) need_arg $# "$1"; COMPONENTS="$2"; shift 2;;
    --windows-components) need_arg $# "$1"; WIN_COMPONENTS="$2"; shift 2;;
    --packages) need_arg $# "$1"; PACKAGES+=("$2"); shift 2;;
    --out) need_arg $# "$1"; OUT="$2"; shift 2;;
    --repo) need_arg $# "$1"; GH_REPO_NAME="$2"; shift 2;;
    --commit) need_arg $# "$1"; COMMIT="$2"; shift 2;;
    --notes-dir) need_arg $# "$1"; NOTES_DIR="$2"; shift 2;;
    --without-macos) MACOS=0; shift;;
    --dry-run) DRY=1; shift;;
    -h|--help) sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0;;
    *) die "unknown argument: $1 (see --help)";;
  esac
done
[ -n "$COMPONENTS" ] && [ -d "$COMPONENTS" ] || die "--components: pass the directory scripts/release-components.sh wrote"
[ -n "$WIN_COMPONENTS" ] && [ -d "$WIN_COMPONENTS" ] || die "--windows-components: pass dist\\components of the Windows build"
[ "${#PACKAGES[@]}" -gt 0 ] || die "--packages: pass the directories of the finished packages"
for d in "${PACKAGES[@]}"; do [ -d "$d" ] || die "--packages: $d is not a directory"; done
[ -n "$OUT" ] || die "--out: pass the directory the release files are collected in"
[[ "$GH_REPO_NAME" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]] || die "--repo: '$GH_REPO_NAME' is not OWNER/NAME"
[ -n "$COMMIT" ] || COMMIT="$(git -C "$REPO" rev-parse HEAD 2>/dev/null)" || die "--commit: pass the commit the packages were built from"
[[ "$COMMIT" =~ ^[0-9a-f]{40}$ ]] || die "--commit: '$COMMIT' is not a full commit SHA"
for tool in gh python3 sha256sum; do
  command -v "$tool" >/dev/null 2>&1 || die "'$tool' is not installed"
done

VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$REPO/crates/ferrum/Cargo.toml" | head -1)"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "no version (x.y.z) in crates/ferrum/Cargo.toml"
TAG="v$VERSION"
LSP_TAG="$(sed -n 's/^pub const LSP_RELEASE_TAG: &str = "\(.*\)";$/\1/p' "$REPO/crates/ferrum-components/src/rules.rs")"
[[ "$LSP_TAG" =~ ^[a-z0-9-]+$ ]] || die "LSP_RELEASE_TAG not found in crates/ferrum-components/src/rules.rs"

if [ -e "$OUT" ]; then
  { [ -d "$OUT" ] && [ -z "$(ls -A "$OUT")" ]; } || die "--out: $OUT exists and is not an empty directory"
fi
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd -P)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ferrum-draft-release.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# ---- the notes: first, so that a release without them stops before anything else -----------------------
bash "$REPO/scripts/release-notes.sh" --version "$VERSION" --dir "$NOTES_DIR" --out "$WORK/notes.md" \
  || die "the release $TAG has no notes (see above). Nothing was read or uploaded."
if [ "$MACOS" = 0 ]; then
  # the table's two macOS lines become one that says where to look meanwhile
  sed -i -e "/^| | \`ferrum-$VERSION-macos-arm64\.zip\`/d" \
    -e "s#^| \*\*macOS\*\*.*#| **macOS** 11 or later (Apple silicon) | not here yet | The package of $VERSION follows. Until then: [the earlier releases](https://github.com/$GH_REPO_NAME/releases). |#" "$WORK/notes.md"
fi

# gh_api OUTFILE ARGS...: 0 = written, 4 = the thing does not exist (HTTP 404), 1 = any other failure.
gh_api() {
  local out="$1"; shift
  if gh api "$@" > "$out" 2> "$WORK/gh.err"; then return 0; fi
  if grep -q 'HTTP 404' "$WORK/gh.err"; then return 4; fi
  cat "$WORK/gh.err" >&2
  return 1
}

# ---- the two components directories ---------------------------------------------------------------
echo "==> checking the components"
bash "$REPO/scripts/check-components-dir.sh" "$COMPONENTS" || die "$COMPONENTS is not a complete components directory (see above)"
bash "$REPO/scripts/check-components-dir.sh" --without-language-servers "$WIN_COMPONENTS" || die "$WIN_COMPONENTS does not hold the files its list describes (see above)"
[ -f "$COMPONENTS/.ferrum-components" ] || die "$COMPONENTS is not an output of scripts/release-components.sh (no .ferrum-components marker)"
grep -v '^grammars-' "$COMPONENTS/components.tsv" > "$WORK/shared-linux.tsv" || true
grep -v '^grammars-' "$WIN_COMPONENTS/components.tsv" > "$WORK/shared-windows.tsv" || true
[ -s "$WORK/shared-linux.tsv" ] || die "$COMPONENTS/components.tsv has no server, font or language server line"
cmp -s "$WORK/shared-linux.tsv" "$WORK/shared-windows.tsv" \
  || die "the Windows build was not made from these components: the server, font and language server lines of $WIN_COMPONENTS/components.tsv differ from those of $COMPONENTS/components.tsv"
GROUPS_=(web systems scripting data)
for g in "${GROUPS_[@]}"; do
  [ "$(awk -F'\t' -v id="grammars-$g" '$1 == id { print $2 }' "$COMPONENTS/components.tsv")" = "ferrum-grammars-$g-$VERSION-linux-x86_64.so" ] \
    || die "$COMPONENTS/components.tsv has no grammars-$g line for ferrum-grammars-$g-$VERSION-linux-x86_64.so"
  [ "$(awk -F'\t' -v id="grammars-$g" '$1 == id { print $2 }' "$WIN_COMPONENTS/components.tsv")" = "ferrum-grammars-$g-$VERSION-windows-x86_64.dll" ] \
    || die "$WIN_COMPONENTS/components.tsv has no grammars-$g line for ferrum-grammars-$g-$VERSION-windows-x86_64.dll"
done

# ---- the release of the language servers: what it holds ---------------------------------------------
echo "==> the release $LSP_TAG of $GH_REPO_NAME"
rc=0; gh_api "$WORK/lsp-release.json" "repos/$GH_REPO_NAME/releases/tags/$LSP_TAG" || rc=$?
[ "$rc" != 4 ] || die "the release $LSP_TAG does not exist in $GH_REPO_NAME. It is created by hand, once (every version of Ferrum downloads its language servers from it); this script never creates it."
[ "$rc" = 0 ] || die "could not read the release $LSP_TAG (see above)"
LSP_ID="$(python3 -I -c '
import json, sys
r = json.load(open(sys.argv[1]))
if r.get("draft"):
    sys.exit("draft")
print(int(r["id"]))' "$WORK/lsp-release.json" 2> "$WORK/py.err")" \
  || die "the release $LSP_TAG is a draft ($(cat "$WORK/py.err")): Ferrum can download nothing from it. Publish it by hand first."
gh_api "$WORK/lsp-assets.json" --paginate "repos/$GH_REPO_NAME/releases/$LSP_ID/assets?per_page=100" || die "could not list the files of the release $LSP_TAG (see above)"
# One line per published file that this build also has: "<sha256 or ->  <size>  <name>". A file of
# the release that this build does not have is of no interest here.
python3 -I -c '
import json, os, re, sys
text = open(sys.argv[1]).read()
dec, pos, assets = json.JSONDecoder(), 0, []
while pos < len(text):                      # --paginate writes one JSON array per page
    while pos < len(text) and text[pos].isspace():
        pos += 1
    if pos >= len(text):
        break
    page, pos = dec.raw_decode(text, pos)
    assets.extend(page)
seen = set()
for a in assets:
    name = a["name"]
    if not re.fullmatch(r"ferrum-lsp-[A-Za-z0-9._+-]+", name):
        continue
    if name in seen:
        sys.exit("the release lists %s twice" % name)
    seen.add(name)
    if a.get("state") != "uploaded":
        sys.exit("%s is in the release in the state %r (an upload that did not finish): remove it by hand and run again" % (name, a.get("state")))
    if not os.path.isfile(os.path.join(sys.argv[2], name)):
        continue
    digest = a.get("digest") or ""
    m = re.fullmatch(r"sha256:([0-9a-f]{64})", digest)
    print("%s  %d  %s" % (m.group(1) if m else "-", int(a["size"]), name))
' "$WORK/lsp-assets.json" "$COMPONENTS" > "$WORK/lsp-have.txt" 2> "$WORK/py.err" || die "the files of the release $LSP_TAG: $(cat "$WORK/py.err")"
: > "$WORK/shared-list.txt"
while read -r sha size name; do
  if [ "$sha" = "-" ]; then
    # GitHub reported no SHA-256 for it: the published bytes are fetched and hashed.
    echo "    $name: no SHA-256 reported, downloading it to compare"
    rm -rf "$WORK/dl"; mkdir "$WORK/dl"
    gh release download "$LSP_TAG" --repo "$GH_REPO_NAME" --pattern "$name" --dir "$WORK/dl" > /dev/null || die "could not download $name from the release $LSP_TAG"
    [ -f "$WORK/dl/$name" ] || die "the download of $name from the release $LSP_TAG wrote no such file"
    [ "$(wc -c < "$WORK/dl/$name" | tr -d ' ')" = "$size" ] || die "the download of $name from the release $LSP_TAG has not the $size bytes the release lists"
    sha="$(sha256sum "$WORK/dl/$name" | cut -d' ' -f1)"
    rm -rf "$WORK/dl"
  fi
  printf '%s  %s\n' "$sha" "$name" >> "$WORK/shared-list.txt"
done < "$WORK/lsp-have.txt"

# The rule itself (same name and same hash: not uploaded; same name and other bytes: stop) is that of
# release-components.sh, which also names the files of the version's release.
bash "$REPO/scripts/release-components.sh" --upload-lists "$COMPONENTS" --shared-release-files "$WORK/shared-list.txt" > "$WORK/lists.txt" \
  || die "the language server files of this build do not agree with the release $LSP_TAG (see above). Nothing was uploaded."
PER_PREFIX="upload exactly these files to the release $TAG: "
SHARED_PREFIX="upload exactly these files to the release $LSP_TAG (shared by every version; never replace a file that is there): "
[ "$(grep -c -F -- "$PER_PREFIX" "$WORK/lists.txt")" = 1 ] || die "release-components.sh --upload-lists printed no list for the release $TAG (is $COMPONENTS of another version?)"
read -r -a COMPONENT_FILES <<< "$(grep -F -- "$PER_PREFIX" "$WORK/lists.txt" | sed 's/^[^:]*: //')"
NEW_SHARED=()
if grep -q "^upload nothing to the release $LSP_TAG: " "$WORK/lists.txt"; then
  :
elif [ "$(grep -c -F -- "$SHARED_PREFIX" "$WORK/lists.txt")" = 1 ]; then
  read -r -a NEW_SHARED <<< "$(grep -F -- "$SHARED_PREFIX" "$WORK/lists.txt" | sed 's/^[^:]*: //')"
  [ "${#NEW_SHARED[@]}" -gt 0 ] || die "release-components.sh --upload-lists printed an empty list for the release $LSP_TAG"
else
  die "release-components.sh --upload-lists printed no list for the release $LSP_TAG"
fi
for f in "${NEW_SHARED[@]+"${NEW_SHARED[@]}"}"; do
  [[ "$f" =~ ^ferrum-lsp-[A-Za-z0-9._+-]+$ ]] && [ -f "$COMPONENTS/$f" ] || die "the upload list of the release $LSP_TAG names '$f', which is not a language server file of $COMPONENTS"
done

# ---- the files of the version's release ---------------------------------------------------------------
echo "==> collecting the files of the release $TAG"
take() { # <file>: into $OUT under its own name; a name that is already there is an error
  local name; name="$(basename "$1")"
  { [ -f "$1" ] && [ ! -L "$1" ]; } || die "$1 is not a regular file"
  [ ! -e "$OUT/$name" ] || die "two files are named $name"
  cp "$1" "$OUT/$name"
}
for f in "${COMPONENT_FILES[@]}"; do take "$COMPONENTS/$f"; done
for g in "${GROUPS_[@]}"; do take "$WIN_COMPONENTS/ferrum-grammars-$g-$VERSION-windows-x86_64.dll"; done
take "$WIN_COMPONENTS/ferrum-components-$VERSION-windows-x86_64.zip"
for d in "${PACKAGES[@]}"; do
  for f in "$d"/*; do
    [ -e "$f" ] || die "--packages: $d is empty"
    take "$f"
  done
done
# The files a release consists of: the one place to extend.
EXPECTED=(
  "ferrum-$VERSION-x86_64.tar.gz" "ferrum_${VERSION}_amd64.deb" "ferrum-symbols-font_${VERSION}_all.deb"
  "ferrum-server_${VERSION}_amd64.deb" "ferrum-grammars_${VERSION}_amd64.deb"
  "ferrum-$VERSION-windows-x86_64.msi" "ferrum-$VERSION-windows-x86_64.zip"
  "ferrum-server-$VERSION-x86_64" "ferrum-server-$VERSION-aarch64" "SymbolsNerdFontMono-Regular.ttf"
  "ferrum-grammars-NOTICES.txt" "ferrum-language-servers-NOTICES.txt"
  "ferrum-components-$VERSION-linux-x86_64.zip" "ferrum-components-$VERSION-windows-x86_64.zip"
)
[ "$MACOS" = 0 ] || EXPECTED+=("ferrum-$VERSION-macos-arm64.dmg" "ferrum-$VERSION-macos-arm64.zip")
for g in "${GROUPS_[@]}"; do
  EXPECTED+=("ferrum-grammars-$g-$VERSION-linux-x86_64.so" "ferrum-grammars-$g-$VERSION-windows-x86_64.dll")
done
WANT="$(printf '%s\n' "${EXPECTED[@]}" | LC_ALL=C sort)"
GOT="$(cd "$OUT" && ls -A | LC_ALL=C sort)"
if [ "$WANT" != "$GOT" ]; then
  MISSING="$(comm -23 <(printf '%s\n' "$WANT") <(printf '%s\n' "$GOT") | tr '\n' ' ')"
  EXTRA="$(comm -13 <(printf '%s\n' "$WANT") <(printf '%s\n' "$GOT") | tr '\n' ' ')"
  die "the collected files are not those of a release.${MISSING:+ Missing: $MISSING}${EXTRA:+ Not part of a release: $EXTRA}"
fi
for f in "${EXPECTED[@]}"; do [ -s "$OUT/$f" ] || die "$f is empty"; done
( cd "$OUT" && printf '%s\n' "$WANT" | while IFS= read -r f; do sha256sum -- "$f"; done ) > "$WORK/SHA256SUMS.txt"
mv "$WORK/SHA256SUMS.txt" "$OUT/SHA256SUMS.txt"
RELEASE_FILES=()
while IFS= read -r f; do RELEASE_FILES+=("$OUT/$f"); done <<< "$WANT"
RELEASE_FILES+=("$OUT/SHA256SUMS.txt")

# ---- the release of the version: never a published one ------------------------------------------------
echo "==> the release $TAG of $GH_REPO_NAME"
gh_api "$WORK/releases.json" --paginate "repos/$GH_REPO_NAME/releases?per_page=100" || die "could not list the releases of $GH_REPO_NAME (see above)"
STATE="$(python3 -I -c '
import json, sys
text = open(sys.argv[1]).read()
dec, pos, rels = json.JSONDecoder(), 0, []
while pos < len(text):
    while pos < len(text) and text[pos].isspace():
        pos += 1
    if pos >= len(text):
        break
    page, pos = dec.raw_decode(text, pos)
    rels.extend(page)
mine = [r for r in rels if r.get("tag_name") == sys.argv[2]]
if any(not r.get("draft") for r in mine):
    print("published")
elif len(mine) > 1:
    print("several")
elif mine:
    print("draft")
    for a in mine[0].get("assets") or []:
        print(a["name"])
else:
    print("none")' "$WORK/releases.json" "$TAG")" || die "could not read the list of releases"
case "$(printf '%s\n' "$STATE" | head -1)" in
  published) die "the release $TAG is already PUBLISHED: nothing was changed. A published release is never touched; a new build gets a new version.";;
  several) die "there are several draft releases named $TAG: remove all but one by hand (or all of them) and run again";;
  draft)
    HAVE_DRAFT=1
    STRAY="$(comm -13 <(printf '%s\nSHA256SUMS.txt\n' "$WANT" | LC_ALL=C sort) <(printf '%s\n' "$STATE" | tail -n +2 | LC_ALL=C sort) | tr '\n' ' ')"
    [ -z "$STRAY" ] || die "the draft release $TAG holds files this build does not have: $STRAY. Remove them (or the draft) by hand and run again.";;
  none) HAVE_DRAFT=0;;
  *) die "could not read the state of the release $TAG";;
esac
# A tag of that name that names another commit: the draft would be published for the wrong sources.
rc=0; gh_api "$WORK/tagref.json" "repos/$GH_REPO_NAME/git/ref/tags/$TAG" || rc=$?
if [ "$rc" = 0 ]; then
  read -r ref_type ref_sha <<< "$(python3 -I -c 'import json, sys; o = json.load(open(sys.argv[1]))["object"]; print(o["type"], o["sha"])' "$WORK/tagref.json")"
  if [ "$ref_type" = tag ]; then
    gh_api "$WORK/tagobj.json" "repos/$GH_REPO_NAME/git/tags/$ref_sha" || die "could not read the tag $TAG"
    ref_sha="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["object"]["sha"])' "$WORK/tagobj.json")"
  fi
  [ "$ref_sha" = "$COMMIT" ] || die "the tag $TAG names the commit $ref_sha, but these packages were built from $COMMIT"
  TAG_EXISTS=1
elif [ "$rc" = 4 ]; then
  TAG_EXISTS=0
else
  die "could not read the tag $TAG (see above)"
fi

echo
echo "release $TAG ($([ "$HAVE_DRAFT" = 1 ] && echo "the existing draft: its files are replaced" || echo "a new draft"), commit $COMMIT, $([ "$TAG_EXISTS" = 1 ] && echo "the tag exists" || echo "the tag is created when the draft is published")):"
sed 's/^/  /' "$OUT/SHA256SUMS.txt"
if [ "${#NEW_SHARED[@]}" -gt 0 ]; then
  echo "release $LSP_TAG: ${#NEW_SHARED[@]} new file(s): ${NEW_SHARED[*]}"
else
  echo "release $LSP_TAG: nothing to upload, it holds every language server file of this build"
fi
if [ "$HAVE_DRAFT" = 1 ]; then
  echo "notes: the draft keeps the notes it has"
else
  echo "notes of the new draft:"
  sed 's/^/  | /' "$WORK/notes.md"
fi
if [ "$DRY" = 1 ]; then
  echo
  echo "--dry-run: nothing was uploaded and no release was created. The files are in $OUT"
  exit 0
fi

# ---- upload: the language servers first (the draft's editor downloads them), then the draft ------------
if [ "${#NEW_SHARED[@]}" -gt 0 ]; then
  echo "==> uploading ${#NEW_SHARED[@]} language server file(s) to the release $LSP_TAG"
  SHARED_PATHS=()
  for f in "${NEW_SHARED[@]}"; do SHARED_PATHS+=("$COMPONENTS/$f"); done
  # No --clobber: gh refuses a name that is already there, so nothing published is replaced.
  gh release upload "$LSP_TAG" --repo "$GH_REPO_NAME" -- "${SHARED_PATHS[@]}" || die "the upload to the release $LSP_TAG failed (see above); the release $TAG was not written"
fi
if [ "$HAVE_DRAFT" = 1 ]; then
  echo "==> replacing the files of the draft release $TAG"
  gh release upload "$TAG" --repo "$GH_REPO_NAME" --clobber -- "${RELEASE_FILES[@]}" || die "the upload to the draft release $TAG failed (see above)"
else
  echo "==> creating the draft release $TAG"
  gh release create "$TAG" --repo "$GH_REPO_NAME" --draft --target "$COMMIT" --title "Ferrum $VERSION" \
    --notes-file "$WORK/notes.md" -- "${RELEASE_FILES[@]}" \
    || die "creating the draft release $TAG failed (see above)"
fi
echo "the draft release $TAG holds ${#RELEASE_FILES[@]} files. It is NOT published: look it over on GitHub and publish it by hand."
