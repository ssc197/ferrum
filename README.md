# Ferrum

Ferrum: a fast, native code editor written in Rust. VS Code's feel, no Electron, no GPU needed, near-zero idle CPU. Windows-first with WSL, Claude Code and Codex built in.

Status: alpha. Expect bugs and missing pieces.

## Why Ferrum

- **Idle means idle.** Ferrum redraws only when something changes. It has no render loop, and no timer runs
  while nothing is pending. Tests count wakeups and fail when an idle window is not at zero. The one exception
  is the caret blink, which stops after 10 seconds.
- **No GPU needed.** Ferrum has its own CPU renderer. It is the default on Windows and inside WSL. On Linux with
  a native GPU driver the GPU renderer is used; `FERRUM_RENDERER=software` forces the CPU one.
- **Native and small.** One Rust program with its own GUI: no Electron, no Node, no browser engine. The Linux
- **Familiar to VS Code users.** VS Code-style layout, the same default keybindings, command palette and
  `settings.json` names for the commands Ferrum has. VS Code colour theme files load.
- **WSL-first on Windows.** The editor runs on Windows. A small server runs inside your WSL distribution and
  does the file, git, language-server and terminal work there. Typing never crosses the link.

Memory and start-up time were measured early in development on one machine, not since, so this README gives
no figures for them.

## What works today

- **Editing**: multiple cursors, an undo tree, find and replace, word wrap, folding, a minimap, split editors.
- **Syntax highlighting** (tree-sitter) for Bash, C, C++, CSS, Go, HTML, JavaScript, JSON, Markdown, Python,
  Rust, TOML, TSX, TypeScript and YAML.
- **Workbench**: Explorer, Quick Open, search and replace across a folder, Source Control for git (status,
  staging, inline diff, a view that cleans up git worktrees), Settings, four built-in themes.
- **Language servers** (LSP): diagnostics, completion, hover, signature help, go to definition, rename,
  formatting, code actions. You install the servers yourself.
- **Integrated terminal**, and a **Terminal** entry in the chat's agent menu that runs your own shell in the
  chat area.
- **Crash recovery**: unsaved changes are journaled and offered again after a crash. On by default.
- **Workspace trust**: an untrusted folder starts no language server and no agent, and a folder's settings
  can never choose the terminal's shell.
- **Remote folders**: WSL, SSH hosts and running containers (see "Remote").
- **AI agents**: Claude Code and Codex in a chat with permission cards, a review of what a turn changed, and
  Agent Mode (see "Built-in AI agents").
- **Vault**: API keys stored encrypted and used by agents by name.
- **Optional features**: Agents, Terminal in chat, Collaboration, Vault, Remote development and Language
  servers can each be switched off, with no restart. A switched-off feature has no commands, threads or
  network use.
- **No background network**: Ferrum opens no connection at start-up and never checks for updates.

How far each of these was tested differs. Most testing is automated and ran on Linux under WSL.

## What is not there yet

- **Extensions**: there is no extension system. Extensions from the VS Code Marketplace do not run. A
  sandboxed extension system is on the roadmap and not started.
- **Debugging**: no debugger.
- **Notebooks**: none.
- **macOS**: not started. There is no macOS build and nothing was tested there.
- **Windows**: the workspace builds and tests have run natively on Windows 11, but some test programs fail or
  Windows: the installer script, the MSI, the portable zip, the loader for downloaded grammar libraries,
  crash recovery, and the Vault's optional passphrase.
- **Linux**: developed and tested on Linux under WSL. The `.deb` and `tar.gz` packages were built and checked
  on one machine. A desktop session outside WSL (X11 or Wayland, with and without a GPU driver) has not been
  tested. No AppImage or `.rpm`.
- **SSH and containers**: tested against local stand-ins, not against real servers or Windows OpenSSH.
  Remote hosts must run Linux (x86_64 or aarch64).
- **Collaboration** (shared editing sessions on a LAN or over SSH): the code is in the tree, off by default,
  and has no relay server. Treat it as experimental. Agents inside a shared session are designed, not built.
- **Vault**: storing MCP server tokens and multi-step plans are designed, not built. On Linux the vault is
  unlocked with a passphrase only (no Secret Service support). Codex support was tested against a stand-in
  program only, and does not work in remote windows.
- **Diff**: inline only, no side-by-side view.
- **Text**: no fallback font for CJK or emoji.
- **Releases**: builds are not code-signed, there is no auto-update, and prebuilt installers are not
  published yet.

## Built-in AI agents

Claude Code and Codex are separate products. You install them and sign in to them yourself; Ferrum starts the
one you installed, in your folder, and shows its work in a chat. Ferrum stores no API key or login for them.
Any other agent that speaks the Agent Client Protocol can be added in the settings.

