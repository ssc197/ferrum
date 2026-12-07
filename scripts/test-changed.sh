#!/usr/bin/env bash
# Runs only the test binaries that cover what changed (or one feature, or everything).
# The map from paths to tests is scripts/test-map.txt.
#
#   scripts/test-changed.sh [BASE] [--head REV] [--list] [--plain] [--feature NAME] [--all] [--only crate:test]
#                           [--jobs N] [--timeout SECS]
#   scripts/test-changed.sh --check-map
#   scripts/test-changed.sh --note [BASE]
#
# One `cargo test` per binary, each under `timeout`, with CARGO_TARGET_DIR inside the checkout and
# a PATH without ~/.local/bin, /mnt/ and any directory that holds a `claude` or `codex` (the real
# agent programs must never be found by a test). Never passes --ignored, never sets
# FERRUM_ALLOW_LIVE_AGENT, never runs the local-only binaries claude_live, codex_live, real_agents.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
MAP="${FERRUM_TEST_MAP:-$ROOT/scripts/test-map.txt}"   # the override is for trying the runner itself
KNOWN_FLAKY="$ROOT/scripts/known-flaky.txt"
TARGET="$ROOT/target"
STATE_DIR="$TARGET/test-changed"
# Belt and braces: these three are refused here even if the map were edited to select them.
FORBIDDEN=(claude_live codex_live real_agents)

ONLY=() BASE="" HEAD_REV="" MODE_LIST=0 PLAIN=0 FEATURE="" ALL=0 JOBS=1 TIMEOUT="${FERRUM_TEST_TIMEOUT:-1500}" CHECK=0 NOTE=0

die() { echo "test-changed: $*" >&2; exit 2; }
say() { if [ "$PLAIN" = 1 ]; then echo "$*" >&2; else echo "$*"; fi; }

while [ $# -gt 0 ]; do
  case "$1" in
    --list) MODE_LIST=1 ;;
    --plain) PLAIN=1; MODE_LIST=1 ;;
    --all) ALL=1 ;;
    --only) [ $# -ge 2 ] || die "--only needs crate:test-name"; ONLY+=("$2"); shift ;;
    --feature) [ $# -ge 2 ] || die "--feature needs a name"; FEATURE="$2"; shift ;;
    --jobs) [ $# -ge 2 ] || die "--jobs needs a number"; JOBS="$2"; shift ;;
    --timeout) [ $# -ge 2 ] || die "--timeout needs seconds"; TIMEOUT="$2"; shift ;;
    --head) [ $# -ge 2 ] || die "--head needs a revision"; HEAD_REV="$2"; shift ;;
    --check-map) CHECK=1 ;;
    --note) NOTE=1 ;;
    -h|--help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) die "unknown option $1" ;;
    *) [ -z "$BASE" ] || die "one BASE only"; BASE="$1" ;;
  esac
  shift
done
case "$JOBS" in ''|*[!0-9]*|0) die "--jobs needs a positive number" ;; esac

# ------------------------------------------------------------------ the workspace (what exists)
declare -A PKG_DIR=()        # package name -> crate directory
declare -A HAS_LIB=()        # package name -> 1
declare -A UNIT_EXISTS=()    # "pkg:name" or "pkg:lib" -> 1
UNIVERSE=()                  # every unit, in a stable order
discover() {
  local d name t n
  for d in crates/*/; do
    d="${d%/}"
    [ -f "$d/Cargo.toml" ] || continue
    name="$(sed -n 's/^name *= *"\(.*\)".*/\1/p' "$d/Cargo.toml" | head -1)"
    PKG_DIR[$name]="$d"
    if [ -f "$d/src/lib.rs" ]; then HAS_LIB[$name]=1; UNIT_EXISTS["$name:lib"]=1; UNIVERSE+=("$name:lib"); fi
    for t in "$d"/tests/*.rs "$d"/tests/*/main.rs; do
      [ -f "$t" ] || continue
      n="$(basename "$t" .rs)"
      [ "$n" = main ] && n="$(basename "$(dirname "$t")")"
      UNIT_EXISTS["$name:$n"]=1
      UNIVERSE+=("$name:$n")
    done
  done
}
discover

is_forbidden() { local u="${1#*:}" f; for f in "${FORBIDDEN[@]}"; do [ "$u" = "$f" ] && return 0; done; return 1; }

