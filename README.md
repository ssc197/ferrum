<p align="center"><img src="assets/brand/png/ferrum-128.png" width="96" height="96" alt="The Ferrum icon: a white letter F on a rust-coloured rounded square"></p>
<h1 align="center">Ferrum</h1>

Ferrum: an agent-first code editor written in Rust. Claude Code and Codex built in through its own Agent Client Protocol (ACP) client and bridges, written in Rust from scratch: no Node.js, no plugin, no adapter to install. Keys kept out of the agent's reach. VS Code's feel, no Electron, no GPU needed, near-zero idle CPU. Runs on Windows, Linux and macOS, with Windows as the main target and WSL built in.

Website: https://ferrum.brainrack.dev/

<p align="center"><img src="assets/screenshots/editor.png" width="100%" alt="The Ferrum editor in the default Ferrum Forge theme with a small Rust project open: the Explorer, two tabs, a highlighted Rust file with the minimap, a terminal with git output and the status bar showing the branch main"></p>

## Why Ferrum

- **Agents built in, natively.** Ferrum speaks the Agent Client Protocol (ACP) through its own client, written
  in Rust. Claude Code and Codex connect through built-in bridges that run inside Ferrum and talk to the `claude`
  and `codex` programs you installed: no Node.js, no plugin, no adapter to download. Any other ACP agent can be
  added in the settings.
- **Idle means idle.** Ferrum redraws only when something changes. It has no render loop, and no timer runs
  while nothing is pending. Tests count wakeups and fail when an idle window is not at zero. The one exception
  is the caret blink, which stops after 10 seconds.
- **No GPU needed, GPU when you want it.** Ferrum has its own CPU renderer. It is the default on Windows and
  inside WSL. On Linux with a native GPU driver the GPU renderer is used. Switch any time in Settings →
  Appearance → Renderer (`ferrum.window.renderer`: auto, cpu or gpu, applied at the next start); if the GPU
  renderer cannot start, Ferrum falls back to the CPU one. Help → About shows which one is in use.
- **Its own GUI, in Rust.** No framework underneath. Ferrum uses no GUI toolkit and no web technology: no
  Electron, Qt, GTK, egui or web view. Layout, widgets, text, menus and rendering are Ferrum's own Rust code.
  Rendering is in the `ferrum-gfx` crate: a CPU rasterizer that draws every pixel itself, and a GPU renderer
  on wgpu (Vulkan, OpenGL or Metal). Ferrum uses small libraries for the window (winit), GPU access (wgpu),
  font shaping (cosmic-text) and the terminal (alacritty_terminal). All of Ferrum's own code is Rust. Two dependencies bring C: the tree-sitter grammars
  and the TLS crypto.
- **Only what you use.** Don't need a feature? Switch it off, with no restart: Agents, Terminal in chat,
  Collaboration, Vault, Remote development or Language servers (Extensions → Built-in). A switched-off
  feature has no commands, threads or network use, so Ferrum does less work and stays lighter. Optional
  parts (more syntax grammars, the symbols font, the remote server) are downloaded only when you ask.
- **Native and small.** One program: no Node, no browser engine. The Linux release binary is about 45 MB without
  its optional components.
- **If you use VS Code, you already know Ferrum.** Ferrum rebuilds the VS Code experience natively, in Rust:
  the same layout (activity bar, side bar, editor groups, panel, status bar), the same default keybindings,
  the command palette, Quick Open, `settings.json` with VS Code's setting names for the commands Ferrum has,
  and VS Code colour themes. It is not a fork of VS Code and does not run VS Code extensions.
- **Fast, not only small.** The first frame is on screen about 20 to 26 ms after the process starts, and a
  full redraw of the window takes about 4 ms on the CPU; typing redraws only the parts of the window that changed.
- **You stay in control of the agent.** Follow the agent: an editor at the side (or a peek in the chat) shows
  the file it is reading or writing, live. Permission cards ask before what it wants to do. Review shows every
  file a turn changed with a diff per hunk: keep it, or revert a hunk, a file or the whole turn. A message you
  send while it works is queued, or put into the running turn with Send Now.
- **Keys stay out of the agent's reach.** The agent asks for a key by name; Ferrum makes the request and adds
  the key. The key is never in the agent's chat, files, environment or command output.
- **WSL-first on Windows.** The editor runs on Windows. A small server runs inside your WSL distribution and
  does the file, git, language-server and terminal work there. Typing never crosses the link.
