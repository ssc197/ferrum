#!/bin/sh
# After the Windows run of remote-agent.txt (see fixture-agent.sh): run INSIDE the distro.
# Checks what only the distro can tell: the agent wrote the file there, the fake was
# started with the launch limits, and nothing of it is left running.
set -u
D=/tmp/ferrum-win-e2e-agent
ok=0
say() { printf '%s: %s\n' "$1" "$2"; [ "$1" = ok ] || ok=1; }
[ "$(cat "$D/proj/a.txt" 2>/dev/null)" = "changed by the agent" ] && say ok "a.txt was written inside the distro" || say FAIL "a.txt is: $(cat "$D/proj/a.txt" 2>&1)"
grep -q -- '--setting-sources' "$D/bin/claude.log" 2>/dev/null && grep -q -- '--strict-mcp-config' "$D/bin/claude.log" && say ok "the launch carried the limits" || say FAIL "no launch limits in $D/bin/claude.log"
grep -q -- '--session-id' "$D/bin/claude.log" 2>/dev/null && say ok "claude was started by the server (bin/claude.log)" || say FAIL "claude was never started"
left=$(pgrep -f "$D/bin/claude" 2>/dev/null | tr '\n' ' ')
[ -z "$left" ] && say ok "no agent process is left" || say FAIL "agent processes left: $left"
sl=$(pgrep -f 'sleep 1000' 2>/dev/null | tr '\n' ' ')
[ -z "$sl" ] && say ok "no detached grandchild is left" || say FAIL "detached grandchildren left (sleep 1000): $sl"
exit $ok