# ------------------------------------------------------------------ the map file
declare -A GROUP=()          # group -> items
RULE_GLOB=() RULE_ITEMS=()   # in file order; a glob of "@auto-tests" marks the automatic test-file rule
declare -A SKIP=() LOCAL_ONLY=() MANUAL=()
SH_UNITS=()
parse_map() {
  [ -f "$MAP" ] || die "missing $MAP"
  local line ln=0 lhs rhs
  while IFS= read -r line || [ -n "$line" ]; do
    ln=$((ln+1))
    line="${line%%#*}"                       # comments (a `#` never occurs inside an item)
    line="$(echo "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    [ -n "$line" ] || continue
    case "$line" in
      @*=*) lhs="${line%%=*}"; rhs="${line#*=}"; lhs="$(echo "${lhs#@}" | tr -d ' ')"; GROUP[$lhs]="$rhs" ;;
      skip\ *) SKIP[$(echo "${line#skip }" | awk '{print $1}')]=1 ;;
      local-only\ *) LOCAL_ONLY[$(echo "${line#local-only }" | awk '{print $1}')]=1 ;;
      auto-tests) RULE_GLOB+=("@auto-tests"); RULE_ITEMS+=("") ;;
      *\ -\>\ *) lhs="${line%% -> *}"; lhs="$(echo "$lhs" | sed 's/[[:space:]]*$//')"; rhs="$(echo "${line#* -> }" | sed 's/^[[:space:]]*//')"
        RULE_GLOB+=("$lhs"); RULE_ITEMS+=("$rhs") ;;
      manual\ *) # raw line (a comment mark can be part of the sentence)
        ;;
      *) die "$MAP line $ln not understood: $line" ;;
    esac
  done < "$MAP"
  # `manual` lines are read separately: their sentences may hold characters the loop above strips
  local g text
  while IFS= read -r line; do
    case "$line" in manual\ *:*) g="${line#manual }"; g="${g%%:*}"; text="${line#*: }"; MANUAL[$g]+="$text"$'\n' ;; esac
  done < "$MAP"
  for line in "${RULE_ITEMS[@]}" "${GROUP[@]}"; do
    for text in $line; do case "$text" in sh:*) SH_UNITS+=("$text") ;; esac; done
  done
}
parse_map
# the map has no `auto-tests` line: it is a built-in position (see below), found by this marker
HAVE_AUTO=0
for g in "${RULE_GLOB[@]}"; do [ "$g" = "@auto-tests" ] && HAVE_AUTO=1; done
unset g

# ------------------------------------------------------------------ expanding items into units
declare -A EXPANDING=()
err() { echo "!ERR $*"; }
expand_item() { # prints units, one per line; a problem is printed as a line "!ERR text"
  local item="$1" pkg rest name u g
  case "$item" in
    none) return 0 ;;
    @*) g="${item#@}"
      if [ -z "${GROUP[$g]+x}" ]; then err "unknown group @$g"; return 0; fi
      if [ -n "${EXPANDING[$g]+x}" ]; then err "group @$g names itself"; return 0; fi
      EXPANDING[$g]=1
      for u in ${GROUP[$g]}; do expand_item "$u"; done
      unset 'EXPANDING[$g]' ;;
    sh:*) if [ -f "$ROOT/${item#sh:}" ]; then echo "$item"; else err "script ${item#sh:} does not exist"; fi ;;
    *:*)
      pkg="${item%%:*}"; rest="${item#*:}"
      if [ -z "${PKG_DIR[$pkg]+x}" ]; then err "$item: no package $pkg"; return 0; fi
      case "$rest" in
        '*') [ -n "${HAS_LIB[$pkg]:-}" ] && echo "$pkg:lib"
             for u in "${UNIVERSE[@]}"; do case "$u" in "$pkg":*) [ "$u" = "$pkg:lib" ] || echo "$u" ;; esac; done ;;
        lib) if [ -n "${HAS_LIB[$pkg]:-}" ]; then echo "$pkg:lib"; else err "$item: $pkg has no lib"; fi ;;
        lib:*) if [ -n "${HAS_LIB[$pkg]:-}" ]; then echo "$item"; else err "$item: $pkg has no lib"; fi ;;
        *\**) local hit=0
              for u in "${UNIVERSE[@]}"; do
                case "$u" in "$pkg":lib) continue ;; esac
                name="${u#*:}"
                if [[ "$u" == "$pkg:"* ]] && [[ "$name" == $rest ]]; then echo "$u"; hit=1; fi
              done
              [ "$hit" = 1 ] || err "$item: matches no test binary" ;;
        *) if [ -n "${UNIT_EXISTS[$item]+x}" ]; then echo "$item"; else err "$item: no such test binary"; fi ;;
      esac ;;
    *) err "item not understood: $item" ;;
  esac
}
expand_items() { local i; for i in $1; do expand_item "$i"; done | awk '!s[$0]++'; }
units_only() { grep -v '^!ERR ' || true; }
errs_only() { sed -n 's/^!ERR //p'; }

# a unit's base identity ("pkg:lib:filter" is the lib of pkg for skip / local-only / reachability)
unit_base() { case "$1" in sh:*) echo "$1" ;; *:lib:*) echo "${1%%:lib:*}:lib" ;; *) echo "$1" ;; esac; }

