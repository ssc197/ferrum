// All copy on the site. Source: the Ferrum README and the user guides shipped in the packages
// (packaging/guides/INSTALL.md, WINDOWS.md) and the release notes. Do not add claims they do not make.
// Inline markup: `code` and **bold** (see src/rich.tsx).

export const LINKS = {
  repo: 'https://github.com/ssc197/ferrum',
  latest: 'https://github.com/ssc197/ferrum/releases/latest',
  releases: 'https://github.com/ssc197/ferrum/releases',
  issues: 'https://github.com/ssc197/ferrum/issues',
  newIssue: 'https://github.com/ssc197/ferrum/issues/new/choose',
  security: 'https://github.com/ssc197/ferrum/security',
  license: 'https://github.com/ssc197/ferrum#license',
  buildFromSource: 'https://github.com/ssc197/ferrum#build-from-source',
  install: 'https://github.com/ssc197/ferrum/blob/main/packaging/guides/INSTALL.md',
  windowsGuide: 'https://github.com/ssc197/ferrum/blob/main/packaging/guides/WINDOWS.md',
  contributing: 'https://github.com/ssc197/ferrum/blob/main/CONTRIBUTING.md'
};

export const VERSION = '0.1.3';

export type Tile = { title: string; body: string };

export const WHY: Tile[] = [
  {
    title: 'Agents built in, natively',
    body: 'Ferrum speaks the Agent Client Protocol (ACP) through its own client, written in Rust. Claude Code and Codex connect through built-in bridges that talk to the `claude` and `codex` programs you installed: no Node.js, no plugin, no adapter to download. Any other ACP agent can be added in the settings.'
  },
  {
    title: 'If you use VS Code, you already know Ferrum',
    body: 'The same layout, the same default keybindings, the command palette, Quick Open, `settings.json` with VS Code’s setting names for the commands Ferrum has, and VS Code colour themes.'
  },
  {
    title: 'Fast, not only small',
    body: 'The first frame is on screen about 20 to 26 ms after the process starts, and a full redraw of the window takes about 4 ms on the CPU; typing redraws only the parts of the window that changed.'
  },
  {
    title: 'Only what you use',
    body: 'Don’t need a feature? Switch it off with no restart: Agents, Terminal in chat, Collaboration, Vault, Remote development or Language servers. A switched-off feature has no commands, threads or network use, so Ferrum does less work and stays lighter. Optional parts download only when you ask.'
  },
  {
    title: 'Idle means idle',
    body: 'Ferrum redraws only when something changes. No render loop, no timer while nothing is pending. Tests count wakeups and fail when an idle window is not at zero. The one exception is the caret blink, which stops after 10 seconds.'
  },
  {
    title: 'No GPU needed, GPU when you want it',
    body: 'Ferrum has its own CPU renderer, the default on Windows and inside WSL. Want the GPU? Switch in Settings → Appearance → Renderer (auto, cpu or gpu, applied at the next start); if the GPU renderer cannot start, Ferrum falls back to the CPU one.'
  },
  {
    title: 'Its own GUI, in Rust',
    body: 'No GUI toolkit and no web technology: no Electron, Qt, GTK, egui or web view. Layout, widgets, text, menus and rendering are Ferrum’s own Rust code. One program, no Node, no browser engine.'
  },
  {
    title: 'The Vault: keys the agent never sees',
    body: 'The agent asks for a key by name; Ferrum makes the request and adds the key. The key is never in the agent’s chat, files, environment or command output. Unlock with Windows Hello, and give each key a daily budget.'
  },
  {
    title: 'WSL-first on Windows',
    body: 'The editor runs on Windows. A small server runs inside your WSL distribution and does the file, git, language-server and terminal work there. Typing never crosses the link.'
  },
  {
    title: 'Two modes, one window',
    body: 'The editor with the agent chat beside it, and Agent Mode: a chat list and the chat, with no editor on screen. **Ctrl+Alt+E** switches in both directions at any time, with no restart; the chat, its agent session and a running turn carry on.'
  },
  {
    title: 'Follow and review the agent',
    body: 'Watch the file the agent is reading or writing, live, in an editor at the side or a peek in the chat. Permission cards ask first. Review shows every change of a turn with a diff per hunk: keep it, or revert a hunk, a file or the whole turn. Messages sent while it works are queued, or go in now with Send Now.'
  },
  {
    title: 'Handoff instead of compaction',
    body: 'Save tokens: instead of letting a long chat be compacted, “Start Fresh with Handoff” asks the agent for short notes, adds Ferrum’s own record (files changed, commands run and failed), lets you edit it and starts a new chat from it — with the same agent or another. Set an automatic handoff at, say, 80% context.'
  }
];