- **Two modes, one window.** The editor with the agent chat beside it, and Agent Mode: a chat list and the
  chat, with no editor on screen. Ctrl+Alt+E switches in both directions at any time, in the same window and
  process, with no restart; the chat you are in, its agent session and a running turn carry on.

Memory, measured for this README on 2026-12-09: a release build from source on Ubuntu 24.04 under WSL2, a
real window drawn by the CPU renderer, idle for 20 seconds, the folder not trusted (so no language server and
no agent ran), three runs each, lowest to highest:

| State | Resident (RSS) | Proportional (PSS) | Private, not file-backed |
|---|---|---|---|
| Agent Mode, no project | 37.0 to 38.1 MB | 32.4 to 33.5 MB | 3.9 to 4.0 MB |
| Editor, this repository open | 40.1 to 41.9 MB | 33.5 to 34.9 MB | 5.9 to 6.0 MB |
| Editor, this repository open, one 6,228-line Rust file shown | 57.5 to 59.7 MB | 50.9 to 52.8 MB | 20.8 to 21.2 MB |

About 24 to 29 MB of each resident figure is file-backed pages, mostly the program file itself, and about
9 MB is the window's shared buffers. Start-up, measured on 2026-12-14 the same way (release build, Ubuntu 24.04
under WSL2, CPU renderer, a fresh profile, five runs each, from process start to the first painted frame): 21 to
26 ms with this repository open in the editor, 17 to 21 ms in Agent Mode. Not measured on macOS.

### Compared with VS Code and Zed

Measured on Windows 11, median of five runs each:

| | Ferrum 0.1.3 | Zed 1.32.0 | VS Code 1.147.0 |
|---|---|---|---|
| Window on screen after start | 97 ms | 324 ms | 422 ms |
| Start-up work finished | 1.3 s | 5.3 s | 8.4 s |
| Memory in use (working set) | 79 MB | 689 MB | 1,393 MB |
| Memory private to the editor | 16 MB | 108 MB | 1,073 MB |
| Idle CPU, share of one core | 0.05% | 1.5% | 0.47% |
| Processes | 1 | 2 | 11 |