# ------------------------------------------------------------------ choosing what to run
declare -A SEL=() WHY=()       # unit -> 1 ; unit -> first path that asked for it
SEL_ORDER=()
UNMATCHED=() NONE_PATHS=() REFUSED=() SKIPPED=()
declare -A RULE_UNITS_OF_PATH=()
select_unit() {
  local u="$1" why="$2" b
  b="$(unit_base "$u")"
  if is_forbidden "$b" || [ -n "${LOCAL_ONLY[$b]+x}" ]; then
    [ -n "${REFUSED_SEEN[$b]+x}" ] || { REFUSED_SEEN[$b]=1; REFUSED+=("$b"); }
    return 0
  fi
  if [ -z "${SEL[$u]+x}" ]; then SEL[$u]=1; WHY[$u]="$why"; SEL_ORDER+=("$u"); fi
}
declare -A REFUSED_SEEN=()

# the binaries that use a helper folder under crates/<dir>/tests/<helper>/
users_of_helper() { # pkg helper
  local pkg="$1" helper="$2" f
  for f in "${PKG_DIR[$pkg]}"/tests/*.rs; do
    [ -f "$f" ] || continue
    if grep -Eq "^[[:space:]]*(pub )?mod ${helper}\b|\"${helper}/" "$f"; then echo "$pkg:$(basename "$f" .rs)"; fi
  done
}
auto_tests() { # a changed file under crates/*/tests: the binaries it is part of; prints nothing if none
  local p="$1" dir pkg rest name n
  [[ "$p" == crates/*/tests/* ]] || return 0
  dir="${p#crates/}"; dir="crates/${dir%%/*}"
  pkg=""
  for n in "${!PKG_DIR[@]}"; do [ "${PKG_DIR[$n]}" = "$dir" ] && pkg="$n"; done
  [ -n "$pkg" ] || return 0
  rest="${p#"$dir"/tests/}"
  case "$rest" in
    */*) name="${rest%%/*}"
         [ -f "$dir/tests/$name/main.rs" ] && { echo "$pkg:$name"; return 0; }
         users_of_helper "$pkg" "$name" ;;
    *.rs) name="${rest%.rs}"; [ -n "${UNIT_EXISTS[$pkg:$name]+x}" ] && echo "$pkg:$name" ;;
  esac
  return 0
}
resolve_path() { # prints "kind<TAB>units" ; kind: rule | auto | none | fallback | all
  local p="$1" i glob out
  for i in "${!RULE_GLOB[@]}"; do
    glob="${RULE_GLOB[$i]}"
    if [ "$glob" = "@auto-tests" ]; then
      out="$(auto_tests "$p" | awk '!s[$0]++')"
      [ -n "$out" ] && { printf 'auto\t%s\n' "$(echo "$out" | tr '\n' ' ')"; return 0; }
      continue
    fi
    # shellcheck disable=SC2053
    if [[ "$p" == $glob ]]; then
      if [ "${RULE_ITEMS[$i]}" = "none" ]; then printf 'none\t\n'; return 0; fi
      out="$(expand_items "${RULE_ITEMS[$i]}" | units_only)"
      printf 'rule\t%s\n' "$(echo "$out" | tr '\n' ' ')"
      return 0
    fi
  done
  if [[ "$p" == crates/* ]]; then
    local dir pkg n
    dir="crates/$(echo "${p#crates/}" | cut -d/ -f1)"
    for n in "${!PKG_DIR[@]}"; do [ "${PKG_DIR[$n]}" = "$dir" ] && pkg="$n"; done
    if [ -n "${pkg:-}" ]; then
      out="$(expand_items "$pkg:*")"
      printf 'fallback\t%s\n' "$(echo "$out" | tr '\n' ' ')"; return 0
    fi
  fi
  printf 'all\t\n'
}

# ------------------------------------------------------------------ git: the changed files
git_base() {
  local b
  if [ -n "$BASE" ]; then git rev-parse --verify --quiet "$BASE^{commit}" || die "BASE $BASE is not a commit"; return; fi
  for b in origin/main main; do
    if git rev-parse --verify --quiet "$b^{commit}" >/dev/null; then
      local mb; mb="$(git merge-base "$b" "${HEAD_REV:-HEAD}")"
      if [ "$mb" = "$(git rev-parse "${HEAD_REV:-HEAD}^{commit}")" ]; then git rev-parse "${HEAD_REV:-HEAD}~1"; else echo "$mb"; fi
      return
    fi
  done
  git rev-parse "${HEAD_REV:-HEAD}~1"
}
changed_files() { # BASE as $1
  {
    git diff --no-renames --name-only "$1...${HEAD_REV:-HEAD}"
    if [ -z "$HEAD_REV" ]; then
      git diff --no-renames --name-only HEAD
      git ls-files --others --exclude-standard
    fi
  } | sort -u
}

# ------------------------------------------------------------------ the environment tests get
CLEAN_PATH=""
declare -a PATH_DROPPED=()
build_clean_path() {
  local d keep=() IFS=':' e
  for d in $PATH; do
    [ -n "$d" ] || continue
    case "$d" in
      /mnt/*) PATH_DROPPED+=("$d (Windows)"); continue ;;
      "$HOME/.local/bin"|"$HOME/.local/bin/"*) PATH_DROPPED+=("$d"); continue ;;
    esac
    # a directory that holds a claude or codex program (npm, bun, nvm ...): never let a test find it
    for e in claude codex claude.exe codex.exe claude.cmd codex.cmd; do
      if [ -e "$d/$e" ] || [ -L "$d/$e" ]; then PATH_DROPPED+=("$d (holds $e)"); continue 2; fi
    done
    keep+=("$d")
  done
  CLEAN_PATH="${keep[*]}"
}
CARGO_BIN=""
prepare_env() {
  build_clean_path
  CARGO_BIN="${FERRUM_TEST_CARGO:-$(PATH="$CLEAN_PATH" command -v cargo || true)}"   # the override is for trying the runner itself
  [ -n "$CARGO_BIN" ] || die "cargo is not on the cleaned PATH (it must live outside ~/.local/bin and /mnt/): $CLEAN_PATH"
  if PATH="$CLEAN_PATH" command -v claude >/dev/null 2>&1 || PATH="$CLEAN_PATH" command -v codex >/dev/null 2>&1; then
    die "the cleaned PATH still finds claude or codex; refusing to run"
  fi
}

# ------------------------------------------------------------------ running one unit
unit_args() { # sets UARGS (cargo arguments after `cargo`) and UKIND
  local u="$1" pkg rest
  UKIND=cargo
  case "$u" in
    sh:*) UKIND=sh ;;
    *:lib) pkg="${u%%:*}"; UARGS=(test -p "$pkg" --lib) ;;
    *:lib:*) pkg="${u%%:*}"; rest="${u#*:lib:}"; IFS=, read -ra FILTS <<<"$rest"; UARGS=(test -p "$pkg" --lib -- "${FILTS[@]}") ;;
    *) pkg="${u%%:*}"; UARGS=(test -p "$pkg" --test "${u#*:}") ;;
  esac
}
child() { # run a command in the cleaned environment, under timeout
  env -u FERRUM_ALLOW_LIVE_AGENT PATH="$CLEAN_PATH" CARGO_TARGET_DIR="$TARGET" \
    timeout -k 15 "$TIMEOUT" "$@"
}
parse_counts() { # logfile -> "passed failed ignored" summed over every `test result:` line
  awk '/^test result:/ { for (i=1;i<=NF;i++) { if ($(i+1) ~ /^passed/) p+=$i; if ($(i+1) ~ /^failed/) f+=$i; if ($(i+1) ~ /^ignored/) g+=$i } }
       END { printf "%d %d %d\n", p, f, g }' "$1"
}
failed_names() { sed -n 's/^test \(.*\) \.\.\. FAILED$/\1/p' "$1" | awk '!s[$0]++'; }

run_unit() { # idx unit  -> writes $OUT/idx.res ; $OUT/idx.log
  local idx="$1" u="$2" log="$OUT/$1.log" res="$OUT/$1.res" start end rc status counts p f g names
  start=$(date +%s)
  unit_args "$u"
  if [ "$UKIND" = sh ]; then
    child bash "$ROOT/${u#sh:}" >"$log" 2>&1 && rc=0 || rc=$?
    p=0; f=0; g=0
    if [ "$rc" = 0 ]; then status=passed; p=1; else status=FAILED; f=1; fi
    [ "$rc" = 124 ] && status=TIMEOUT
  else
    child "$CARGO_BIN" "${UARGS[@]}" >"$log" 2>&1 && rc=0 || rc=$?
    counts="$(parse_counts "$log")"; read -r p f g <<<"$counts"
    if [ "$rc" = 0 ]; then status=passed
    elif [ "$rc" = 124 ] || [ "$rc" = 137 ]; then status=TIMEOUT
    elif ! grep -q '^test result:' "$log"; then status="BUILD-FAILED"
    else status=FAILED; fi
  fi
  local flaky="" first=""
  if [ "$status" = FAILED ] || [ "$status" = TIMEOUT ]; then
    # first failure lines, taken from the first run
    first="$({ failed_names "$log" | head -4 | sed 's/^/    failed: /'; grep -m1 -A2 'panicked at' "$log" | head -3 | sed 's/^/    /'; } || true)"
    if [ "$UKIND" = cargo ]; then
      # once, alone: only the tests that failed, one thread (a timeout re-runs the whole binary the same way)
      names="$(failed_names "$log" | tr '\n' ' ')"
      local rlog="$OUT/$idx.rerun.log"
      local target
      case "$u" in *:lib|*:lib:*) target=(-p "${u%%:*}" --lib) ;; *) target=(-p "${u%%:*}" --test "${u#*:}") ;; esac
      if [ -n "$names" ] && [ "$status" = FAILED ]; then
        # shellcheck disable=SC2086
        child "$CARGO_BIN" test "${target[@]}" -- --test-threads=1 --exact $names >"$rlog" 2>&1 && rc=0 || rc=$?
      else
        child "$CARGO_BIN" test "${target[@]}" -- --test-threads=1 >"$rlog" 2>&1 && rc=0 || rc=$?
      fi
      if [ "$rc" = 0 ]; then flaky="${names% }"; [ -n "$flaky" ] || flaky="(whole binary)"; status="flaky"; fi
    fi
  elif [ "$status" = BUILD-FAILED ]; then
    first="$(grep -m4 -E '^error' "$log" | sed 's/^/    /' || true)"
  fi
  end=$(date +%s)
  { printf 'unit=%q\nstatus=%q\npassed=%q\nfailed=%q\nignored=%q\nsecs=%q\nflaky=%q\n' "$u" "$status" "$p" "$f" "$g" "$((end-start))" "$flaky"
    printf 'first=%q\n' "$first"; } >"$res"
}

# ------------------------------------------------------------------ --check-map
check_map() {
  local fail=0 i u items out line all
  declare -A REACH=() ONLY_CRATEWIDE=()
  # 1. every rule and group expands, naming only what exists
  for i in "${!RULE_GLOB[@]}"; do
    [ "${RULE_GLOB[$i]}" = "@auto-tests" ] && continue
    all="$(expand_items "${RULE_ITEMS[$i]}")"; out="$(echo "$all" | units_only)"
    while IFS= read -r line; do [ -n "$line" ] && { echo "map: rule '${RULE_GLOB[$i]}': $line"; fail=1; }; done < <(echo "$all" | errs_only)
    for u in $out; do
      REACH[$(unit_base "$u")]=1
      case "${RULE_GLOB[$i]}" in crates/*/\*) [ -n "${ONLY_CRATEWIDE[$(unit_base "$u")]+x}" ] || ONLY_CRATEWIDE[$(unit_base "$u")]=1 ;; *) ONLY_CRATEWIDE[$(unit_base "$u")]=0 ;; esac
    done
  done
  local g
  for g in "${!GROUP[@]}"; do
    all="$(expand_items "@$g")"
    while IFS= read -r line; do [ -n "$line" ] && { echo "map: group @$g: $line"; fail=1; }; done < <(echo "$all" | errs_only)
  done
  for u in "${!SKIP[@]}" "${!LOCAL_ONLY[@]}"; do
    case "$u" in sh:*) continue ;; esac
    if [ -z "${UNIT_EXISTS[$u]+x}" ]; then echo "map: skip/local-only names a binary that does not exist: $u"; fail=1; fi
  done
  local f
  for f in "${FORBIDDEN[@]}"; do
    local found=0
    for u in "${!LOCAL_ONLY[@]}"; do [ "${u#*:}" = "$f" ] && found=1; done
    [ "$found" = 1 ] || { echo "map: $f must be listed as local-only"; fail=1; }
  done
  [ "$HAVE_AUTO" = 1 ] || { echo "map: the line 'auto-tests' is missing (test files select their own binaries)"; fail=1; }
  # 2. every test binary and every crate's lib is reachable from some rule (or skipped / local-only on purpose)
  local missing=() covered=0 cratewide=0
  for u in "${UNIVERSE[@]}"; do
    if [ -n "${REACH[$u]+x}" ] || [ -n "${SKIP[$u]+x}" ] || [ -n "${LOCAL_ONLY[$u]+x}" ]; then
      covered=$((covered+1))
      [ "${ONLY_CRATEWIDE[$u]:-0}" = 1 ] && cratewide=$((cratewide+1))
    else missing+=("$u"); fi
  done
  for u in "${missing[@]}"; do echo "map: test binary reachable from no rule: $u"; fail=1; done
  # 3. paths: which tracked files fall through to a fallback (a warning, not an error)
  local nofall=0 fb=() p kind
  while IFS= read -r p; do
    kind="$(resolve_path "$p" | cut -f1)"
    case "$kind" in fallback|all) nofall=$((nofall+1)); fb+=("$p ($kind)") ;; esac
  done < <(git ls-files)
  echo "map: ${#RULE_GLOB[@]} rules, ${#GROUP[@]} groups, ${#UNIVERSE[@]} test units in the workspace; $covered reachable from a rule or skipped on purpose, ${#missing[@]} unreachable; $cratewide only through a crate-wide rule"
  echo "map: ${#SKIP[@]} skipped on purpose (all #[ignore]d), ${#LOCAL_ONLY[@]} local-only"
  echo "map: $nofall tracked files match no rule and would use the fallback"
  if [ "$nofall" -gt 0 ]; then printf '  %s\n' "${fb[@]:0:15}"; fi
  [ "$fail" = 0 ] && echo "map: OK" || echo "map: FAILED"
  return "$fail"
}