An agent runs with your user's permissions. Ferrum relays its permission questions and lets you review and
revert the file changes it made in the folder. It cannot confine the agent to the folder and cannot undo the

**Agent Mode** is a second way to use the same window: a chat list, the chat, and file changes shown as cards
with a diff, with no editor on screen. It starts none of the editor's services (language servers, git, file
index) until you switch to the editor with Ctrl+Alt+E.

**The Vault** keeps API keys in an encrypted file, so an agent can call an API for you without holding the
key. The agent names a stored key and Ferrum makes the HTTP request itself: it adds the key, sends only to
the address stored with it, asks you before every change, and masks the key in the answer. Agent access is
per folder: an agent can use a key only in a trusted folder where you switched that key on, no repository
file can switch it on, and chats in Agent Mode get no Vault access unless you turn that on.

Checked against the real Claude Code on Linux (WSL) only; not run against the real Codex, on Windows or on

## Install

Prebuilt installers are not published yet, so for now build from source.

The packaging is in the tree: an MSI and a portable zip for Windows, a `.deb` and a `tar.gz` for Linux.

## Build from source

You need a current stable Rust (the crates use the 2024 edition; no toolchain version is pinned), git, and a
C compiler (the tree-sitter grammars are C).

```sh
git clone https://github.com/ssc197/ferrum
cd ferrum
cargo build --release -p ferrum      # target/release/ferrum
```

Run it with `target/release/ferrum [FOLDER-OR-FILE]`, or `ferrum --agent` for Agent Mode.

**Windows** (10 or 11, x64): install Rust with rustup (the default MSVC toolchain), the Visual Studio Build
Tools with the "Desktop development with C++" workload, and Git for Windows. Then:

```powershell
cargo build --release -p ferrum      # target\release\ferrum.exe
.\build-windows.ps1                  # the same release build, through the build script
.\build-windows.ps1 -Package         # MSI and zip in dist\ (needs WSL; the MSI also needs WiX 5)
```


**Linux**: the build packages are not documented yet. At run time Ferrum needs `libxkbcommon` and a Wayland or
X11 session. Packages are built with `scripts/release-components.sh` and then
`scripts/package-linux.sh --components dist/components --check`.

A build with the default features carries the grammars and the symbols font inside the binary. It does not
carry the remote server: see below.

## Remote

- **WSL**: "Connect to WSL" in the editor, or `ferrum --remote wsl+Ubuntu /home/you/project` from Windows.
- **SSH**: "Connect to Host..." lists the hosts of your `~/.ssh/config`. Ferrum uses the system `ssh` and
  never handles your passwords, keys or host-key decisions.
- **Containers**: "Attach to Running Container..." for Docker or Podman.

All three use one small static Linux program, `ferrum-server`. A release build does not contain it. On the
first connect Ferrum asks, downloads it on your machine (10.2 MB), checks its size and SHA-256 against the
values compiled into the editor, copies it to `~/.ferrum-server/` on the host and starts it there. It talks
to the editor only through that one connection's standard input and output: no listening port. It exits when
the connection closes. An offline machine can install the server from a file.

A build from source has no download list. Build the server with `scripts/build-server.sh` and point the

## Documentation


These are working design documents. Parts of them describe plans or an earlier state. Where a document and
the code disagree, the code is right; please open an issue.

## Security

Please report security problems privately through GitHub's "Report a vulnerability" on this repository, not in
a public issue. See [SECURITY.md](SECURITY.md).

## Contributing

Issues and pull requests are welcome. Ferrum is alpha, so expect things to move.

Before you send a change, run the tests for what you touched: `scripts/test-changed.sh`
your change.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by
you, as defined in the Apache-2.0 license, shall be dual licensed as below, without any additional terms or
conditions.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Third-party software, fonts and icons keep their own licenses: see
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).

## Trademarks

Ferrum is an independent project. It is not affiliated with, endorsed by or sponsored by Microsoft, Anthropic
or OpenAI.

"Visual Studio Code", "VS Code" and "Windows" are trademarks of Microsoft. "Claude" and "Claude Code" are
trademarks of Anthropic. "Codex" is a trademark of OpenAI. The names appear here only to say what Ferrum works
with or resembles.

Ferrum shows the Claude Code and Codex logos beside the two built-in agents, only to identify them. The logos
belong to their owners and are not covered by Ferrum's license. The setting `ferrum.agent.vendorLogos: false`
replaces them with Ferrum's own drawn marks.

Ferrum follows VS Code's default keybindings, command names and setting names so that habits and settings
carry over. Its interface icons are drawn by Ferrum's own code; several follow the shapes of Microsoft's
Codicons. The optional symbols font (Symbols Nerd Font) includes Codicons glyphs under CC BY 4.0.
