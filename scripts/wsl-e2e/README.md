# Cross-boundary scripted run (Windows build, real wsl.exe, headless)

1. In the distro: `sh scripts/wsl-e2e/fixture.sh` (a repo in /tmp/ferrum-win-e2e).
2. On Windows, in the mirror: replace `OUT\` in remote-e2e.txt with an output folder, then
   `set FERRUM_CONFIG_DIR=<temp cfg>` and
   `ferrum.exe --no-render --script remote-e2e.txt --remote wsl+Ubuntu /tmp/ferrum-win-e2e/proj`.
   It installs the embedded server into `~/.ferrum-server` of that distro.
3. Agent Mode, after `fixture-agent.sh`: `remote-agent-mode.txt` with
   `ferrum.exe --no-render --script remote-agent-mode.txt --agent --remote wsl+<distro> /tmp/ferrum-win-e2e-agent/proj`
   (dormant services, the host tag, the remote `@` through `AgentPaths`). Not run yet.