# ------------------------------------------------------------------ the note of manual checks
FEATURE_NAME_OF_GROUP=()
groups_with_manual() { local g; for g in "${!MANUAL[@]}"; do echo "$g"; done | sort; }
group_title() { case "$1" in
  vault) echo Vault ;; chat) echo "the chat" ;; agents) echo "agents" ;; agentmode) echo "Agent Mode" ;;
  remote) echo "remote windows" ;; terminal) echo "the terminal" ;; scm) echo "source control and search" ;;
  editor) echo "the editor" ;; journal) echo "crash recovery" ;; lsp) echo "language servers" ;;
  collab) echo "collaboration" ;; platform) echo "start-up and the platform layer" ;; components) echo "optional components" ;;
  ui) echo "the look of the window" ;; features) echo "the feature switches" ;; packaging) echo "packaging" ;; *) echo "$1" ;; esac; }
groups_for_units() { # stdin: units of one rule; prints the smallest manual-group(s) containing them all
  local units g best=999999 size u all ok cand=()
  units="$(cat)"; [ -n "$units" ] || return 0
  for g in $(groups_with_manual); do
    all=" $(expand_items "@$g" | units_only | tr '\n' ' ')"; ok=1
    for u in $units; do case "$all" in *" $u "*|*" $(unit_base "$u") "*) ;; *) ok=0; break ;; esac; done
    # a filtered lib unit is inside its group when the group names that lib (with or without a filter)
    if [ "$ok" = 0 ]; then ok=1; for u in $units; do case "$all" in *" $u "*|*" $(unit_base "$u") "*|*" $(unit_base "$u"):"*) ;; *) ok=0; break ;; esac; done; fi
    [ "$ok" = 1 ] || continue
    size="$(echo "$all" | wc -w)"
    if [ "$size" -lt "$best" ]; then best="$size"; cand=("$g"); elif [ "$size" -eq "$best" ]; then cand+=("$g"); fi
  done
  [ "${#cand[@]}" -gt 0 ] && printf '%s\n' "${cand[@]}"
  return 0
}
print_note() {
  local base="$1" head sub touched=() g seen n=0 line
  head="${HEAD_REV:-HEAD}"
  echo "Note for the tester"
  echo "==================="
  echo "Branch: $(git rev-parse --abbrev-ref HEAD 2>/dev/null)   Build: $(git rev-parse --short "$head")   Compared with: $(git rev-parse --short "$base")"
  echo
  echo "What changed (one line per change)"
  git log --format='  - %s' --no-merges "$base..$head" | head -40
  echo
  # which areas: first matching rule per file, the smallest group that holds that rule's tests
  declare -A TOUCH=()
  local p kind units
  while IFS= read -r p; do
    [ -n "$p" ] || continue
    IFS=$'\t' read -r kind units < <(resolve_path "$p")
    case "$kind" in rule|auto) for g in $(echo "$units" | tr ' ' '\n' | groups_for_units); do TOUCH[$g]=1; done ;; esac
  done < <(changed_files "$base")
  if [ -n "$FEATURE" ]; then TOUCH=(); TOUCH[$FEATURE]=1; fi
  echo "Parts of Ferrum this touches"
  if [ "${#TOUCH[@]}" = 0 ]; then echo "  - nothing a user can see (notes, scripts or tests only)"; else
    for g in $(printf '%s\n' "${!TOUCH[@]}" | sort); do echo "  - $(group_title "$g")"; done
  fi
  echo
  echo "Automated tests"
  local rf="$STATE_DIR/range-$(git rev-parse --short "$base")-$(git rev-parse --short "$head").tsv"
  if [ -f "$rf" ]; then
    local passed=0 failed=0 ign=0 suites=0 flaky=0
    while IFS=$'\t' read -r st u pa fa ig secs; do
      case "$st" in '#'*|'') continue ;; esac
      suites=$((suites+1)); ign=$((ign+ig))
      if [ "$st" = flaky ]; then flaky=$((flaky+1)); pa=$((pa+fa)); fa=0; fi
      passed=$((passed+pa)); failed=$((failed+fa))
    done < "$rf"
    echo "  $suites test programs ran for this change: $passed checks passed, $failed failed, $ign switched off on purpose."
    [ "$flaky" = 0 ] || echo "  $flaky of them failed once while the machine was busy and passed when run alone (marked flaky)."
    while IFS=$'\t' read -r st u pa fa ig secs; do
      case "$st" in '#'*|'') continue ;; esac
      echo "  - ${u#ferrum:}: $pa passed$([ "$fa" != 0 ] && echo ", $fa FAILED")$([ "$st" = flaky ] && echo " (failed once under load, passed alone)")"
    done < "$rf"
  else
    echo "  No test run is recorded for this change yet: run scripts/test-changed.sh $(git rev-parse --short "$base") first."
  fi
  echo
  echo "Things to try by hand (a few minutes)"
  n=0
  for g in $(printf '%s\n' "${!TOUCH[@]}" | sort); do
    while IFS= read -r line; do
      [ -n "$line" ] || continue
      n=$((n+1)); [ "$n" -le 6 ] || continue
      echo "  $n. $line"
    done < <(printf '%s' "${MANUAL[$g]:-}" | head -3)
  done
  if [ "$n" = 0 ]; then echo "  Nothing special: the change is not visible in the window."; fi
}

