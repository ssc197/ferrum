#!/usr/bin/env bash
# Runs the same test binaries as scripts/test-changed.sh, but on the Windows side: in the mirror of this
# checkout (<your Windows user folder>\ferrum-win, see scripts/sync-to-windows.sh), with
# the MSVC toolchain, started from WSL through powershell.exe.
#
#   scripts/test-windows.sh [BASE] [--head REV] [--feature NAME] [--all] [--list]
#                           [--no-sync] [--timeout SECS] [--wait SECS]
#
# BASE, --head, --feature and --all choose the binaries exactly as in scripts/test-changed.sh (that script
# does the choosing: `test-changed.sh --plain`). Then, per binary: one `cargo test -p CRATE --test NAME` in its
# own powershell.exe, under a timeout. A binary that is `#![cfg(unix)]` is not built on Windows and is
# reported as such. Failures are REPORTED, never fixed or retried. Never passes --ignored, never sets
# FERRUM_ALLOW_LIVE_AGENT, never runs claude_live / codex_live / real_agents (test-changed.sh refuses them).
# The child's PATH has no directory that holds a `claude` or `codex` program and no `.local\bin`.
# The Vault suites never touch Credential Manager from commit "Tests never reach the OS key store" on (a scripted
# debug run uses the test key store); do not run them from an older checkout.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
SELECT=() SYNC=1 LIST=0 TIMEOUT=1800 WAIT=900

die() { echo "test-windows: $*" >&2; exit 2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --no-sync) SYNC=0 ;;
    --list) LIST=1 ;;
    --timeout) [ $# -ge 2 ] || die "--timeout needs seconds"; TIMEOUT="$2"; shift ;;
    --wait) [ $# -ge 2 ] || die "--wait needs seconds"; WAIT="$2"; shift ;;
    --feature|--head|--only) [ $# -ge 2 ] || die "$1 needs a value"; SELECT+=("$1" "$2"); shift ;;
    --all) SELECT+=("$1") ;;
    -h|--help) sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) die "unknown option $1" ;;
    *) SELECT+=("$1") ;;
  esac
  shift
done

# ------------------------------------------------------------------ what to run (the same choice as piece 1)
mapfile -t UNITS < <("$ROOT/scripts/test-changed.sh" --plain ${SELECT[@]+"${SELECT[@]}"} | sed '/^$/d')
echo "test-windows: ${#UNITS[@]} test unit(s) chosen by scripts/test-changed.sh"
if [ "${#UNITS[@]}" = 0 ]; then echo "Nothing to run."; exit 0; fi

# ------------------------------------------------------------------ preconditions, stated plainly
echo "Preconditions:"
command -v cmd.exe >/dev/null 2>&1 || die "cmd.exe is not reachable from WSL (is Windows interop switched off?)"
command -v powershell.exe >/dev/null 2>&1 || die "powershell.exe is not reachable from WSL"
echo "  ok   cmd.exe and powershell.exe are reachable"
WINPROFILE="$(cmd.exe /c echo %USERPROFILE% 2>/dev/null | tr -d '\r')"
{ [ -n "$WINPROFILE" ] && [ "$WINPROFILE" != "%USERPROFILE%" ]; } || die "could not ask Windows for the user folder (cmd.exe)"
MIRROR="$(wslpath -u "$WINPROFILE")/ferrum-win"
MIRROR_WIN="$(wslpath -w "$MIRROR")"
echo "  ok   Windows user folder asked from Windows; the mirror is $MIRROR_WIN"

# Another Windows build in the same mirror must finish first: two cargo runs would fight over target\ and dist\.
busy() { tasklist.exe 2>/dev/null | tr -d '\r' | grep -i -E '^(cargo|rustc|link|cl)\.exe' || true; }
waited=0
while [ -n "$(busy)" ]; do
  if [ "$waited" -ge "$WAIT" ]; then
    echo "  STOP a Windows build is still running after ${WAIT}s (cargo.exe / rustc.exe / link.exe in the task list):" >&2
    busy >&2
    echo "       nothing was started; run again when it has finished (or raise --wait)" >&2
    exit 3
  fi
  [ "$waited" = 0 ] && echo "  wait a Windows build is running; waiting for it (at most ${WAIT}s)"
  sleep 15; waited=$((waited+15))
done
echo "  ok   no Windows cargo or compiler is running$([ "$waited" -gt 0 ] && echo " (waited ${waited}s)")"

if [ "$SYNC" = 1 ]; then
  if [ "$LIST" = 1 ]; then echo "  --   sync skipped (--list)"; else
    "$ROOT/scripts/sync-to-windows.sh"; echo "  ok   scripts/sync-to-windows.sh ran: the mirror is this checkout"
  fi
else
  echo "  --   --no-sync: the mirror is used as it is"
