# Installing Ferrum

Ferrum runs on Windows 10 / 11 (x64) and on Linux (x86-64, glibc). There is no macOS package.
The packages are not code-signed, so Windows warns on the first run (see "First run on Windows").
Windows details are in `README-WINDOWS.md`, shipped beside this file in the Windows packages.

Installing, upgrading and uninstalling never touch your settings. They live in a per-user folder:
`~/.config/ferrum` on Linux, `%APPDATA%\ferrum` on Windows. `settings.json`, `keybindings.json`,
`themes\` and Ferrum's state are there. Set `FERRUM_CONFIG_DIR` to use another folder.

## Windows

Files: `ferrum-<version>-windows-x86_64.msi` (installer) and `ferrum-<version>-windows-x86_64.zip` (portable).

### MSI

Double-click the `.msi`. It installs for your user only, with no administrator rights, into
`%LOCALAPPDATA%\Programs\Ferrum`, and sets up:

- Start menu shortcuts **Ferrum** and **Ferrum Agent** (`ferrum.exe --agent`, see "Agent Mode");
- `ferrum` on your user PATH, so `ferrum .` works in a new terminal;
- "Open with Ferrum" in Explorer's context menu;
- optional desktop shortcuts (off by default);
- an entry in Settings > Apps > Installed apps.

The MSI has no option dialog. Options are properties on the command line:

```powershell
msiexec /i ferrum-<version>-windows-x86_64.msi DESKTOPSHORTCUT=1 CONTEXTMENU=0 ADDTOPATH=0
```

`DESKTOPSHORTCUT=1` adds the two desktop shortcuts, `CONTEXTMENU=0` leaves out "Open with Ferrum",
`ADDTOPATH=0` leaves PATH alone. Add `/qb` for a progress bar only, or `/qn` for a silent install.
The feature properties (`COLLABORATION=1`, `AGENTS=0`, `TERMINALAGENTS=0`, `VAULT=0`, `REMOTE=0`,
`LANGUAGESERVERS=0`) are described under "Choosing features".

Update: run the newer MSI; it replaces the old version in place. Installing an older version over
a newer one is refused.
Uninstall: Settings > Apps, or `msiexec /x ferrum-<version>-windows-x86_64.msi`. This removes the install
folder, the shortcuts, the PATH entry and the context menu entry. Your settings stay.

### Portable zip

Unzip anywhere and run `ferrum.exe`. Nothing is installed or registered, and nothing is written
outside the folder except Ferrum's own settings and state folders. To update, unzip the new
version over a fresh folder; to uninstall, delete the folder.

The zip has the same layout as the MSI's install folder: `ferrum.exe`, `features\` (the install
choices), `components\` (optional components shipped with the package), and the licence notices
(`THIRD-PARTY-NOTICES.txt`, `LICENSE`).

### First run on Windows

Windows SmartScreen warns about programs that are new or unsigned ("Windows protected your PC").
It means Windows has no publisher identity for the file, not that the file is bad. If you trust
where you got it:

1. Unblock the file before running it: right-click the `.msi` or `.zip` > Properties > tick
   **Unblock** > OK, or `Unblock-File .\ferrum-<version>-windows-x86_64.msi` in PowerShell. Unblock a zip
   before unzipping it, so the files inside are unblocked too.
2. Or, when the blue window appears, click **More info**, then **Run anyway**.

No User Account Control prompt should appear (the install is per user). On a company-managed PC a
policy (AppLocker, Smart App Control, a managed SmartScreen policy) can block unsigned installers
outright; ask your administrator to allow the file.

## Linux

Files: `ferrum-<version>-x86_64.tar.gz`, `ferrum_<version>_amd64.deb`, and optional component
packages `ferrum-symbols-font_<version>_all.deb`, `ferrum-grammars_<version>_amd64.deb` and
`ferrum-server_<version>_amd64.deb`.

### .deb (Debian, Ubuntu and derivatives)

```sh
sudo apt install ./ferrum_<version>_amd64.deb ./ferrum-symbols-font_<version>_all.deb \
    ./ferrum-grammars_<version>_amd64.deb ./ferrum-server_<version>_amd64.deb