# ------------------------------------------------------------------ main
if [ "$CHECK" = 1 ]; then check_map; exit $?; fi

if [ -n "$FEATURE" ]; then
  case "$FEATURE" in collaboration) FEATURE=collab ;; languageServers|language-servers) FEATURE=lsp ;; agent-mode|agent_mode) FEATURE=agentmode ;; esac
  [ -n "${GROUP[$FEATURE]+x}" ] || die "no group '$FEATURE' in $MAP (groups: $(printf '%s ' "${!GROUP[@]}" | tr ' ' '\n' | sort | tr '\n' ' '))"
fi

BASE_REV="$(git_base)"
if [ "$NOTE" = 1 ]; then print_note "$BASE_REV"; exit 0; fi

REASON="the diff"
if [ "${#ONLY[@]}" -gt 0 ]; then
  REASON="--only"
  for u in "${ONLY[@]}"; do [ -n "${UNIT_EXISTS[$u]+x}" ] || die "--only $u: no such test binary (crate:name, or crate:lib)"; select_unit "$u" "--only"; done
elif [ "$ALL" = 1 ]; then
  REASON="--all"
  for u in "${UNIVERSE[@]}"; do select_unit "$u" "--all"; done
  for u in "${SH_UNITS[@]}"; do select_unit "$u" "--all"; done