fi
[ -d "$MIRROR" ] || die "the mirror $MIRROR_WIN does not exist (run scripts/sync-to-windows.sh first)"
[ -f "$MIRROR/Cargo.toml" ] || die "the mirror $MIRROR_WIN holds no Cargo.toml: it is not a mirror of this repository"
echo "  ok   the mirror exists"

# ------------------------------------------------------------------ which binaries exist on Windows
# A test file whose first lines say #![cfg(unix)] (or not(windows), or a Unix OS) is an empty program on Windows.
test_file() { # pkg name -> path of its source, or nothing
  local dir f
  for dir in crates/*/; do
    dir="${dir%/}"
    [ "$(sed -n 's/^name *= *"\(.*\)".*/\1/p' "$dir/Cargo.toml" | head -1)" = "$1" ] || continue
    for f in "$dir/tests/$2.rs" "$dir/tests/$2/main.rs"; do [ -f "$f" ] && { echo "$f"; return; }; done
  done
}
not_on_windows() { # unit -> 0 and a reason on stdout when the binary is not built on Windows
  local u="$1" f
  case "$u" in
    sh:*) echo "a shell script"; return 0 ;;
    *:lib|*:lib:*) return 1 ;;
  esac
  f="$(test_file "${u%%:*}" "${u#*:}")"
  [ -n "$f" ] || return 1
  if grep -m1 -E '^#!\[cfg\((unix|not\(windows\)|target_os *= *"(linux|macos)")\)\]' "$f" >/dev/null 2>&1; then
    echo "$(grep -m1 -E '^#!\[cfg\(' "$f")"; return 0
  fi
  return 1
}

if [ "$LIST" = 1 ]; then
  echo "Would run on Windows, one cargo test each:"
  for u in "${UNITS[@]}"; do
    if why="$(not_on_windows "$u")"; then printf '  %-44s not built on Windows (%s)\n' "$u" "$why"; else printf '  %-44s run\n' "$u"; fi
  done
  exit 0
fi

# ------------------------------------------------------------------ running one binary on Windows
OUT_DIR="$MIRROR/target/test-windows"; OUT_WIN="$MIRROR_WIN\\target\\test-windows"
rm -rf "$OUT_DIR"; mkdir -p "$OUT_DIR"
# The PowerShell side. Statements end with `;` because it travels as one -Command argument.
# The tests get an empty user folder (USERPROFILE), so none reads or changes the files of whoever runs them.
# PATH for the child: every directory that holds a program named claude or codex, and ~\.local\bin, is removed.
read -r -d '' PS_TEMPLATE <<'EOF' || true
$ErrorActionPreference = 'Continue'; Set-Location -LiteralPath '@MIRROR@'; $env:CARGO_TERM_COLOR = 'never';
Remove-Item Env:FERRUM_ALLOW_LIVE_AGENT -ErrorAction SilentlyContinue;
$drop = @(); $keep = @();
foreach ($d in ($env:Path -split ';')) { if (-not $d) { continue }; $bad = $false;
  if ($d.TrimEnd('\') -like ($env:USERPROFILE + '\.local\bin*')) { $bad = $true };
  foreach ($n in 'claude', 'codex') { if (Get-ChildItem -LiteralPath $d -File -ErrorAction SilentlyContinue | Where-Object { $_.BaseName -eq $n }) { $bad = $true } };
  if ($bad) { $drop += $d } else { $keep += $d } };
$env:Path = $keep -join ';';
if ((Get-Command claude -ErrorAction SilentlyContinue) -or (Get-Command codex -ErrorAction SilentlyContinue)) { 'REFUSED claude or codex still on PATH'; exit 9 };
if (-not $env:CARGO_HOME) { $env:CARGO_HOME = $env:USERPROFILE + '\.cargo' };
if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = $env:USERPROFILE + '\.rustup' };
$null = New-Item -ItemType Directory -Force -Path '@HOME@';
$env:USERPROFILE = '@HOME@'; Remove-Item Env:CLAUDE_CONFIG_DIR, Env:CODEX_HOME -ErrorAction SilentlyContinue;
$p = Start-Process -FilePath cargo -ArgumentList '@ARGS@' -NoNewWindow -PassThru -RedirectStandardOutput '@OUT@.out' -RedirectStandardError '@OUT@.err';
$null = $p.Handle;
if (-not $p.WaitForExit(@MS@)) { taskkill /T /F /PID $p.Id | Out-Null; 'TIMEOUT' } else { 'EXIT ' + $p.ExitCode };
'DROPPED ' + ($drop -join '|')
EOF

win_args() { # unit -> the arguments after `cargo`
  local u="$1" pkg rest
  pkg="${u%%:*}"
  case "$u" in
    *:lib) echo "test -p $pkg --lib" ;;
    *:lib:*) rest="${u#*:lib:}"; echo "test -p $pkg --lib -- ${rest//,/ }" ;;
    *) echo "test -p $pkg --test ${u#*:}" ;;
  esac
}
parse_counts() {
  [ -f "$1" ] || { echo "0 0 0"; return; }
  awk '/^test result:/ { for (i=1;i<=NF;i++) { if ($(i+1) ~ /^passed/) p+=$i; if ($(i+1) ~ /^failed/) f+=$i; if ($(i+1) ~ /^ignored/) g+=$i } }
       END { printf "%d %d %d\n", p, f, g }' "$1"
}