export const VSCODE = {
  carries: [
    'The same layout: activity bar, side bar, editor groups, panel, status bar.',
    'The same default keybindings.',
    'The command palette and Quick Open.',
    '`settings.json` with VS Code’s setting names, for the commands Ferrum has.',
    'VS Code colour theme files load.'
  ],
  doesNot: [
    'Ferrum is not a fork of VS Code. It rebuilds the experience natively, in Rust.',
    'It does not run VS Code extensions. There is no extension system: optional parts are built into Ferrum.',
    'No debugger yet.'
  ]
};

export type Shot = { file: string; title: string; alt: string; w: number; h: number };

export const HERO_SHOT: Shot = {
  file: 'editor',
  title: 'The editor',
  w: 2560,
  h: 1600,
  alt: 'The Ferrum editor in the default Ferrum Forge theme with a small Rust project open: the Explorer, two tabs, a highlighted Rust file with the minimap, a terminal with git output and the status bar showing the branch main'
};

export const GALLERY: Shot[] = [
  {
    file: 'chat',
    title: 'The editor, with the agent chat beside it',
    w: 2560,
    h: 1600,
    alt: 'The editor with the agent chat at the right: the question, the agent’s answer, its Read and Edit tool rows, an answered permission card and the Activity list; the editor shows the lines the agent added to src/table.rs'
  },
  {
    file: 'chat-review',
    title: 'Review: every change of a turn, per hunk',
    w: 2560,
    h: 1600,
    alt: 'Review beside the editor: the file an agent’s turn changed, what Ferrum computed about the turn, and the added lines as a diff with Keep, Revert This Turn, Revert File, Mark Reviewed and Revert buttons; the editor shows the same lines marked'
  },
  {
    file: 'agent-mode',
    title: 'Agent Mode, the same chat',
    w: 2560,
    h: 1600,
    alt: 'Agent Mode with the same chat: a chat list with three chats at the left, the conversation with a file-change card in the middle, and the Changes pane with the diff of src/table.rs at the right'
  },
  {
    file: 'vault',
    title: 'The Vault: protected by Windows Hello, no key value shown anywhere',
    w: 2560,
    h: 1600,
    alt: 'The Vault view with the Protection row reading Protection: Windows Hello (TPM) with Lock and Change links, above four keys named staging-api, payments-test, maps and search-index; the first is expanded and shows its address, how the key is sent and the allowed methods; no key value is shown'
  },
  {
    file: 'vault-locked',
    title: 'The Vault locked: unlock with Windows Hello or the recovery key',
    w: 2560,
    h: 1600,
    alt: 'The locked Vault: a lock icon with Locked. Unlocks with Windows Hello., the links Unlock with Windows Hello and Unlock with Recovery Key, and the key switches dimmed; the status bar reads Vault locked'
  },
  {
    file: 'editor-light',
    title: 'The built-in Ferrum Light theme',
    w: 2560,
    h: 1600,
    alt: 'The same editor window in the built-in Ferrum Light theme'
  }
];