elif [ -n "$FEATURE" ]; then
  REASON="--feature $FEATURE"
  FEAT_OUT="$(expand_items "@$FEATURE")"
  for u in $(echo "$FEAT_OUT" | units_only); do select_unit "$u" "--feature $FEATURE"; done
  echo "$FEAT_OUT" | errs_only | sed 's/^/test-changed: map problem: /' >&2
else
  mapfile -t FILES < <(changed_files "$BASE_REV")
  say "Compared with $(git rev-parse --short "$BASE_REV") ($(git log -1 --format=%s "$BASE_REV" | cut -c1-70)); ${#FILES[@]} changed file(s)."
  WHOLE=0
  for p in "${FILES[@]}"; do
    IFS=$'\t' read -r kind units < <(resolve_path "$p")
    case "$kind" in
      none) NONE_PATHS+=("$p") ;;
      all) UNMATCHED+=("$p -> no rule and not under crates/: running EVERYTHING (add a rule to scripts/test-map.txt)"); WHOLE=1 ;;
      fallback) UNMATCHED+=("$p -> no rule: that crate's whole test set (add a rule to scripts/test-map.txt)")
                for u in $units; do select_unit "$u" "$p (fallback)"; done ;;
      *) for u in $units; do select_unit "$u" "$p"; done ;;
    esac
  done
  if [ "$WHOLE" = 1 ]; then for u in "${UNIVERSE[@]}"; do select_unit "$u" "unmatched path"; done; for u in "${SH_UNITS[@]}"; do select_unit "$u" "unmatched path"; done; fi
