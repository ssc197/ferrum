Ferrum {{VERSION}}: an agent-first code editor written in Rust. Claude Code and Codex are built in through Ferrum's own Agent Client Protocol (ACP) client and bridges: no Node.js, no plugin, no adapter to install.

## What's new in {{VERSION}}

{{WHATS_NEW}}

Builds are not code-signed yet (see the notes per platform).

## Download

| System | File | How |
|---|---|---|
| **Windows 10/11** (x64) | `ferrum-{{VERSION}}-windows-x86_64.msi` | Installer. Windows SmartScreen may warn: **More info → Run anyway**. |
| | `ferrum-{{VERSION}}-windows-x86_64.zip` | Portable: unzip anywhere, run `ferrum.exe`. |
| **macOS** 11 or later (Apple silicon) | `ferrum-{{VERSION}}-macos-arm64.dmg` | Open, drag Ferrum to Applications. First start: right-click → Open (the app is not notarized). |
| | `ferrum-{{VERSION}}-macos-arm64.zip` | Same app, zipped. |
| **Linux** Debian / Ubuntu 24.04+ (x86_64) | `ferrum_{{VERSION}}_amd64.deb` | `sudo apt install ./ferrum_{{VERSION}}_amd64.deb ./ferrum-grammars_{{VERSION}}_amd64.deb ./ferrum-symbols-font_{{VERSION}}_all.deb` |
| **Linux** other (glibc 2.39+, x86_64) | `ferrum-{{VERSION}}-x86_64.tar.gz` | Unpack, run `./install.sh` (per user, no root). |

Check a download against `SHA256SUMS.txt`.

## The other files: you do not need to download them

Ferrum downloads these by itself, only when a feature needs them, and checks each one's size and SHA-256 before use:

- `ferrum-server-{{VERSION}}-x86_64`, `ferrum-server-{{VERSION}}-aarch64`: the remote server for WSL, SSH and container folders.
- `ferrum-grammars-*-linux-x86_64.so`, `ferrum-grammars-*-windows-x86_64.dll`: syntax highlighting for more languages, in four groups (web, systems, scripting, data).
- `SymbolsNerdFontMono-Regular.ttf`: the symbols font.
- `ferrum-components-{{VERSION}}-<system>.zip`: all of the above in one file, for a machine without internet (Ferrum: **Install from file**).
- `ferrum-server_{{VERSION}}_amd64.deb`, `ferrum-grammars_{{VERSION}}_amd64.deb`, `ferrum-symbols-font_{{VERSION}}_all.deb`: the same parts as Debian packages.
- `ferrum-grammars-NOTICES.txt`, `ferrum-language-servers-NOTICES.txt`: licence notices of the grammar libraries and of the language servers.

Language servers are not in this release: Ferrum offers to install one when a file needs it, from the release named `language-servers`.

## Known limits

- No auto-update, no code signing yet.
- macOS: Apple silicon only.
- Linux: tested on Ubuntu 24.04; `.rpm` and AppImage are not built.
- Windows Hello: if it stops opening the vault, use the recovery key.

Licence: MIT OR Apache-2.0.
