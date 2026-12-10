# Ferrum on Windows

Notes for using Ferrum on Windows 10 / 11 (x64): where things are, how the terminal, files and
WSL behave, and the known limits. `INSTALL.md`, shipped beside this file, covers installing,
updating and uninstalling.

## What is in the package

The MSI installs into `%LOCALAPPDATA%\Programs\Ferrum`; the portable zip unpacks to any folder.
Both hold `ferrum.exe`, the `features\` folder (install choices), the font and licence files and
`THIRD-PARTY-NOTICES.txt`. The package's `ferrum.exe` has the syntax-highlighting grammars built
in, so no download is needed for them. The remote server for WSL and SSH is not in the package:
Ferrum asks before downloading it the first time you connect, or you can install it from a file
(see "Components and offline machines" in `INSTALL.md`).

## Where things live

| What | Where |
|---|---|
| Settings, keybindings, themes, state, trust decisions | `%APPDATA%\ferrum` (override: `FERRUM_CONFIG_DIR`) |
| Install (MSI, per user) | `%LOCALAPPDATA%\Programs\Ferrum` |
| Downloaded components | `%LOCALAPPDATA%\ferrum\components` (override: `FERRUM_COMPONENTS_DIR`) |
| Scratch folders of chats without a project | `%LOCALAPPDATA%\Ferrum Scratch` |
| Deleted files | Recycle Bin (setting `files.enableTrash`, default on) |

## Starting from a terminal

`ferrum.exe` is a GUI-subsystem program, so PowerShell does not wait for it: output of `--help` or
`--version` appears after the next prompt. Redirect it to wait for it:
`ferrum.exe --help 2>&1 | Out-String`. With the MSI, `ferrum .` opens the current folder in a new
terminal (the installer puts Ferrum on your user PATH unless you passed `ADDTOPATH=0`).
`ferrum --agent` opens Agent Mode. Set `FERRUM_LOG_STARTUP=1` to print the first-frame time to
stderr.

## Behaviour on Windows

- **Renderer.** `"auto"` is the CPU renderer presented through GDI; no GPU is required. The user
  setting `ferrum.window.renderer` (Settings, Appearance, Renderer) takes `"auto"` (default),
  `"cpu"` or `"gpu"` and applies the next time Ferrum starts; a folder's settings cannot set it.
  `FERRUM_RENDERER=gpu|software|auto` overrides the setting. If the GPU renderer cannot start,
  Ferrum uses the CPU renderer and says so once. Help, About shows the renderer in use.
- **Terminal.** The terminal uses ConPTY. The shell comes from your user settings
  `terminal.integrated.shell.windows` and `terminal.integrated.shellArgs.windows`, or from the
  profile named by `terminal.integrated.defaultProfile.windows` in
  `terminal.integrated.profiles.windows`, for example
  `{"path": "C:\\Windows\\System32\\wsl.exe", "args": ["-d", "Ubuntu"]}` or
  `{"source": "WSL", "distro": "Ubuntu"}` (`"source"` also takes `"PowerShell"`, `"Git Bash"` and
  `"Command Prompt"`). Without a setting Ferrum uses PowerShell 7, then Windows PowerShell, then
  `cmd.exe`. A folder's own settings can never choose the shell. Closing a terminal ends the shell
  and everything it started.
- **Programs** Ferrum starts (git, language servers, shells) are resolved to an absolute path
  first: only absolute `PATH` entries (never the current or application folder), `.com` and `.exe`
  through `PATHEXT`. Batch files (`.cmd`, `.bat`, such as npm shims like
  `typescript-language-server.cmd`) are used only when the setting names the extension, and never
  inside an untrusted folder.
- **Files.** Device names (`NUL`, `CON`, `COM1`, ...), `\\.\` device paths, named pipes and
  alternate data streams are never opened as files. Saving uses `ReplaceFileW`, which keeps the
  file's ACL, attributes, streams and creation time.
- **Workspace trust.** Drive and share roots and their direct children, `X:\Users`,
  `X:\Users\<name>`, your profile, `%APPDATA%`, `%LOCALAPPDATA%`, `%SystemRoot%`, `Program Files*`,
  `%ProgramData%`, `$Recycle.Bin` and `System Volume Information` cannot be marked trusted.
  Paths compare case-insensitively after resolving junctions, symlinks and 8.3 names. Network
  shares get a note that their identity is weaker.
- **File dialogs.** File > Open Folder, Open File and Save As show the standard Windows dialog.
  The window keeps repainting but is disabled while the dialog is open. Set
  `files.simpleDialog.enable` to `true` to use Ferrum's built-in path prompt instead (drive
  letters, `\\server\share\`; an empty text lists the drives).
- **Git.** Git's own `safe.directory` ownership check applies: repositories on FAT32, exFAT or
  some shares show as no repository. Ferrum sets `core.longpaths=true` and runs no askpass
  program.

## WSL

Ferrum for Windows opens folders inside a WSL distribution through a small Linux server that it
installs there.

- Command palette: *Connect to WSL*, *Connect to WSL using Distro...*, *Reopen Folder in WSL*.
  From a terminal: `ferrum --remote wsl+Ubuntu /home/you/project` (the folder is a Linux path).
  Opening a `\\wsl$\<distro>\...` or `\\wsl.localhost\...` folder offers to reopen it in WSL; the
  choices *Always Reopen WSL Folders in WSL* and *Never Ask to Reopen WSL Folders in WSL* remember
  your answer.
- The first connection asks before downloading the server (a component, checked against the size
  and SHA-256 built into `ferrum.exe`), then installs it in the distribution under
  `~/.ferrum-server/<version>-<hash>/` with a `ferrum .` launcher in `~/.ferrum-server/bin`.
  A second connection needs no download. WSL itself must be installed.
- Agent Mode on a WSL project: `ferrum --agent --remote wsl+Ubuntu /home/you/project`. The agent
  runs inside the distribution. If your agents are installed only in WSL, the setting
  `ferrum.agentMode.scratchHost` says where chats without a project run.
- **The Linux build of Ferrum inside WSL** (WSLg): there is usually no desktop portal and no
  zenity, so Ferrum shows the Windows file picker through `powershell.exe`, and translates the
  answer with `wslpath`. The first dialog takes a second or two (the status bar shows "Waiting for
  the file dialog"; click it to close the dialog). Set `"ferrum.dialogs.wslWindowsPicker": false`
  in your user settings to use the built-in dialog instead.

## SSH and containers

*Connect to Host...* and *Add New SSH Host...* use the hosts in your `.ssh\config`;
`ferrum --remote ssh-remote+<host> /path` connects directly. *Attach to Running Container...*
opens a container. *Recent Remotes...* lists earlier places. All of them need the Remote
development feature (on by default).

## Features and Agent Mode

Features (Agents, Terminal agents, Collaboration, Vault, Remote development, Language servers)
are chosen at the first start and can be changed in Extensions, Built-in. For the install
properties that set them (`COLLABORATION=1`, `AGENTS=0`, ...) see `INSTALL.md`.

The Start menu entry **Ferrum Agent** opens Agent Mode (`ferrum.exe --agent`). Ctrl+Alt+E switches
between Agent Mode and the editor; Ctrl+Alt is AltGr on many European keyboard layouts, so rebind
`ferrum.mode.openInEditor` and `ferrum.mode.agent` in `keybindings.json` if it gets in the way. With
Agents off, the entry opens the editor and says "Agents is turned off." with Turn on and Cancel.

## Known limits

- The packages are unsigned: SmartScreen warns on first run (see `INSTALL.md`).
- **File watcher overflow.** Windows drops a folder's change watch when thousands of changes
  arrive at once in one folder (a large checkout), and Ferrum is not told. Collapse and expand the
  folder, or run *Refresh Explorer*.
- **Child process containment.** The shells, git and language servers Ferrum starts are placed in a
  Windows Job Object right after they are created, so that closing Ferrum or the terminal ends
  them. A process that a child starts in its first microseconds can escape it, and a program that
  breaks away from the job on purpose survives.
- **OSC 7.** A shell reports its directory as `file:///C:/...`, which Ferrum understands;
  PowerShell does not send it by default.
- **Symbolic links** in copied folders are recreated only with Developer Mode (or the symlink
  privilege); otherwise they are skipped and reported, never copied through.
- A language server's edit to a path on another drive or share is refused.
- Removing a syntax-highlighting library that Ferrum has loaded says "Close Ferrum to remove it."

Ferrum is an independent project and is not affiliated with Anthropic or OpenAI.