export const MEMORY_ROWS = [
  { state: 'Agent Mode, no project', rss: '37.0 to 38.1 MB', pss: '32.4 to 33.5 MB', priv: '3.9 to 4.0 MB' },
  { state: 'Editor, the Ferrum repository open', rss: '40.1 to 41.9 MB', pss: '33.5 to 34.9 MB', priv: '5.9 to 6.0 MB' },
  {
    state: 'Editor, the Ferrum repository open, one 6,228-line Rust file shown',
    rss: '57.5 to 59.7 MB',
    pss: '50.9 to 52.8 MB',
    priv: '20.8 to 21.2 MB'
  }
];

export const AUDIENCE = [
  '**You work with Claude Code or Codex every day** and want them inside the editor, with permission cards, review of every change, handoff instead of compaction, and API keys the agent never sees.',
  '**You like VS Code but not its weight**: Ferrum keeps the layout and keybindings, starts in a few tens of milliseconds and stays around 40 MB.',
  '**You are on Windows with WSL**: Ferrum runs on Windows and does the work inside WSL.',
  '**Your machine has no GPU, or you care about battery**: no GPU needed, and an idle window uses no CPU.'
];

export const NOT_YET = [
  'No debugger.',
  'No VS Code extensions.',
  'Syntax colours for fewer languages than VS Code: PHP, Vue, Java, C# and Ruby are not coloured yet (their language servers still work).',
  'No auto-update and no code signing yet.',
  'macOS: Apple silicon only, tested on one Mac; no Developer ID signing or notarization.',
  'Linux: tested on Ubuntu 24.04; no `.rpm` or AppImage.',
  'The built-in agents were checked against the real Claude Code on Linux (WSL) only; not run against the real Codex, on Windows or on macOS.',
  'Memory was not measured on Windows; start-up was not measured on Windows or macOS.'
];

export type FeatureGroup = { id: string; title: string; items: string[] };