fi

# Several filtered runs of one crate's unit tests become ONE `cargo test --lib f1 f2`; a whole-lib
# run swallows the filtered ones.
finalize_units() {
  local u pkg f merged=() seen_pkg=" " filt
  declare -A FILTERS=()
  for u in "${SEL_ORDER[@]}"; do
    case "$u" in *:lib:*) pkg="${u%%:lib:*}"; FILTERS[$pkg]+="${FILTERS[$pkg]:+,}${u#*:lib:}" ;; esac
  done
  for u in "${SEL_ORDER[@]}"; do
    case "$u" in
      *:lib:*) pkg="${u%%:lib:*}"
               [ -n "${SEL[$pkg:lib]+x}" ] && continue
               case "$seen_pkg" in *" $pkg "*) continue ;; esac
               seen_pkg+="$pkg "
               filt="${FILTERS[$pkg]}"; merged+=("$pkg:lib:$filt"); WHY["$pkg:lib:$filt"]="${WHY[$u]}" ;;
      *) merged+=("$u") ;;
    esac
  done
  SEL_ORDER=("${merged[@]:-}")
}
if [ "${#SEL_ORDER[@]}" -gt 0 ]; then finalize_units; fi

# what is not run, and why
NOT_SELECTED=0
for u in "${UNIVERSE[@]}"; do
  [ -n "${SEL[$u]+x}" ] && continue
  b="$(unit_base "$u")"
  is_forbidden "$b" && continue
  [ -n "${LOCAL_ONLY[$b]+x}" ] && continue
  NOT_SELECTED=$((NOT_SELECTED+1))