Each editor opened the same empty folder with a fresh profile and no extensions; one warm-up run was discarded,
then five runs were kept. Memory was read after 60 seconds idle and summed over every process the editor
started; idle CPU is the 30 seconds after that. VS Code was opened with no Welcome tab, so that all three show
an empty window. An empty folder is the lightest case for every editor: a real project with language servers
raises all three. The full method and its limits are on the
[comparison page](https://ferrum.brainrack.dev/compare/).

These figures differ from the Linux ones above because they measure different things on a different system: a
visible window on Windows, not the first painted frame, and the Windows working set, not resident memory on
Linux.

## Who it's for

- **You work with Claude Code or Codex every day** and want them inside the editor, with permission cards,
  review of every change, handoff instead of compaction, and API keys the agent never sees.
- **You like VS Code but not its weight**: Ferrum keeps the layout and keybindings, starts in a few tens of
  milliseconds and stays around 40 MB.
- **You are on Windows with WSL**: Ferrum runs on Windows and does the work inside WSL.
- **Your machine has no GPU, or you care about battery**: no GPU needed, and an idle window uses no CPU.

Not there yet: no debugger, no VS Code extensions, and syntax colours for fewer languages than VS Code
(PHP, Vue, Java, C# and Ruby are not coloured yet).

## Features

Every line describes code that is in the tree today.

**Editor**
- VS Code-style layout, default keybindings, command palette and `settings.json` names. VS Code themes load.
- Multiple cursors, an undo tree, find and replace, word wrap, folding, a minimap, split editors.
- Syntax highlighting (tree-sitter) for Bash, C, C++, CSS, Go, HTML, JavaScript, JSON, Markdown, Python,
  Rust, TOML, TSX, TypeScript and YAML.
- Explorer, Quick Open, search and replace across a folder, Settings, four built-in themes, a terminal.
- Source Control for git: status, staging, inline diff.
- Language servers (LSP): diagnostics, completion, hover, signature help, go to definition, rename,
  formatting, code actions. Any language with a language server works (for example rust-analyzer, ty or pyright,
  typescript-language-server, gopls, clangd, intelephense for PHP); you install the servers yourself.
  Highlighting covers the languages listed above; other languages get the language server's features without
  colours for now.
- Crash recovery: unsaved changes are journaled and offered again after a crash. On by default.
- Workspace trust: an untrusted folder starts no language server and no agent.

<p align="center"><img src="assets/screenshots/editor-light.png" width="80%" alt="The same editor window in the built-in Ferrum Light theme"></p>

**AI agents** (more in "Built-in AI agents")
- Claude Code and Codex in a chat. Any other agent that speaks the Agent Client Protocol (ACP) can be added
  in the user setting `ferrum.agent.customAgents`: an `id`, a `name` and the `command` that starts it.
- Permission cards for what the agent asks to do. Pickers for the agent's own mode, model and effort. The model menu shows the agent's version and can run its update.
- Review: the files a turn changed, with a diff per hunk. Revert a hunk, a file or the whole turn.
- A turn that changed files ends with one card: the files, how much changed, whether it was tested, what
  Undo cannot undo, and Review, Keep and Undo. The Activity list is closed until you open it.
- Follow-up messages: a message sent while the agent works is queued and sent when the turn ends. Send Now
  puts it into the running turn (Claude Code and Codex).
- Follow the agent: an editor group at the side, or a peek in the chat, shows the file the agent is reading
  or writing. Off until you turn it on.
- Handoff instead of compaction, to save tokens: a meter shows how full the agent's context is. "Start Fresh
  with Handoff" asks the agent for short notes when the turn ends, adds Ferrum's own
  record of the chat (files changed, commands run and failed), lets you review and edit the document, and
  starts a new chat from it, with the same agent or another one ("Continue the handoff with..."), so a long
  chat is never compacted. Automatic handoff: set `ferrum.agent.handoff.auto` to a percentage (for example 80)
  and Ferrum offers the handoff when the context gets that full, or starts it by itself when
  `ferrum.agent.handoff.confirm` is off. The old chat stays in History, read-only; "Save Handoff to Project..."
  keeps the document in the folder.
- History: the past chats of a folder are listed and can be resumed. The open chat returns after a restart.
- Agent Customizations: one view of the MCP servers, skills, plugins, commands, subagents, hooks and
  instruction files that Claude Code and Codex load. It shows them and changes them: add and test an MCP
  server, create a skill, command or subagent, switch Claude Code's items on and off. Codex has fewer actions.
- Routines (prompts that run on a schedule), `@` files, dropped files, pasted images, the agent's `/`
  commands, and inline chat in the editor with Ctrl+I.
- Worktree disk space: Source Control lists the repository's git worktrees with their size on disk and
  whether each is safe to delete; a button frees the space of the safe ones, after a confirmation. When the
  worktrees of Claude Code and Codex pass 5 GB (a setting), the status bar and one notification say so. The
  chat's "···" menu opens the list too.

<p align="center"><img src="assets/screenshots/chat-review.png" width="100%" alt="Review beside the editor: the file an agent's turn changed, the summary line &quot;Not tested · 1 warning&quot;, and the added lines as a diff with Keep, Revert This Turn, Revert File, Mark Reviewed and Revert buttons; the editor shows the same lines marked"></p>

**Agent Mode**
- The same window as a chat list, the chat, and file changes as cards with a diff. No editor is on screen
  and none of its services run (language servers, git, file index).
- A chat without a project gets a private scratch folder. Ctrl+Alt+E switches to the editor, keeping the chat.
- Switch at any time: Ctrl+Alt+E in both directions, the "Agent mode" button in the editor's title bar and
  "Open in editor" in Agent Mode's, or the commands "Switch to Agent Mode" and "Open in Editor" in the command
  palette. `ferrum --agent` starts a window in Agent Mode, `ferrum --ide` in the editor. The window and the
  process stay the same, and so do the folder, the chat, its agent session and a turn that is running. The
  first switch to the editor starts the editor's services for the folder and restores its tabs; switching
  back stops them again, keeps files with unsaved changes open and leaves terminals running. A window in a
  collaboration session cannot switch to Agent Mode.

| The editor, with the chat beside it | Agent Mode, the same chat |
|---|---|
| <img src="assets/screenshots/chat.png" alt="The editor with the agent chat at the right: the question, the agent's answer, its Read and Edit tool rows, the line &quot;You allowed it&quot;, and one card for the turn with the changed file, &quot;Not tested&quot; and the buttons Review, Keep and Undo; the editor shows the lines the agent added to src/table.rs"> | <img src="assets/screenshots/agent-mode.png" alt="Agent Mode with the same chat: a chat list with three chats at the left, the conversation with a file-change card in the middle, and the Changes pane with the diff of src/table.rs at the right"> |

**Vault**
- API keys are kept in one encrypted file. An agent names a key; Ferrum makes the HTTP request, adds the key,
  asks you before every change and masks the key in the answer. Access is per folder, off until you allow it.
- What unlocks the file, shown in the Vault view as **Protection** and in Settings under "Protect the Vault
  with":
  - **Windows Credential Manager** (Windows default): the file's key is kept there; the API keys themselves
    are only in the file. Each vault has its own entry. On macOS the Keychain plays this part.
  - **Passphrase**: typed once per run. The only choice on Linux.
  - **Windows Hello**: your PIN, face or fingerprint. The file's key is stored nowhere: it is unlocked by a
    key in the TPM, and each unlock shows the Windows Hello prompt. You also get a recovery key, shown once,
    for when Windows Hello cannot be used (a PIN reset, a new computer). **Use Windows Hello** in the Vault
    view switches to it; Lock When Idle locks it again after 5, 15 or 60 minutes without use;
    Windows Hello starts at 15 minutes when no time is set.
- The Protection row says whether the vault is locked and has Lock or Unlock right there; while it is
  locked the folder switches are dimmed.
- Agents never unlock the vault: while it is locked, an agent's request is refused and Ferrum offers you
  Unlock. No agent can bring up the Windows Hello prompt through Ferrum.
- **A daily budget per key** ("Calls per 24 hours", empty for no limit). Past it, every agent call with that
  key waits on a card with Stop or Allow More, so a runaway agent cannot use up an API's quota. The agent is
  never told the numbers; the key's row shows how many calls it made in the last 24 hours. The budget and
  the count are kept inside the vault: an edit of the vault's plain files can lower a budget, never raise
  or remove it, and cannot take a call off the count.
- **Path rules per key** (the key's form, "Path rules"; or **Path Rules...** in a key's menu). Each rule is a
  method, a path under the key's address and a decision: `GET /customers/*` allow, `GET /customers/export`
  ask, `* /admin/**` block. `*` stands for one part of the path, `**` at the end for everything below. Once a
  key has rules, a read runs without a card only when a rule allows it; every other read asks, and a blocked
  path is refused. Rules only narrow: a change still always asks, and so does a protected environment. A card
  for a read that no rule allows offers **Always Allow** with the exact rule it would add, for example
  `GET /customers/*`. What the rules do not do:
    - An allowed path such as `GET /customers/*` still lets an agent read every customer, one at a time. The
      daily budget limits how many; the call log shows them.
    - The allow rules are the boundary. An ask or block rule under a wider allow rule (`/reports/*` allowed,
      `/reports/export` asked) also catches the usual other spellings of its path (capitals, `%` escapes, a
      trailing `/`, a format such as `.json`, leading zeros of a number), but a service may accept a
      spelling Ferrum does not recognise. List the allowed paths one by one where that matters.
    - A service that picks the operation from the query (`/graphql?query=...`, `/api?action=export`) has one
      path for everything: rules cannot tell its operations apart. Leave such a key on "ask".
    - An older Ferrum does not know the rules and does not apply them.
    - The rules are settings of the key, not secrets: an agent can find out which paths ask or are blocked.
- **Who may use a key.** Select a key in the Vault view. The card under it asks "Who may use this key in
  this folder?" and has three switches: **Agents**, **Vault terminals** and **Reads without asking** (a
  setting of the key itself, so it counts in every folder). Each changes only its own setting, and turning
  one on asks first where the menu would.
- **Vault terminals: your own programs can read through a key.** Run **New Terminal with Vault** and start
  your dev server in it. It is behind the arrow beside **+** in the terminal panel, the **New Vault Terminal**
  button of the Vault view, the Terminal menu, the terminal's right-click menu and the command palette. The terminal gets `FERRUM_VAULT_URL`, an address on the
  computer the terminal runs on (`http://127.0.0.1:...`). A request to
  `$FERRUM_VAULT_URL/<key name>/<path>` goes to the address stored with that key; Ferrum adds the key, so
  your program and its `.env` file never hold it.
    1. In the key's menu choose **Allow in Vault Terminals...** This is a switch per key and folder, off by
       default and separate from the agents' switch. No settings file and no file of a repository can turn
       it on. It goes off when the key's address changes. The card under the selected key shows whether it is
       on.
    2. Choose **Use in Dev Server...** and name the variable your app reads the service's address from, for
       example `STRIPE_BASE_URL`, and, if the app insists on a key, one for a fake key, for example
       `STRIPE_API_KEY`. Terminals already open keep their old variables.
    3. Open a new Vault terminal and run, for example, `npm run dev`, or try
       `curl "$STRIPE_BASE_URL/v1/customers"`.

  What to know:
    - **Reads only for now.** GET and HEAD run when the key's rules let them run without asking. Everything
      else is refused and nothing is sent: changes, reads set to ask, paths no rule allows, protected
      environments, a spent daily budget (agents and terminals share it).
    - Your app must let you change the API's base URL. It is not for database passwords or anything that is not
      an HTTP API.
    - Every program you run in that terminal can read whatever the switch allows, without asking you. An agent
      you start there has the address too.
    - **The real key must not be in your app's settings any more.** When a program in the terminal sends a stored
      key itself, for example from an old `.env` file, that request is refused, the address of that terminal is
      off for good and Ferrum tells you. Remove the key there and open a new Vault terminal. Without this a
      program could try out guesses at your keys.
    - The switch is stored in the vault file. Someone who can replace that file (`vault.bin`) with an older copy of
      it, from a time when the switch was on, turns the switch on again once you restart Ferrum and unlock.
    - An answer is cut at 1 MiB, and nothing is streamed.
    - The address stops working when the terminal's shell ends, when Ferrum closes, when you turn Vault off,
      leave the folder or remove its trust, and while you share the window. While the vault is locked, requests
      are refused and Ferrum offers you Unlock.
    - On Linux only programs started in that terminal are let in; one that detaches itself completely, runs
      in a container, or runs in a tmux server started elsewhere is refused. A program that Ferrum may not look
      into, and that shares a connection with a program of the terminal, is not noticed. On Windows a caller
      from outside is counted, not refused yet. On macOS callers are not checked. There, another program of
      yours that learns the address can use it.
    - In WSL, SSH and container windows the terminal runs on that host, and so does the address: a port of
      that host which only programs started in that terminal may use, whatever system you run Ferrum on. What
      they ask comes to your computer, Ferrum adds the key here, and the key never goes to the host. The
      switch is per folder there too, separate from a folder of the same path on your computer. The switch does
      not protect against the remote host itself, which tells Ferrum which folder it is. The address
      ends when the connection is lost: reconnect, then open a new Vault terminal. An older Ferrum server on
      the host gives none until you reconnect to update it.
- Add a key with a name, an address (or a pasted `curl` line) and the key.
- **Ask the agent to set up a key.** Tell Claude Code or Codex in chat what you need, for example "add a key
  for the staging API". The agent fills in the name, the address and how the key is sent. Ferrum shows this as
  a row in the chat, "Claude Code proposes a key", with the warning "The agent wrote this. Your key will be
  sent to this address: check it." **Review in Add key…** opens Ferrum's Add key form with those fields filled
  in. You type the key there and save. The agent never sees the key: later it uses the key by its name, and
  Ferrum adds the key to the request. On by default; turn it off with "Agents may propose keys"
  (`ferrum.vault.agentsProposeKeys`). A turn shows at most 3 proposals.

<p align="center"><img src="assets/screenshots/vault.png" width="100%" alt="The Vault view protected by Windows Hello: the Protection row reads &quot;Protection: Windows Hello (TPM).&quot; with Lock and Change... under it, then four keys named staging-api, payments-test, maps and search-index; the first is selected and shows the card &quot;Who may use this key in this folder?&quot; with switches for Agents, Vault terminals and Reads without asking, then its address, how the key is sent and the allowed methods. No key value is shown anywhere"></p>

<p align="center"><img src="assets/screenshots/vault-locked.png" width="100%" alt="The same vault locked: a lock icon with &quot;Locked. Unlocks with Windows Hello.&quot;, the links Unlock with Windows Hello and Unlock with Recovery Key..., and the key switches dimmed"></p>

**Terminal in chat**
- "Terminal" in the chat's agent menu runs your own shell in the chat area. Each terminal chat is listed in
  History, and Review lists the files that changed in the folder while it ran.
- An ended terminal chat keeps its screen and scrollback while Ferrum runs. The screen is never written to
  disk: after a restart the chat is still listed, without its screen.

<p align="center"><img src="assets/screenshots/terminal-chat.png" width="100%" alt="The Terminal entry running a shell in the chat area beside the editor, with the output of two commands"></p>

**Remote**
- Open a folder in WSL, on an SSH host or in a running container. A small server does the file, git,
  language-server and terminal work there (see "Remote").

**Light on resources**
- Redraw only on change: no render loop, no idle timer. Tests fail when an idle window wakes up at all.
- No GPU needed: the CPU renderer is the default on Windows and inside WSL. Memory: the table above.
- No background network: no connection at start-up and no update check.

**Optional features and components**: install or switch on only what you need
- Six built-in features can each be switched off with no restart: Agents, Terminal in chat, Collaboration,
  Vault, Remote development and Language servers. A switched-off feature has no commands, threads or
  network use. Collaboration starts off; the others start on.
- Components (syntax grammars, the symbols font, the remote server) are separate files in a release package,
  downloaded only when you ask and checked against a SHA-256 compiled into the editor.
- These are parts of Ferrum, not extensions: there is no extension system.

**Collaboration** (experimental, off by default)
- Share a window's folder over a LAN, a Tailscale network or SSH with one invite link; the host approves
  each person. Guests browse, search, edit the same files together and follow each other's cursors.

## Built-in AI agents

Claude Code and Codex are separate products. You install them and sign in to them yourself; Ferrum starts the
one you installed, in your folder, and shows its work in a chat. Ferrum stores no API key or login for them.
Any other agent that speaks the Agent Client Protocol can be added in the settings.

An agent runs with your user's permissions. Ferrum relays its permission questions and lets you review and
revert the file changes it made in the folder. It cannot confine the agent to the folder and cannot undo the
commands it ran.

**Agent Mode** is a second way to use the same window: a chat list, the chat, and file changes shown as cards
with a diff, with no editor on screen. It starts none of the editor's services (language servers, git, file
index) until you switch to the editor with Ctrl+Alt+E.