export const FEATURES: FeatureGroup[] = [
  {
    id: 'editor',
    title: 'Editor',
    items: [
      'VS Code-style layout, default keybindings, command palette and `settings.json` names. VS Code themes load.',
      'Multiple cursors, an undo tree, find and replace, word wrap, folding, a minimap, split editors.',
      'Syntax highlighting (tree-sitter) for Bash, C, C++, CSS, Go, HTML, JavaScript, JSON, Markdown, Python, Rust, TOML, TSX, TypeScript and YAML.',
      'Explorer, Quick Open, search and replace across a folder, Settings, four built-in themes, a terminal.',
      'Source Control for git: status, staging, inline diff.',
      'Language servers (LSP): diagnostics, completion, hover, signature help, go to definition, rename, formatting, code actions. Any language with a language server works (for example rust-analyzer, ty or pyright, typescript-language-server, gopls, clangd, intelephense for PHP); you install the servers yourself. Other languages get the language server’s features without colours for now.',
      'Crash recovery: unsaved changes are journaled and offered again after a crash. On by default.',
      'Workspace trust: an untrusted folder starts no language server and no agent.'
    ]
  },
  {
    id: 'agents',
    title: 'AI agents',
    items: [
      'Claude Code and Codex in a chat. Any other agent that speaks the Agent Client Protocol (ACP) can be added in the user setting `ferrum.agent.customAgents`: an `id`, a `name` and the `command` that starts it.',
      'Permission cards for what the agent asks to do. Pickers for the agent’s own mode, model and effort.',
      'Review: the files a turn changed, with a diff per hunk. Revert a hunk, a file or the whole turn.',
      'Follow-up messages: a message sent while the agent works is queued and sent when the turn ends. **Send Now** puts it into the running turn (Claude Code and Codex).',
      'Follow the agent: an editor group at the side, or a peek in the chat, shows the file the agent is reading or writing. Off until you turn it on.',
      'Handoff instead of compaction, to save tokens: a meter shows how full the agent’s context is. “Start Fresh with Handoff” asks the agent for short notes when the turn ends, adds Ferrum’s own record of the chat (files changed, commands run and failed), lets you review and edit the document and starts a new chat from it, with the same agent or another one. Automatic handoff: `ferrum.agent.handoff.auto` (a percentage, e.g. 80) offers it when the context gets that full, or starts it by itself when `ferrum.agent.handoff.confirm` is off. The old chat stays in History, read-only; “Save Handoff to Project...” keeps the document in the folder.',
      'History: the past chats of a folder are listed and can be resumed. The open chat returns after a restart.',
      'Agent Customizations: one view of the MCP servers, skills, plugins, commands, subagents, hooks and instruction files that Claude Code and Codex load. Add and test an MCP server, create a skill, command or subagent, switch Claude Code’s items on and off. Codex has fewer actions.',
      'Routines: prompts that run on a schedule.',
      '`@` files, dropped files, pasted images and the agent’s `/` commands in the chat.',
      'Inline chat in the editor with **Ctrl+I**.',
      'Worktree disk space: Source Control lists the repository’s git worktrees with their size on disk and whether each is safe to delete, and cleans them up. When the worktrees of Claude Code and Codex pass 15 GB (a setting), the status bar and one notification say so.'
    ]
  },
  {
    id: 'agent-mode',
    title: 'Agent Mode',
    items: [
      'The same window as a chat list, the chat, and file changes as cards with a diff. No editor is on screen and none of its services run (language servers, git, file index).',
      'A chat without a project gets a private scratch folder. A scratch folder is not a sandbox: the agent runs with your permissions.',
      'Switch at any time: **Ctrl+Alt+E** in both directions, the “Agent mode” button in the editor’s title bar and “Open in editor” in Agent Mode’s, or the commands “Switch to Agent Mode” and “Open in Editor” in the command palette.',
      'The window and the process stay the same, and so do the folder, the chat, its agent session and a turn that is running. The first switch to the editor starts its services and restores its tabs; switching back stops them again, keeps files with unsaved changes open and leaves terminals running.',
      '`ferrum --agent` starts a window in Agent Mode (also the **Ferrum Agent** Start menu or menu entry), `ferrum --ide` in the editor. A plain first launch asks once how you want to use Ferrum; change it later with “Choose How Ferrum Starts...” (`ferrum.startupMode`).',
      '**Ctrl+N** starts a chat in the current project, **Ctrl+Shift+N** a chat without a project, **Ctrl+K** searches chats and **Ctrl+Shift+R** shows or hides the Changes pane.',
      'On many European keyboard layouts Ctrl+Alt is AltGr: rebind `ferrum.mode.openInEditor` and `ferrum.mode.agent` in `keybindings.json` if that gets in the way.',
      'Agents installed only inside WSL: `ferrum.agentMode.scratchHost` says where chats without a project run. A window in a collaboration session cannot switch to Agent Mode.'
    ]
  },
  {
    id: 'vault',
    title: 'Vault',
    items: [
      'API keys are kept in one encrypted file. An agent names a key; Ferrum makes the HTTP request, adds the key, sends only to the address stored with it, asks you before every change and masks the key in the answer.',
      'Agent access is per folder and off until you allow it: an agent can use a key only in a trusted folder where you switched that key on, and no repository file can switch it on. Chats in Agent Mode get no Vault access unless you turn that on.',
      '**Protection** (Vault view, or Settings: “Protect the Vault with”): **Windows Credential Manager** (the Windows default; on macOS the Keychain plays this part), a **Passphrase** typed once per run (the only choice on Linux), or **Windows Hello**.',
      'Windows Hello: your PIN, face or fingerprint. The file’s key is stored nowhere: it is unlocked by a key in the TPM, and each unlock shows the Windows Hello prompt. A recovery key, shown once, covers a PIN reset or a new computer.',
      '**Lock When Idle** locks the vault again after 5, 15 or 60 minutes without use; with Windows Hello it starts at 15 minutes when no time is set.',
      'The Protection row says whether the vault is locked and has Lock or Unlock right there; while it is locked the folder switches are dimmed.',
      'Agents never unlock the vault: while it is locked, an agent’s request is refused and Ferrum offers you Unlock. No agent can bring up the Windows Hello prompt through Ferrum.',
      'Each vault has its own Credential Manager / Keychain entry, so two Ferrum profiles on one machine no longer share one.',
      '**A daily budget per key** (“Calls per 24 hours”, empty for no limit). Past it, every agent call with that key waits on a card with **Stop** or **Allow More**, so a runaway agent cannot use up an API’s quota. The agent is never told the numbers; the key’s row shows how many calls it made in the last 24 hours.',
      'Add a key with a name, an address (or a pasted `curl` line) and the key.',
      '**Ask the agent to set up a key.** Tell Claude Code or Codex what you need, for example “add a key for the staging API”. The agent fills in the name, the address and how the key is sent; Ferrum shows “Claude Code proposes a key” with the warning to check the address. **Review in Add key…** opens the form with those fields filled in; you type the key there. The agent never sees it. On by default (`ferrum.vault.agentsProposeKeys`); at most 3 proposals per turn.'
    ]
  },
  {
    id: 'built-in-agents',
    title: 'How the built-in agents run',
    items: [
      'Claude Code and Codex are separate products. You install them and sign in to them yourself; Ferrum starts the one you installed, in your folder, and shows its work in a chat.',
      'Ferrum stores no API key or login for them.',
      'An agent runs with your user’s permissions. Ferrum relays its permission questions and lets you review and revert the file changes it made in the folder. It cannot confine the agent to the folder and cannot undo the commands it ran.',
      'Checked against the real Claude Code on Linux (WSL) only; not run against the real Codex, on Windows or on macOS.'
    ]
  },
  {
    id: 'terminal',
    title: 'Terminal and terminal in chat',
    items: [
      'A built-in terminal panel. On Windows it uses ConPTY, with your shell from the `terminal.integrated.*` settings or profiles (PowerShell, WSL, Git Bash, Command Prompt); without a setting, PowerShell 7, then Windows PowerShell, then `cmd.exe`.',
      '“Terminal” in the chat’s agent menu runs your own shell in the chat area. Each terminal chat is listed in History, and Review lists the files that changed in the folder while it ran.',
      'An ended terminal chat keeps its screen and scrollback while Ferrum runs. The screen is never written to disk: after a restart the chat is still listed, without its screen.'
    ]
  },
  {
    id: 'remote',
    title: 'Remote: WSL, SSH and containers',
    items: [
      '**WSL**: “Connect to WSL”, “Connect to WSL using Distro...”, “Reopen Folder in WSL”, or `ferrum --remote wsl+Ubuntu /home/you/project` from Windows. Opening a `\\\\wsl$\\...` folder offers to reopen it in WSL.',
      '**SSH**: “Connect to Host...” lists the hosts of your `~/.ssh/config`. Ferrum uses the system `ssh` and never handles your passwords, keys or host-key decisions.',
      '**Containers**: “Attach to Running Container...” for Docker or Podman. “Recent Remotes...” lists places you opened before.',
      'All three use one small static Linux program, `ferrum-server`. On the first connect Ferrum asks, downloads it (10.2 MB), checks its size and SHA-256 against the values compiled into the editor, copies it to `~/.ferrum-server/` and starts it there.',
      'It talks to the editor only through that one connection’s standard input and output: no listening port. It exits when the connection closes. An offline machine can install the server from a file.',
      'Agent Mode on a WSL project: `ferrum --agent --remote wsl+Ubuntu /home/you/project`; the agent runs inside the distribution.'
    ]
  },
  {
    id: 'resources',
    title: 'Light on resources',
    items: [
      'Redraw only on change: no render loop, no idle timer. Tests fail when an idle window wakes up at all.',
      'No GPU needed: the CPU renderer is the default on Windows and inside WSL.',
      'No background network: no connection at start-up and no update check.'
    ]
  },
  {
    id: 'settings',
    title: 'Settings, themes and renderer',
    items: [
      '`settings.json`, `keybindings.json` and `themes` live in a per-user folder (`~/.config/ferrum` on Linux, `%APPDATA%\\ferrum` on Windows); `FERRUM_CONFIG_DIR` moves it. Installing, upgrading and uninstalling never touch it.',
      'Four built-in themes, including Ferrum Forge (the default) and Ferrum Light; VS Code colour theme files load.',
      'Renderer: `ferrum.window.renderer` (Settings, Appearance, Renderer) is `"auto"`, `"cpu"` or `"gpu"`. `"auto"` uses the CPU renderer on Windows and in WSL and the GPU renderer on Linux when a graphics driver is available. `FERRUM_RENDERER=gpu|software|auto` overrides it.',
      'If the GPU renderer cannot start, Ferrum uses the CPU renderer and says so once. Help, About shows the renderer in use.',
      'On Windows, deleted files go to the Recycle Bin (`files.enableTrash`), File > Open and Save As use the standard Windows dialog, and saving keeps the file’s ACL, attributes, streams and creation time.'
    ]
  },
  {
    id: 'optional',
    title: 'Optional features and components',
    items: [
      'Install or switch on only what you need. Six built-in features can each be switched off with no restart: Agents, Terminal in chat, Collaboration, Vault, Remote development and Language servers.',
      'A switched-off feature has no commands, threads or network use. Collaboration starts off; the others start on. **Extensions, Built-in** lists them with Enable or Disable.',
      'Components (syntax grammars, the symbols font, the remote server) are separate files in a release package, downloaded only when you ask and checked against a SHA-256 compiled into the editor.',
      'Offline machines: download `ferrum-components-<version>-<system>.zip` elsewhere, extract it, then **Install from Folder...** or **Install from File...**; or point `ferrum.components.source` at a folder or a mirror.',
      'These are parts of Ferrum, not extensions: there is no extension system.'
    ]
  },
  {
    id: 'collaboration',
    title: 'Collaboration (experimental, off by default)',
    items: [
      'Share a window’s folder over a LAN, a Tailscale network or SSH with one invite link; the host approves each person.',
      'Guests browse, search, edit the same files together and follow each other’s cursors.'
    ]
  }
];