done
print_not_run() {
  local r
  echo
  echo "Not run:"
  for r in ${REFUSED[@]+"${REFUSED[@]}"}; do echo "  - $r: local-only (it talks to a real agent with the user's own account); no tooling runs it"; done
  for r in "${!SKIP[@]}"; do [ -n "${SEL[$r]+x}" ] || echo "  - $r: every test in it is #[ignore]d; run by hand"; done
  if [ "${#NONE_PATHS[@]}" -gt 0 ]; then echo "  - ${#NONE_PATHS[@]} changed file(s) that no test reads (notes, scripts, docs): ${NONE_PATHS[*]:0:6}$([ "${#NONE_PATHS[@]}" -gt 6 ] && echo ' ...')"; fi
  if [ "$ALL" != 1 ]; then echo "  - $NOT_SELECTED other test units: the change does not reach them by the map (scripts/test-changed.sh --all runs them)"; fi
  if [ "${#UNMATCHED[@]}" -gt 0 ]; then for r in "${UNMATCHED[@]}"; do echo "  ! $r"; done; fi
}

if [ "$MODE_LIST" = 1 ]; then
  if [ "$PLAIN" = 1 ]; then printf '%s\n' "${SEL_ORDER[@]:-}" | sed '/^$/d'
    { echo "test-changed: ${#SEL_ORDER[@]} test unit(s) selected by $REASON"; } >&2
    exit 0
  fi
  echo "Would run ${#SEL_ORDER[@]} test unit(s) ($REASON), one cargo test each:"
  for u in "${SEL_ORDER[@]:-}"; do [ -n "$u" ] && printf '  %-44s <- %s\n' "$u" "${WHY[$u]}"; done
  print_not_run
  exit 0
fi

if [ "${#SEL_ORDER[@]}" = 0 ]; then
  echo "Nothing to run: no test covers this change."
  print_not_run
  exit 0
fi

prepare_env
mkdir -p "$STATE_DIR"
OUT="$(mktemp -d "$STATE_DIR/run.XXXXXX")"
echo "Running ${#SEL_ORDER[@]} test unit(s) ($REASON); logs in ${OUT#"$ROOT"/}"
echo "PATH for tests: ${#PATH_DROPPED[@]} folder(s) removed; the ones that are not Windows /mnt/ folders: $(printf '%s\n' "${PATH_DROPPED[@]}" | grep -v '(Windows)' | sort -u | tr '\n' ';')"
T0=$(date +%s)
i=0
for u in "${SEL_ORDER[@]}"; do
  i=$((i+1))
  if [ "$JOBS" -le 1 ]; then
    run_unit "$i" "$u"
    # shellcheck disable=SC1090
    ( . "$OUT/$i.res"; printf '  %-44s %-13s %5s passed %3s failed %3s ignored %5ss\n' "$u" "$status" "$passed" "$failed" "$ignored" "$secs" )
  else
    while [ "$(jobs -rp | wc -l)" -ge "$JOBS" ]; do wait -n || true; done
    run_unit "$i" "$u" &
  fi
done
wait || true
TOTAL=$(( $(date +%s) - T0 ))

# summary table
echo
printf '%-44s %-13s %7s %7s %7s %6s\n' "test unit" "result" "passed" "failed" "ignored" "secs"
{ echo "# head=$(git rev-parse --short "${HEAD_REV:-HEAD}")"; echo "# base=$(git rev-parse --short "$BASE_REV")"; } >"$STATE_DIR/last.tsv"
NFAIL=0 NFLAKY=0 TP=0 TF=0 TI=0
FAILS=() FLAKES=()
for i in $(seq 1 "${#SEL_ORDER[@]}"); do
  # shellcheck disable=SC1090
  . "$OUT/$i.res"
  printf '%-44s %-13s %7s %7s %7s %6s\n' "$unit" "$status" "$passed" "$failed" "$ignored" "$secs"
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$status" "$unit" "$passed" "$failed" "$ignored" "$secs" >>"$STATE_DIR/last.tsv"
  TP=$((TP+passed)); TF=$((TF+failed)); TI=$((TI+ignored))
  case "$status" in
    passed) ;;
    flaky) NFLAKY=$((NFLAKY+1)); FLAKES+=("$unit	$flaky") ;;
    *) NFAIL=$((NFAIL+1)); FAILS+=("$unit ($status)
$first") ;;
  esac
done
if [ "$REASON" = "the diff" ]; then cp "$STATE_DIR/last.tsv" "$STATE_DIR/range-$(git rev-parse --short "$BASE_REV")-$(git rev-parse --short "${HEAD_REV:-HEAD}").tsv"; fi
echo "total: $TP passed, $TF failed, $TI ignored in ${TOTAL}s ($((${#SEL_ORDER[@]})) units)"
if [ "$NFAIL" -gt 0 ]; then
  echo
  echo "FAILURES (first lines; full logs in ${OUT#"$ROOT"/}):"
  for f in "${FAILS[@]}"; do echo "  $f"; done
fi
if [ "$NFLAKY" -gt 0 ]; then
  echo
  echo "FLAKY UNDER LOAD (failed in the full run, PASSED WHEN RUN ALONE with --test-threads=1): $NFLAKY"
  for f in "${FLAKES[@]}"; do
    u="${f%%	*}"; names="${f#*	}"
    known=""; grep -q "^${u}\b" "$KNOWN_FLAKY" 2>/dev/null && known=" (already in scripts/known-flaky.txt)"
    echo "  - $u: $names$known"
  done
  echo "Candidates for scripts/known-flaky.txt (add by hand; the tests are not edited):"
  for f in "${FLAKES[@]}"; do u="${f%%	*}"; names="${f#*	}"; echo "  $u	${names// /,}"; done
fi
print_not_run
[ "$NFAIL" = 0 ] || exit 1
exit 0