**The Vault** keeps API keys in an encrypted file, so an agent can call an API for you without holding the
key. The agent names a stored key and Ferrum makes the HTTP request itself: it adds the key, sends only to
the address stored with it, asks you before every change, and masks the key in the answer. Agent access is
per folder: an agent can use a key only in a trusted folder where you switched that key on, no repository
file can switch it on, and chats in Agent Mode get no Vault access unless you turn that on.
On Windows you choose how the vault unlocks: its key in Windows Credential Manager (the default), a
passphrase, or Windows Hello (your PIN, face or fingerprint, with a key in the TPM and a recovery key).
Each key can have a budget, "Calls per 24 hours": past it, every agent call with that key waits for you
(Stop, or Allow More), so a runaway agent cannot use up an API's quota while you are away.
A key can also have path rules: which paths an agent may read without asking, which always ask and which
are refused. They narrow what a key allows; they do not confine the agent or the service behind the key.

Checked against the real Claude Code on Linux (WSL) only; not run against the real Codex, on Windows or on
macOS.

## Install

Download the installer for your system from the [latest release](https://github.com/ssc197/ferrum/releases/latest):
an MSI or a portable zip for Windows, a DMG or a zip for macOS (Apple silicon), a `.deb` or a
`tar.gz` for Linux. Check a download against the release's `SHA256SUMS.txt`. The builds are not code-signed:
Windows SmartScreen may warn (**More info → Run anyway**), and on macOS the first start needs right-click →
**Open**. You can also build from source (below).

The packaging is in the tree: an MSI and a portable zip for Windows, a DMG and a zip for macOS, a `.deb` and a
`tar.gz` for Linux.
`packaging/guides/INSTALL.md` describes them, including what a first start asks and how to install on an
offline machine; the packages ship it as `INSTALL.md`.

## Build from source

| System | Status | How to build |
|---|---|---|
| Windows 10 or 11, x64 | works, used daily by the author | [Windows](#windows) |
| Linux, x86_64 | builds; tested under WSL only | [Linux](#linux) |
| macOS | builds and launches; tested on one Apple Silicon Mac | [macOS](#macos) |

No Rust toolchain version is pinned; the crates use the 2024 edition, so use a current stable Rust. A build
with the default features carries the grammars and the symbols font inside the binary. It does not carry the
remote server (see "Build the remote server").

### Windows

1. Install Rust from <https://rustup.rs> (`rustup-init.exe`, the default `stable-x86_64-pc-windows-msvc`).
2. Install the Visual Studio Build Tools with the "Desktop development with C++" workload (the MSVC compiler,
   the linker and the Windows SDK). The tree-sitter grammars are C and need it.
3. Install Git for Windows.
4. Clone, build and run, in PowerShell. Use a Windows drive: building across `\\wsl$` is very slow.

   ```powershell
   git clone https://github.com/ssc197/ferrum
   cd ferrum
   cargo build --release -p ferrum
   .\target\release\ferrum.exe
   ```

   `.\build-windows.ps1` makes the same release build through the build script.
5. A quick test: `cargo test -p ferrum-vault --lib`. `cargo test --workspace` does not pass on Windows today:
   some test programs fail or do not compile there.

Checked: the author builds and runs Ferrum this way on Windows 11. The quick test passed in the last recorded
Windows run.

### Linux

To build you need a C compiler (the tree-sitter grammars and the `ring` crypto library contain C), git and
Rust. No `-dev` packages, no `pkg-config` and no CMake are needed: the window-system libraries are loaded at
run time. To run you need a Wayland or X11 session and these libraries, which a desktop system normally has.

1. Install the packages. Debian or Ubuntu:

   ```sh
   sudo apt install build-essential git curl \
     libxkbcommon0 libwayland-client0 libx11-6 libx11-xcb1 libxcb1
   ```

   Fedora: the same things (`gcc`, `git`, and the libxkbcommon, Wayland client, libX11 and libxcb
   libraries). The Fedora package names were not checked.
2. Install Rust: `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`, then open a new shell.
3. Clone, build and run:

   ```sh
   git clone https://github.com/ssc197/ferrum
   cd ferrum
   cargo build --release -p ferrum
   target/release/ferrum            # or: target/release/ferrum FOLDER, or: target/release/ferrum --agent
   ```

4. A quick test: `cargo test -p ferrum-text --lib`. For the tests that cover what you changed:
   `scripts/test-changed.sh`.

Inside WSL the window comes from WSLg and the CPU renderer is used. On Linux with a native GPU driver the GPU
renderer is used (it loads Vulkan or EGL at run time); `FERRUM_RENDERER=software` forces the CPU renderer.

Checked: on Ubuntu 24.04 under WSL2 with Rust 1.100, without `pkg-config`, CMake or clang installed:
`cargo build --release -p ferrum` built, the window opened through WSLg, and `cargo test -p ferrum-text --lib`
passed. The library list is what the running program had loaded there (a Wayland session). A plain X11
session, a native GPU driver and other distributions were not tested, and X11 may need more libraries
(libXcursor, libXi, libXrandr).

### macOS

1. Install the Xcode command line tools: `xcode-select --install`.
2. Install Rust: `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`, then open a new shell.
   (`brew install rust` also works; the check below used that.)
3. Clone, build and run:

   ```sh
   git clone https://github.com/ssc197/ferrum
   cd ferrum
   cargo build --release -p ferrum
   target/release/ferrum
   ```

4. A quick test: `cargo test -p ferrum-text --lib`.

The GPU renderer uses Metal on macOS. `FERRUM_BACKEND=metal` is accepted.

Checked (2026-12-11): on one Apple M1 Mac, macOS 27.2.1, arm64, with the Xcode command line tools and Rust
1.100.1 from Homebrew (`brew install rust`; rustup was not used). `cargo build --release -p ferrum` built in
about 4 minutes from clean, and `target/release/ferrum` is a 44 MB arm64 Mach-O. Launching it opened the
window and chose the GPU renderer "Apple M1 (Metal, IntegratedGpu)"; startup to init took about 0.5 s and
resident memory was about 100 MB after 10 s idle. `cargo test -p ferrum-text --lib`: 31 passed, 1 ignored.
Two fixes were needed first: `crates/ferrum-gfx/Cargo.toml` now enables wgpu's `metal` feature on macOS
(before that the app panicked at launch with "No wgpu backend feature that is implemented for the target
platform was enabled"), and `backend_plan()` in `crates/ferrum-gfx/src/renderer.rs` now picks Metal on macOS.

File watching: the editor's watcher (FSEvents, through `notify`) reported the wrong kind of change on macOS
(a later write as "created", a replaced file as created or removed); it now decides the kind from the file's
state, and `cargo test -p ferrum-workspace --lib` passes on the Mac (112 passed; three tests that create
file names that are not UTF-8 are skipped on macOS, because APFS refuses such names).

Quick tests of the main features passed on this Mac, including the Vault with its key in the macOS Keychain and
an optional passphrase. Not tested: long sessions, remote, WSL and SSH windows. Not done: no Developer ID signing or notarization (`scripts/package-macos.sh` signs ad-hoc
only), no Intel (x86_64) build, and `cargo test --workspace` was not run.
Known gaps: the agent's folder snapshots have no watcher on macOS (they walk the folder each turn, which is
correct but slower on big folders); the file dialogs use Linux desktop services, so Ferrum's built-in dialog
opens; grammar libraries cannot be loaded from files (the macOS build carries them inside). A build from source has no server download list (see "Build the remote
server"); the release package has one.

### Build the remote server (optional)

WSL, SSH and container windows need `ferrum-server`, a static Linux program. Build it on Linux or in WSL:

```sh
rustup target add x86_64-unknown-linux-musl
scripts/build-server.sh              # prints the path, size and SHA-256 of the binary
```

A build from source has no download list, so point the editor at the server with the environment variable
`FERRUM_SERVER_BIN` (`packaging/guides/WINDOWS.md` shows it for Windows).

Checked: `scripts/build-server.sh` built a static x86_64 server on Ubuntu 24.04 under WSL2 for this README.
Connecting with a server built this way was not tried again; the aarch64 server was not built.

### Make an installer (optional)

- Windows: `.\build-windows.ps1 -Package` writes a portable zip and an MSI to `dist\`. It needs WSL, where
  it builds the Linux server and the other components, and for the MSI the WiX Toolset version 5
  (`dotnet tool install --global wix --version 5.0.2`). Without WiX it still makes the zip.
- Linux: `scripts/release-components.sh`, then `scripts/package-linux.sh --components dist/components --check`
  writes a `tar.gz` and `.deb` packages to `dist/`. No AppImage or `.rpm`.
- macOS: `scripts/package-macos.sh --components DIR --check` writes `Ferrum.app` (with the Ferrum icon) and a
  zip to `dist/`; `--dmg` adds a disk image. DIR is the Linux `release-components.sh` output of the same
  commit: its two server lines are built into the binary, so remote windows can download the server.
  `--dev-no-components` makes a development package without them. The app is signed ad-hoc only (no
  Developer ID, not notarized): on another Mac, macOS blocks the first start; allow it in System Settings >
  Privacy & Security > Open Anyway. It is built for the Mac's own architecture only.
- All three at once: the workflow `.github/workflows/release.yml` (Actions > Release) builds the components
  once and the three sets of packages from them. Run by hand it keeps the packages as workflow artifacts; for a
  pushed tag `v<version>` it also collects them, with `SHA256SUMS.txt`, in a draft release that a person
  publishes (`scripts/draft-release.sh`; a published release is never changed). On a Windows machine without
  WSL, `.\build-windows.ps1 -Package -ComponentsDir DIR` takes the components from a Linux build's directory
  the same way. The header of the workflow file says how to use it. It has not run on GitHub yet.

Checked: the author builds the Windows zip and MSI on Windows 11. The Linux packages were built and checked on one
machine earlier; `packaging/guides/INSTALL.md` describes the packages.
`scripts/package-macos.sh --check --dmg` was run on one Apple M1 Mac (2026-12-11) and its check passed.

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

A build from source has no download list: see "Build the remote server". The download from the release
page has not been verified yet.

## Documentation

- [Installing](packaging/guides/INSTALL.md) and [Windows](packaging/guides/WINDOWS.md): the user guides the
  packages ship.
- [The `ferrum` crate](crates/ferrum/README.md): how the editor's source is organised.

## Security

Please report security problems privately through GitHub's "Report a vulnerability" on this repository, not in
a public issue. See [SECURITY.md](SECURITY.md).

## Contributing

Issues and pull requests are welcome: open a [bug report or feature request](https://github.com/ssc197/ferrum/issues/new/choose),
and see [CONTRIBUTING.md](CONTRIBUTING.md) for how to send a change.

Before you send a change, run the tests for what you touched: `scripts/test-changed.sh`. Running every test takes hours; the script picks the ones that cover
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