export type Release = { version: string; date: string; url: string; items: string[]; note?: string };

export const CHANGELOG: Release[] = [
  {
    version: '0.1.3',
    date: '2026-12-18',
    url: 'https://github.com/ssc197/ferrum/releases/tag/v0.1.3',
    items: [
      '**Language servers install on request.** Open a file whose language has no server on this machine and Ferrum offers to install one: rust-analyzer (Rust), ty (Python), marksman (Markdown), taplo (TOML), clangd (C and C++) and the native TypeScript server (as another choice beside `typescript-language-server`). Each is downloaded once, checked against its size and SHA-256, kept across updates of Ferrum, and works in WSL, SSH and container folders too. **Language Servers...** lists what is installed with its size, and removes it. For Go, **Install gopls with Go** builds gopls with your own Go as a task you can watch and cancel. Nothing is installed without asking, and never in a folder you have not trusted.',
      '**Vault: path rules per key.** A key can list paths with **allow**, **ask** or **block**. An agent’s read of an allowed path runs without a card, a blocked path is refused, and everything else asks as before; the card can add the path it shows as a rule. Rules only ever narrow what runs without asking: a write still asks. A key without rules behaves as before.',
      '**Vault: the daily budget cannot be lifted from outside.** A key’s “Calls per 24 hours” and its count are now kept inside the encrypted vault file. Editing or deleting the settings files next to it no longer raises a budget or resets its count; lowering it there still applies at once and waits for your confirmation.',
      '**Vault: the vault file is saved in one step.** A save that is interrupted leaves the previous file or the new one, and a vault file left under a temporary name by an interrupted save is put back at the next start.',
      '**Chat history lists every Claude Code session of a folder**, including those started in a terminal.',
      '**Agent chat follows a theme change** without a restart.'
    ]
  },
  {
    version: '0.1.2',
    date: '2026-12-13',
    url: 'https://github.com/ssc197/ferrum/releases/tag/v0.1.2',
    items: [
      '**Chat message box wraps long lines.** Long text (and long paths) no longer runs past the edge: the box grows up to 10 lines, then scrolls. Arrow keys, Home/End and clicks follow the wrapped lines; the message is sent exactly as typed.',
      '**Vault: a daily budget per key.** Each key can have “Calls per 24 hours”. Past it, every agent call with that key waits on its request card with **Stop** or **Allow more**, so a runaway agent cannot use up an API’s quota while you are away. The agent is never told the numbers. Empty means no limit.'
    ]
  },
  {
    version: '0.1.1',
    date: '2026-12-13',
    url: 'https://github.com/ssc197/ferrum/releases/tag/v0.1.1',
    items: [
      '**Vault: unlock with Windows Hello** (Windows, opt-in). The vault’s key is no longer stored anywhere: it is unlocked by a key in the TPM, so each unlock needs your PIN, face or fingerprint. A recovery key, shown once, covers a PIN reset or a new computer.',
      '**Lock and Unlock in the Vault view.** The Protection row shows the vault’s state, with Lock or Unlock right there. Key switches dim while the vault is locked.',
      '**Lock When Idle** starts at 15 minutes when Windows Hello is turned on.',
      'Agents never unlock the vault and cannot bring up the Windows Hello prompt; while it is locked their requests are refused.',
      '**Each vault has its own Credential Manager / Keychain entry.** An existing vault moves to its own entry the first time 0.1.1 opens it.',
      'A vault written by a newer Ferrum now says so and is left untouched, instead of being reported as damaged.',
      'Remote windows: the remote server is built from the same commit as the editor again.'
    ],
    note: 'Do not go back to 0.1.0 after updating: 0.1.0 cannot read the moved vault and would report it as damaged. Your keys are safe in the file; install 0.1.1 or later again to open it.'
  },
  {
    version: '0.1.0',
    date: '2026-12-12',
    url: 'https://github.com/ssc197/ferrum/releases/tag/v0.1.0',
    items: [
      'First release: an agent-first code editor written in Rust, with Claude Code and Codex built in through Ferrum’s own Agent Client Protocol (ACP) client and bridges.',
      'Windows MSI and portable zip, macOS (Apple silicon) DMG and zip, Linux `.deb` and `tar.gz`.'
    ]
  }
];