```

Name every package file you want on that one line: `apt` cannot satisfy a `Recommends` from a
local file, so the font and the grammars are installed only when they are on the command line.
Leave the server out if you do not use remote machines.

The `ferrum` package installs `/usr/lib/ferrum/ferrum`, the command `/usr/bin/ferrum`, the install
choices in `/usr/lib/ferrum/features/`, the menu entries (Ferrum, and Ferrum Agent for Agent Mode)
and icons. Licence notices are in `/usr/share/doc/ferrum/`.

Ferrum needs a glibc at least as new as the machine that built the package (the package's
`Depends` says which). `ferrum-grammars` needs `libc6 (>= 2.34)`; on an older distribution Ferrum
runs but shows plain text. The window-system libraries `libxkbcommon0`, `libxkbcommon-x11-0` and
`libwayland-client0 | libx11-6` are dependencies. With no display at all (`WAYLAND_DISPLAY` and
`DISPLAY` both unset) `ferrum` says so in one line and exits with status 1; `ferrum --version`
and `ferrum --help` need no display.

Update: install the newer `.deb` files the same way. `apt-get upgrade` does not install a newly
recommended package; name it on the command line.
Uninstall: `sudo apt remove ferrum ferrum-symbols-font ferrum-grammars ferrum-server`.

### tar.gz (any distribution, no root)

```sh
tar xzf ferrum-<version>-x86_64.tar.gz
cd ferrum-<version>-x86_64
./install.sh                                  # into ~/.local/lib/ferrum; ~/.local/bin/ferrum links to it
./install.sh --without symbols-font,server    # leave those components out
./install.sh --without grammars               # leave the syntax-highlighting libraries out
~/.local/share/ferrum/uninstall.sh            # remove again (or ./install.sh --uninstall)
```

`PREFIX=/some/dir ./install.sh` installs elsewhere. `--without` takes a comma-separated list of
`symbols-font`, `server` and `grammars`. Uninstalling removes only what `install.sh` wrote:
components Ferrum downloaded into `~/.local/share/ferrum` and your settings stay.

Make sure `~/.local/bin` is on your PATH. You can also run `./ferrum` straight from the unpacked
folder without installing. The window opens with Wayland or X11, whichever is available.

If `install.sh` was interrupted while replacing an older install and a later run refuses with
"was not put there by this installer", move the old `~/.local/bin/ferrum` away and run it again.

## Choosing features

Ferrum is a core plus six optional features: **Agents**, **Terminal agents** (needs Agents),
**Collaboration**, **Vault**, **Remote development** and **Language servers**. Each can be switched
on or off in the app at any time, without a restart. A switched-off feature has no commands, menus,
background threads or network use.

- Every feature is on by default except Collaboration.
- The package carries the install choices as marker files in its `features` folder. Ferrum reads
  them once, on the very first start (when you have no settings file and no state yet), copies the
  choices into your settings and never reads them again. An update changes none of your choices.
- Afterwards, **Extensions, Built-in** lists the features with an Enable or Disable button each.
  The settings are `ferrum.features.agents`, `ferrum.features.terminalAgents`,
  `ferrum.features.collaboration`, `ferrum.features.vault`, `ferrum.features.remote` and
  `ferrum.features.languageServers`, in your user settings only. The older user setting
  `ferrum.agent.enabled: false` also keeps Agents off.
- Because the defaults are written at the first start, a very first start of `ferrum --join <link>`
  is refused with exit code 2 ("Collaboration is turned off. Turn it on in the Extensions view,
  Built-in section."). Start Ferrum, turn Collaboration on, then use the link.
- Scripted MSI install: `msiexec /i ferrum-<version>-windows-x86_64.msi COLLABORATION=1 AGENTS=0` turns
  Collaboration on from the start and leaves Agents off. Pass the properties again on an update.
- Portable zip or tar.gz: before the first start, delete a marker file in the `features` folder to
  start with that feature off, or add an empty file `features/collaboration` to start with it on.
  After `install.sh` the folder is `~/.local/lib/ferrum/features`.

## Renderer

The user setting `ferrum.window.renderer` (Settings, Appearance, Renderer) is `"auto"` (the
default), `"cpu"` or `"gpu"`. With `"auto"` Ferrum uses the CPU renderer on Windows and in WSL, and
the GPU renderer on Linux when a graphics driver is available. The setting applies the next time
Ferrum starts, and a folder's settings cannot set it. The environment variable
`FERRUM_RENDERER=gpu|software|auto` overrides it. If the GPU renderer cannot start, Ferrum uses the
CPU renderer and says so once. Help, About shows the renderer in use. No GPU is required.

## Components and offline machines

Some files are optional components: Ferrum works without them and uses them when present.

- `symbols-font`: the Nerd Font symbols used by terminal prompts and the file tree;
- `grammars-web`, `grammars-systems`, `grammars-scripting`, `grammars-data`: the syntax-highlighting
  libraries (x86_64 only). Without a group Ferrum shows those files as plain text and asks once
  whether to install it;
- `server-x86_64`, `server-aarch64`: the program Ferrum starts on a remote machine, WSL
  distribution or container.

Ferrum accepts a component only when its size and SHA-256 are the ones built into the running
Ferrum, wherever the file came from.

Where Ferrum looks, in order: the install folder (`components\<id>\` beside `ferrum.exe`;
`/usr/lib/ferrum/components/<id>/` for the `.deb`), then the components it downloaded into your
data folder (`~/.local/share/ferrum/components`, or `%LOCALAPPDATA%\ferrum\components` on Windows;
`FERRUM_COMPONENTS_DIR` moves it). Ferrum downloads a component only when you ask: with the
**Install** button of a row in Extensions, Built-in, or by accepting a prompt ("Syntax
highlighting for <language> is not installed", or "Ferrum needs its server for <host>"). Nothing
is downloaded or contacted at start-up, and Ferrum never checks for updates.

**An offline machine.** On a machine with internet, download
`ferrum-components-<version>-<target>.zip` from the release page (`windows-x86_64` or
`linux-x86_64`) and copy it over. Extract the zip: Ferrum does not open it itself. Then either:

- **Install from Folder...** (Extensions, Built-in; command palette: *Install Components from
  Folder...*) and pick the extracted folder. Ferrum takes every file in it that is a component of
  this version and checks each; other files are ignored.
- **Install from File...** (command palette: *Install Components from File...*) for one component
  file, not the zip, for instance only the server.
- Or set `ferrum.components.source` to the folder as an absolute path
  (`"ferrum.components.source": "D:\\ferrum-components"` or `"/srv/ferrum-components"`). The next
  time you press **Install** or accept a prompt, Ferrum copies the file from that folder instead of
  the release page. A relative path is refused, and the setting is read from user settings only. It
  can also be an `https` URL of a mirror that keeps the releases' layout: `<url>/v<version>/<file>`,
  and `<url>/language-servers/<file>` for a language server.

The zip holds no language server. A language server Ferrum can install (rust-analyzer, ty,
Marksman, Taplo, clangd, the native TypeScript server) is one file of the release named
`language-servers`, which every version of Ferrum shares. The file is named
`ferrum-lsp-<server>-<its version>-<platform>` (`.exe` for Windows): download the one for your
platform (`linux-x86_64`, `linux-aarch64`, `windows-x86_64` or `macos-aarch64`), copy it over and
use **Install from File...**, or put it into the folder of `ferrum.components.source`. Each
server is the program its project published; their licences are in
`ferrum-language-servers-NOTICES.txt`, which comes with Ferrum.

clangd (C and C++) and the native TypeScript server (`tsgo`) need files beside their program
(clangd its headers, the TypeScript server its library files), so each is one archive,
`ferrum-lsp-<server>-<its version>-<platform>.tar.gz`. Ferrum checks the archive, unpacks it
into its own folder and checks the unpacked files again before every start of the server; do not
unpack it yourself. clangd has no build for Linux on arm64: install it with the system's packages
there. For TypeScript and JavaScript, `typescript-language-server` stays the first choice where
it is installed (it needs Node.js); the native server is used where it is not, and does not yet
show a file's problems as you type.

gopls (Go) is not a download: the Go project publishes no program of it. When gopls is missing
and `go` is installed, Ferrum offers **Install gopls with Go**, which runs
`go install golang.org/x/tools/gopls@<version>` in a terminal tab where you see Go's output;
close the tab to cancel. Ferrum finds gopls on `PATH` and where Go installs programs (`GOBIN`,
or `bin` in your `GOPATH`, usually `~/go/bin`). gopls is yours: Ferrum never removes it. Without
Go, install Go first (https://go.dev/dl/).

An installed language server is kept by its own version, so an update of Ferrum does not download
it again. When a version of Ferrum comes with a newer version of a server, Ferrum offers to
install it, and removes the older copy once the newer one is installed and checked. **Language
Servers...** shows the size of each installed server and removes one whenever you ask: a server
that is running is stopped first.

A file that is not what Ferrum expects is refused and nothing is installed from it: "<file> did
not match the expected checksum. Nothing was installed.", "This file is not a component of Ferrum
<version>.", or "This folder holds no component of Ferrum <version>.". Use the zip of the same
version as the Ferrum you run.

## Remote development: WSL and SSH

The remote server runs on the other machine and Ferrum's window talks to it. It is a component
(`server-x86_64` or `server-aarch64`): the first time you connect, Ferrum asks before downloading
it, or you install it from a file as above.

- **WSL** (from Windows): command palette *Connect to WSL*, *Connect to WSL using Distro...* or
  *Reopen Folder in WSL*; or from a terminal
  `ferrum --remote wsl+Ubuntu /home/you/project` (the folder is a Linux path). Opening a
  `\\wsl$\...` folder offers to reopen it in WSL. Ferrum installs the server in the distribution
  under `~/.ferrum-server/` together with a `ferrum .` launcher in `~/.ferrum-server/bin`.
  A language server that is missing in the distribution, on the SSH host or in the container can
  be installed from the window too (rust-analyzer, ty, Marksman, Taplo, clangd, the native
  TypeScript server): Ferrum downloads it on your computer and sends it over the connection, so
  the other machine needs no internet access. gopls is built there by that machine's own Go,
  which needs internet access for it.
  It is kept under `~/.ferrum-server/lsp/` there; *Language Servers...* lists and removes it.
- **SSH**: *Connect to Host...*, *Add New SSH Host...* (hosts come from your `~/.ssh/config`), or
  `ferrum --remote ssh-remote+<host> /path/on/host`.
- **Containers**: *Attach to Running Container...*.
- *Recent Remotes...* lists places you opened before.

With Remote development switched off, `--remote` prints a message and exits with code 2.

## Agent Mode

Besides the editor window (the IDE, with the agent chat at the side), Ferrum has **Agent Mode**: a
chat-first window with a chat list at the left, the chat in the middle and file changes as cards
with a diff pane. It starts no editor services, so it uses the least memory and CPU.

- **Starting.** The **Ferrum Agent** Start menu entry (Windows) or menu entry (Linux) runs
  `ferrum --agent`; `ferrum --agent <folder>` opens it on a project and `ferrum --ide` opens the IDE.
- **First run.** A plain launch asks once "How do you want to use Ferrum?" (IDE or Agent mode). The
  answer is kept in the user setting `ferrum.startupMode` (`"ide"`, `"agent"` or `"ask"`). Change it
  with the command *Choose How Ferrum Starts...*. A workspace's settings cannot set it.
- **Switching.** **Ctrl+Alt+E** switches the window between Agent Mode and the IDE; so does the
  "Open in Editor" button, and *Switch to Agent Mode* in the command palette. On many European
  keyboard layouts Ctrl+Alt is AltGr; rebind `ferrum.mode.openInEditor` and `ferrum.mode.agent` in
  `keybindings.json` if that gets in the way.
- **Chats.** Ctrl+N starts a chat in the current project, Ctrl+Shift+N a chat without a project
  (it works in its own scratch folder: `~/.local/share/ferrum/scratch` on Linux,
  `%LOCALAPPDATA%\Ferrum Scratch` on Windows), Ctrl+K searches chats and Ctrl+Shift+R shows or
  hides the Changes pane. A scratch folder is not a sandbox: the agent runs with your permissions.
- **What is off.** No language servers, git, file tree, search index, terminal panel or editor
  tabs; they start when you switch to the IDE.
- **Agents in WSL.** If your agents are installed only inside a WSL distribution, set
  `ferrum.agentMode.scratchHost` for where scratch chats run.

## Known limits

- The packages are unsigned; see "First run on Windows".
- Syntax-highlighting libraries exist for x86_64 only. On another architecture those files stay
  plain text unless Ferrum is built from source with `--features bundled-grammars`.
- Ferrum can be registered for `ferrum://` links (collaboration invites). A default Windows install
  registers nothing; Ferrum registers the handler for your user when you turn Collaboration on and
  removes it when you turn it off. On Linux the `.deb` and the tar.gz include
  `ferrum-url-handler.desktop`.
- Building from source: install Rust (rustup) and run `cargo build --release -p ferrum`. On Windows
  also install the Visual Studio Build Tools "Desktop development with C++" workload and Git.
  A program you compile yourself carries no download mark, so Windows shows no warning.

## Licences and trademarks

Ferrum bundles the Inter and JetBrains Mono fonts (SIL Open Font License 1.1; the licence texts
ship in every package). `THIRD-PARTY-NOTICES.txt` lists the licences of the software inside.

Ferrum is an independent project. It is not affiliated with, endorsed by, or sponsored by Anthropic
or OpenAI. Claude, Claude Code and Codex, and their logos, are trademarks of their respective
owners; the names and logos appear in Ferrum only to identify the products it can work with.
