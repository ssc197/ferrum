#!/bin/sh
# Fixture for the cross-boundary agent run (agents in a WSL window).
# Run it INSIDE the distro. It needs no real agent, no login and no quota: the "agent" is
# the scriptable fake `claude` of the test suite (a Linux binary), put into a private
# directory and named by a USER-layer setting of the Windows editor.
#
#   sh scripts/wsl-e2e/fixture-agent.sh [path of ferrum-fake-claude]
#
# The fake is built by `cargo build -p ferrum --bin ferrum-fake-claude` (default path:
# target/debug/ferrum-fake-claude of this checkout).
#
# It creates /tmp/ferrum-win-e2e-agent with
#   proj/            the folder to open (a.txt, notes.txt)
#   bin/claude       the fake `claude` (its script: bin/claude.json; its log: bin/claude.log)
#   settings.json    the user settings for the Windows run (copy it to %FERRUM_CONFIG_DIR%)
# and prints the commands of the Windows side.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
FAKE=${1:-$HERE/../../target/debug/ferrum-fake-claude}
[ -x "$FAKE" ] || { echo "no fake claude at $FAKE (cargo build -p ferrum --bin ferrum-fake-claude)" >&2; exit 1; }
D=/tmp/ferrum-win-e2e-agent
rm -rf "$D"
mkdir -p "$D/proj" "$D/bin"
printf 'hello\n' > "$D/proj/a.txt"
printf 'notes\n' > "$D/proj/notes.txt"
cp "$FAKE" "$D/bin/claude"
chmod 755 "$D/bin/claude"
# Turn 1: who started me, where, my pid; then ask to write a.txt (allowed in the script).
# Turn 2: ask to run a command (denied in the script).
# Turn 3: report the pid, start a detached grandchild and stall (never reads again): what
#         must be gone after the window closes the remote connection.
cat > "$D/bin/claude.json" <<'EOF'
{"turns": [
  [{"parent": true}, {"pwd": true}, {"pid": true},
   {"ask": {"subtype": "can_use_tool", "tool_name": "Write", "tool_use_id": "tw1", "input": {"file_path": "a.txt", "content": "changed by the agent\n"}}, "id": "r1",
    "allow": [{"write": {"path": "a.txt", "content": "changed by the agent\n"}}, {"text": "written"}],
    "deny": [{"text": "refused"}]}],
  [{"ask": {"subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "tb1", "input": {"command": "rm -rf build"}}, "id": "r2",
    "allow": [{"text": "ran it"}],
    "deny": [{"text": "not run"}]}],
  [{"pid": true}, {"spawn_detached": true}, {"hang": true}]
]}
EOF
# The Windows editor's USER settings: Claude Code is the fake in the private directory
# (a user-defined command: the server resolves exactly this path, outside the folder).
cat > "$D/settings.json" <<EOF
{
  "ferrum.agent.defaultAgent": "claude-code",
  "ferrum.agent.customAgents": [{ "id": "claude-code", "command": "$D/bin/claude" }]
}
EOF
cat <<EOF
fixture ready: $D
On Windows (in the mirror, PowerShell):
  \$cfg = "\$env:TEMP\\ferrum-agent-e2e"; Remove-Item -Recurse -Force \$cfg -ErrorAction SilentlyContinue; mkdir \$cfg, "\$cfg\\out" | Out-Null
  wsl.exe -d <distro> cat $D/settings.json | Set-Content "\$cfg\\settings.json"
  (Get-Content scripts\\wsl-e2e\\remote-agent.txt) -replace 'OUT\\\\', "\$cfg\\out\\" | Set-Content "\$cfg\\remote-agent.txt"
  \$env:FERRUM_CONFIG_DIR = \$cfg; \$env:FERRUM_STATE_DIR = "\$cfg\\state"
  target\\release\\ferrum.exe --no-render --script "\$cfg\\remote-agent.txt" --remote wsl+<distro> $D/proj
Afterwards, in the distro: sh scripts/wsl-e2e/check-agent.sh
EOF