declare -a ROWS=() FIRSTS=()
NFAIL=0; DROPPED_NOTE=""; i=0; T0=$(date +%s)
printf '\n%-44s %-22s %7s %7s %7s %6s\n' "test unit" "result" "passed" "failed" "ignored" "secs"
for u in "${UNITS[@]}"; do
  i=$((i+1))
  if why="$(not_on_windows "$u")"; then
    printf '%-44s %-22s %7s %7s %7s %6s\n' "$u" "not built on Windows" - - - -
    ROWS+=("$u|not built on Windows|-|-|-|-|$why"); continue
  fi
  args="$(win_args "$u")"
  ps="${PS_TEMPLATE//@MIRROR@/$MIRROR_WIN}"; ps="${ps//@ARGS@/$args}"; ps="${ps//@OUT@/$OUT_WIN\\$i}"; ps="${ps//@HOME@/$OUT_WIN\\home}"; ps="${ps//@MS@/$((TIMEOUT*1000))}"
  ps="$(printf '%s' "$ps" | tr '\n' ' ')"
  start=$(date +%s)
  ans="$(powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "$ps" 2>&1 | tr -d '\r' || true)"
  secs=$(( $(date +%s) - start ))
  log="$OUT_DIR/$i.all"; cat "$OUT_DIR/$i.out" "$OUT_DIR/$i.err" >"$log" 2>/dev/null || : >"$log"
  d="$(printf '%s\n' "$ans" | sed -n 's/^DROPPED //p' | tail -1)"; [ -z "$DROPPED_NOTE" ] && DROPPED_NOTE="$d"
  read -r p f g <<<"$(parse_counts "$OUT_DIR/$i.out")"
  first=""
  if printf '%s\n' "$ans" | grep -q '^TIMEOUT'; then status="TIMEOUT"
  elif printf '%s\n' "$ans" | grep -q '^REFUSED'; then status="REFUSED"
  elif printf '%s\n' "$ans" | grep -q '^EXIT 0'; then status="passed"
  elif [ ! -f "$OUT_DIR/$i.out" ]; then status="NO-RESULT"; first="powershell.exe answered: $(printf '%s' "$ans" | tr '\n' ' ' | cut -c1-200)"
  elif ! grep -q '^test result:' "$OUT_DIR/$i.out" 2>/dev/null; then status="BUILD-FAILED"
  else status="FAILED"; fi
  case "$status" in
    FAILED) first="$(sed -n 's/^test \(.*\) \.\.\. FAILED$/failed: \1/p' "$OUT_DIR/$i.out" | head -1)"
            pl="$(grep -m1 -A1 'panicked at' "$OUT_DIR/$i.out" | tr '\n' ' ' | cut -c1-230)"; [ -n "$pl" ] && first="$first -- $pl" ;;
    BUILD-FAILED) first="$(grep -m1 -E '^error' "$OUT_DIR/$i.err" 2>/dev/null | cut -c1-230)"; [ -n "$first" ] || first="$(printf '%s\n' "$ans" | head -2 | tr '\n' ' ' | cut -c1-230)" ;;
    TIMEOUT) first="killed after ${TIMEOUT}s (the process tree was stopped)" ;;
    passed) [ "$p" = 0 ] && [ "$f" = 0 ] && status="passed (0 tests)" ;;
  esac
  [ "$status" = passed ] || [ "$status" = "passed (0 tests)" ] || NFAIL=$((NFAIL+1))
  printf '%-44s %-22s %7s %7s %7s %6s\n' "$u" "$status" "$p" "$f" "$g" "$secs"
  ROWS+=("$u|$status|$p|$f|$g|$secs|$first")
done
echo
echo "total ${#UNITS[@]} unit(s) in $(( $(date +%s) - T0 ))s; $NFAIL did not pass. Logs: $OUT_WIN"
echo "PATH on Windows for the tests: directories removed because they hold claude, codex or .local\\bin: ${DROPPED_NOTE:-none}"
if [ "$NFAIL" -gt 0 ]; then
  echo
  echo "First failure line of each:"
  for r in "${ROWS[@]}"; do
    IFS='|' read -r u st p f g secs first <<<"$r"
    case "$st" in passed*|"not built on Windows") ;; *) echo "  $u ($st): $first" ;; esac
  done
fi
mkdir -p "$ROOT/target/test-windows"; printf '%s\n' "${ROWS[@]}" >"$ROOT/target/test-windows/last.txt"
# no cargo or compiler of ours may be left behind
left="$(busy)"; [ -z "$left" ] || { echo "WARNING: still running on Windows after the run:"; echo "$left"; }
[ "$NFAIL" = 0 ] || exit 1