export const TERMINAL_SHOT: Shot = {
  file: 'terminal-chat',
  title: 'Terminal in chat',
  w: 2560,
  h: 1600,
  alt: 'The Terminal entry running a shell in the chat area beside the editor, with the output of two commands'
};

export const shot = (file: string): Shot =>
  [HERO_SHOT, TERMINAL_SHOT, ...GALLERY].find(s => s.file === file)!;

// Which page each "Why Ferrum" tile links to.
export const WHY_LINKS: Record<string, string> = {
  'Agents built in, natively': 'agents',
  'If you use VS Code, you already know Ferrum': 'vscode',
  'Fast, not only small': 'performance',
  'Only what you use': 'performance',
  'Idle means idle': 'performance',
  'No GPU needed, GPU when you want it': 'performance',
  'Its own GUI, in Rust': 'vscode',
  'The Vault: keys the agent never sees': 'vault',
  'WSL-first on Windows': 'remote',
  'Two modes, one window': 'agentMode',
  'Follow and review the agent': 'agents',
  'Handoff instead of compaction': 'handoff'
};

export type Faq = { q: string; a: string };

// Plain-text answers (also used for the FAQPage JSON-LD), only from the README and the user guides.
export const FAQ: Faq[] = [
  {
    q: 'Is Ferrum a VS Code fork?',
    a: 'No. Ferrum rebuilds the VS Code experience natively, in Rust: the same layout (activity bar, side bar, editor groups, panel, status bar), the same default keybindings, the command palette, Quick Open, settings.json with VS Code’s setting names for the commands Ferrum has, and VS Code colour themes. It is its own program with its own GUI, not a fork of VS Code, and it uses no Electron or web view.'
  },
  {
    q: 'Does Ferrum run VS Code extensions?',
    a: 'No. Ferrum does not run VS Code extensions and has no extension system. Its optional parts (Agents, Terminal in chat, Collaboration, Vault, Remote development, Language servers) are built in and can each be switched off. VS Code colour theme files do load, and any language server you install works.'
  },
  {
    q: 'Does Ferrum need a GPU?',
    a: 'No. Ferrum has its own CPU renderer, the default on Windows and inside WSL. On Linux with a native GPU driver the GPU renderer is used. You can switch in Settings, Appearance, Renderer (auto, cpu or gpu, applied at the next start); if the GPU renderer cannot start, Ferrum falls back to the CPU one.'
  },
  {
    q: 'How do I stop Claude Code from compacting a long session?',
    a: 'Use Handoff. A meter shows how full the agent’s context is. “Start Fresh with Handoff” asks the agent for short notes, adds Ferrum’s own record of the chat (files changed, commands run and failed), lets you review and edit the document and starts a new chat from it, with the same agent or another one, so a long chat is never compacted. Set ferrum.agent.handoff.auto to a percentage (for example 80) to have Ferrum offer it automatically, or start it by itself when ferrum.agent.handoff.confirm is off.'
  },
  {
    q: 'How can an AI agent use an API key without seeing it?',
    a: 'With the Vault. The key is kept in an encrypted file. The agent names a stored key and Ferrum makes the HTTP request itself: it adds the key, sends only to the address stored with it, asks you before every change and masks the key in the answer. The key is never in the agent’s chat, files, environment or command output.'
  },
  {
    q: 'Which AI agents work with Ferrum?',
    a: 'Claude Code and Codex are built in. You install them and sign in to them yourself; Ferrum starts the one you installed, in your folder, and stores no API key or login for them. Any other agent that speaks the Agent Client Protocol (ACP) can be added in the user setting ferrum.agent.customAgents. Ferrum was checked against the real Claude Code on Linux (WSL); it was not run against the real Codex, on Windows or on macOS.'
  },
  {
    q: 'Is Ferrum free and open source?',
    a: 'Ferrum’s source is on GitHub under your choice of the MIT licence or the Apache License 2.0, and the release downloads cost nothing. Third-party software, fonts and icons keep their own licences.'
  },
  {
    q: 'Which operating systems does Ferrum run on?',
    a: 'Windows 10 and 11 (x64) as the main target, macOS on Apple silicon, and Linux on x86_64 (a .deb for Debian and Ubuntu 24.04 or later, and a tar.gz for other distributions with glibc 2.39 or later).'
  },
  {
    q: 'Does Ferrum work with WSL?',
    a: 'Yes, WSL is built in. The editor runs on Windows and a small server runs inside your WSL distribution, doing the file, git, language-server and terminal work there. Typing never crosses the link. Ferrum asks before downloading the server the first time you connect.'
  },
  {
    q: 'Does Ferrum connect to the internet in the background?',
    a: 'No. There is no connection at start-up and no update check. Optional components (more syntax grammars, the symbols font, the remote server) are downloaded only when you ask, and checked against a SHA-256 built into the editor.'
  },
  {
    q: 'Is Ferrum ready for daily use?',
    a: 'Yes for agent work, editing and WSL projects. What is not there yet: no debugger, no auto-update and no code signing, and syntax colours cover fewer languages than VS Code (PHP, Vue, Java, C# and Ruby are not coloured yet; their language servers still work).'
  }
];
