import { DownloadButtons, fileUrl } from '../Download';
import { PageHead } from '../Layout';
import { rich } from '../rich';
import { href } from '../routes';
import { CHANGELOG, FAQ, FEATURES, LINKS, NOT_YET, VERSION, VSCODE } from '../content';
import { List, MemoryTable, ReadMore, Section, Shot, StartupStats } from './shared';

const group = (id: string) => FEATURES.find(g => g.id === id)!.items;

export function VsCodePage() {
  return (
    <>
      <PageHead
        id="vscode"
        lead="If you use VS Code, you already know Ferrum. Ferrum rebuilds the VS Code experience natively, in Rust, so your habits and settings carry over, without Electron and without a GPU."
      >
        The VS Code experience, rebuilt natively in Rust
      </PageHead>
      <div className="wrap">
        <Shot eager file="editor" caption="Ferrum in its default Ferrum Forge theme: Explorer, tabs, minimap, terminal and status bar" />
      </div>
      <Section title="What carries over from VS Code">
        <List kind="checks" items={VSCODE.carries} />
        <p>
          Ferrum follows VS Code’s default keybindings, command names and setting names so that habits and settings
          carry over.
        </p>
      </Section>
      <Section title="What it is not" band>
        <List kind="dashes" items={VSCODE.doesNot} />
        <p>
          Ferrum has its own GUI, written in Rust: no GUI toolkit and no web technology (no Electron, Qt, GTK, egui or
          web view). Layout, widgets, text, menus and rendering are Ferrum’s own code. One program: no Node, no browser
          engine.
        </p>
      </Section>
      <Section title="The editor">
        <List items={group('editor')} />
        <Shot file="editor-light" />
      </Section>
      <Section title="A note on names" band>
        <p>
          “Visual Studio Code” and “VS Code” are trademarks of Microsoft. They appear here only to say what Ferrum
          resembles. Ferrum is an independent project, not affiliated with, endorsed by or sponsored by Microsoft.
          Ferrum’s interface icons are drawn by Ferrum’s own code; several follow the shapes of Microsoft’s Codicons.
        </p>
      </Section>
    </>
  );
}

export function AgentsPage() {
  return (
    <>
      <PageHead
        id="agents"
        lead="Ferrum is an agent-first code editor: Claude Code and Codex are built in through Ferrum’s own Agent Client Protocol (ACP) client and bridges, written in Rust. No Node.js, no plugin, no adapter to install."
      >
        Claude Code and Codex, built into the editor
      </PageHead>
      <div className="wrap">
        <Shot eager file="chat" />
      </div>
      <Section title="Agents built in, natively">
        <p>
          Ferrum speaks the Agent Client Protocol through its own client. Claude Code and Codex connect through
          built-in bridges that run inside Ferrum and talk to the <code>claude</code> and <code>codex</code> programs you
          installed. Any other agent that speaks ACP can be added in the user setting{' '}
          <code>ferrum.agent.customAgents</code>: an <code>id</code>, a <code>name</code> and the <code>command</code>{' '}
          that starts it.
        </p>
      </Section>
      <Section title="You stay in control of the agent" band>
        <List
          items={[
            '**Follow the agent**: an editor group at the side, or a peek in the chat, shows the file the agent is reading or writing, live. Off until you turn it on.',
            '**Permission cards** ask before what the agent wants to do. Pickers choose the agent’s own mode, model and effort.',
            '**Review** shows every file a turn changed with a diff per hunk: keep it, or revert a hunk, a file or the whole turn.',
            '**Follow-up messages**: a message sent while the agent works is queued and sent when the turn ends. **Send Now** puts it into the running turn (Claude Code and Codex).'
          ]}
        />
        <Shot file="chat-review" />
      </Section>
      <Section title="Everything else in the chat">
        <List
          items={[
            '**History**: the past chats of a folder are listed and can be resumed. The open chat returns after a restart.',
            '**Handoff instead of compaction**: start a fresh chat from an edited summary when the context gets full.',
            '**Agent Customizations**: one view of the MCP servers, skills, plugins, commands, subagents, hooks and instruction files the agents load.',
            '**Routines**: prompts that run on a schedule.',
            '`@` files, dropped files, pasted images and the agent’s own `/` commands.',
            '**Inline chat** in the editor with **Ctrl+I**.',
            '**Worktree disk space**: Source Control lists the repository’s git worktrees with their size on disk and whether each is safe to delete, and cleans them up. When the worktrees of Claude Code and Codex pass 15 GB (a setting), the status bar and one notification say so.'
          ]}
        />
        <p>
          More: <a href={href('handoff')}>Handoff</a>, <a href={href('customization')}>Agent Customizations</a>,{' '}
          <a href={href('vault')}>the Vault</a> and <a href={href('agentMode')}>Agent Mode</a>.
        </p>
      </Section>
      <Section title="How the built-in agents run" band>
        <List items={group('built-in-agents')} />
      </Section>
    </>
  );
}

export function CustomizationPage() {
  return (
    <>
      <PageHead
        id="customization"
        lead="Agent Customizations is one view of everything Claude Code and Codex load: MCP servers, skills, plugins, commands, subagents, hooks and instruction files. It shows them and changes them."
      >
        Agent customization: MCP servers, skills, subagents and hooks in one view
      </PageHead>
      <Section title="What the view shows">
        <List
          kind="checks"
          items={[
            '**MCP servers** the agents load.',
            '**Skills**.',
            '**Plugins**.',
            '**Commands**.',
            '**Subagents**.',
            '**Hooks**.',
            '**Instruction files**.'
          ]}
        />
      </Section>
      <Section title="What you can change there" band>
        <List
          items={[
            'Add an MCP server and test it.',
            'Create a skill, a command or a subagent.',
            'Switch Claude Code’s items on and off.',
            'Codex has fewer actions.'
          ]}
        />
      </Section>
      <Section title="Other agents">
        <p>
          Besides Claude Code and Codex, any agent that speaks the Agent Client Protocol (ACP) can be added in the user
          setting <code>ferrum.agent.customAgents</code>, with an <code>id</code>, a <code>name</code> and the{' '}
          <code>command</code> that starts it.
        </p>
        <ReadMore id="agents">Claude Code and Codex in Ferrum</ReadMore>
      </Section>
    </>
  );
}

export function HandoffPage() {
  return (
    <>
      <PageHead
        id="handoff"
        lead="When an agent’s context fills up, Ferrum does not let the chat be compacted. Handoff starts a fresh chat from a short document you can read and edit, with the same agent or another one, to save tokens."
      >
        Handoff instead of compaction
      </PageHead>
      <Section title="How Handoff works">
        <ol className="prose-list steps">
          <li>A meter shows how full the agent’s context is.</li>
          <li>
            <strong>Start Fresh with Handoff</strong> asks the agent for short notes when the turn ends.
          </li>
          <li>Ferrum adds its own record of the chat: the files changed, and the commands run and failed.</li>
          <li>You review and edit the document.</li>
          <li>
            Ferrum starts a new chat from it, with the same agent or another one (“Continue the handoff with...”), so a
            long chat is never compacted.
          </li>
        </ol>
        <p>
          The old chat stays in History, read-only. “Save Handoff to Project...” keeps the document in the folder.
        </p>
      </Section>
      <Section title="Automatic handoff" band>
        <p>
          Set <code>ferrum.agent.handoff.auto</code> to a percentage (for example 80) and Ferrum offers the handoff when
          the context gets that full. With <code>ferrum.agent.handoff.confirm</code> off, it starts the handoff by
          itself.
        </p>
      </Section>
      <Section title="Continue with another agent">
        <p>
          The new chat does not have to use the same agent: “Continue the handoff with...” starts it with another
          one, for example a chat begun with Claude Code can carry on in Codex.
        </p>
        <ReadMore id="agents">All agent features</ReadMore>
      </Section>
    </>
  );
}

export function VaultPage() {
  return (
    <>
      <PageHead
        id="vault"
        lead="The Vault keeps API keys in an encrypted file, so an AI agent can call an API for you without holding the key. The key is never in the agent’s chat, files, environment or command output."
      >
        The Vault: API keys for AI agents, never seen by the agent
      </PageHead>
      <div className="wrap">
        <Shot eager file="vault" />
      </div>
      <Section title="How an agent uses a key it cannot see">
        <p>
          The agent names a stored key and Ferrum makes the HTTP request itself: it adds the key, sends only to the
          address stored with it, asks you before every change, and masks the key in the answer.
        </p>
        <p>
          Agent access is per folder and off until you allow it: an agent can use a key only in a trusted folder where
          you switched that key on, no repository file can switch it on, and chats in Agent Mode get no Vault access
          unless you turn that on.
        </p>
      </Section>
      <Section title="Locking the Vault: Windows Hello, Keychain or passphrase" band>
        <List
          items={[
            '**Windows Credential Manager** (the Windows default): the file’s key is kept there; the API keys themselves are only in the file. Each vault has its own entry. On macOS the Keychain plays this part.',
            '**Passphrase**: typed once per run. The only choice on Linux.',
            '**Windows Hello**: your PIN, face or fingerprint. The file’s key is stored nowhere: it is unlocked by a key in the TPM, and each unlock shows the Windows Hello prompt. A **recovery key**, shown once, covers a PIN reset or a new computer.',
            '**Lock When Idle** locks the vault again after 5, 15 or 60 minutes without use; with Windows Hello it starts at 15 minutes when no time is set.',
            'The **Protection** row says whether the vault is locked, with Lock or Unlock right there; while it is locked the folder switches are dimmed.',
            'Agents never unlock the vault: while it is locked, an agent’s request is refused and Ferrum offers you Unlock. No agent can bring up the Windows Hello prompt through Ferrum.'
          ]}
        />
        <Shot file="vault-locked" />
      </Section>
      <Section title="A daily budget per key">
        <p>
          Each key can have “Calls per 24 hours” (empty for no limit). Past it, every agent call with that key waits on
          a card with <strong>Stop</strong> or <strong>Allow More</strong>, so a runaway agent cannot use up an API’s
          quota while you are away. The agent is never told the numbers; the key’s row shows how many calls it made in
          the last 24 hours.
        </p>
      </Section>
      <Section title="Adding keys, and letting the agent propose one" band>
        <List
          items={[
            'Add a key with a name, an address (or a pasted `curl` line) and the key.',
            'Or tell Claude Code or Codex in chat what you need, for example “add a key for the staging API”. The agent fills in the name, the address and how the key is sent. Ferrum shows “Claude Code proposes a key” with the warning “The agent wrote this. Your key will be sent to this address: check it.”',
            '**Review in Add key…** opens Ferrum’s form with those fields filled in. You type the key there and save. Later the agent uses the key by its name, and Ferrum adds it to the request.',
            'On by default; turn it off with “Agents may propose keys” (`ferrum.vault.agentsProposeKeys`). A turn shows at most 3 proposals.'
          ]}
        />
      </Section>
    </>
  );
}

export function TerminalPage() {
  return (
    <>
      <PageHead
        id="terminal"
        lead="“Terminal” in the chat’s agent menu runs your own shell in the chat area, next to your agent chats, with History and Review like any other chat."
      >
        Terminal in chat: your own shell beside the agents
      </PageHead>
      <div className="wrap">
        <Shot eager file="terminal-chat" />
      </div>
      <Section title="How it works">
        <List
          items={[
            'Pick “Terminal” in the chat’s agent menu: your own shell runs in the chat area.',
            'Each terminal chat is listed in History, and Review lists the files that changed in the folder while it ran.',
            'An ended terminal chat keeps its screen and scrollback while Ferrum runs. The screen is never written to disk: after a restart the chat is still listed, without its screen.'
          ]}
        />
      </Section>
      <Section title="Its own feature switch" band>
        <p>
          Terminal in chat is one of Ferrum’s six built-in features (the setting{' '}
          <code>ferrum.features.terminalAgents</code>; it needs Agents). Switch it off in Extensions, Built-in, with no
          restart; a switched-off feature has no commands, threads or network use.
        </p>
      </Section>
      <Section title="The terminal panel">
        <p>
          The editor also has a regular terminal panel. On Windows it uses ConPTY, with your shell from the{' '}
          <code>terminal.integrated.*</code> settings or profiles (PowerShell, WSL, Git Bash, Command Prompt). In a WSL,
          SSH or container window, the terminal runs on that machine.
        </p>
      </Section>
    </>
  );
}

export function AgentModePage() {
  return (
    <>
      <PageHead
        id="agentMode"
        lead="Agent Mode is a second way to use the same Ferrum window: a chat list, the chat, and file changes as cards with a diff, with no editor on screen and none of its services running."
      >
        Agent Mode: a chat-first window, one key from the editor
      </PageHead>
      <div className="wrap">
        <Shot eager file="agent-mode" />
      </div>
      <Section title="Two modes, one window">
        <List items={group('agent-mode')} />
      </Section>
      <Section title="Why it is light" band>
        <p>
          Agent Mode starts none of the editor’s services (language servers, git, file index) until you switch to the
          editor with Ctrl+Alt+E. Measured idle with no project, it used 37.0 to 38.1 MB resident, and its first frame
          was on screen 17 to 21 ms after the process started.
        </p>
        <ReadMore id="performance">How this was measured</ReadMore>
      </Section>
    </>
  );
}

export function PerformancePage() {
  return (
    <>
      <PageHead
        id="performance"
        lead="Ferrum is a lightweight code editor that is fast, not only small: a native Rust program with its own CPU renderer, no render loop and no idle timer. These are measured numbers, with how they were measured."
      >
        A fast, lightweight editor: measured start-up and memory
      </PageHead>
      <Section title="Start-up">
        <StartupStats />
        <p>
          Start-up, measured on 2026-12-14: release build, Ubuntu 24.04 under WSL2, CPU renderer, a fresh profile, five
          runs each, from process start to the first painted frame. 21 to 26 ms with the Ferrum repository open in the
          editor, 17 to 21 ms in Agent Mode. A full redraw of the window takes about 4 ms on the CPU; typing redraws only
          the parts of the window that changed. Not measured on Windows or macOS.
        </p>
      </Section>
      <Section title="Memory" band>
        <MemoryTable />
        <p className="note">
          Measured on 2026-12-09: a release build from source on Ubuntu 24.04 under WSL2, a real window drawn by the CPU
          renderer, idle for 20 seconds, the folder not trusted (so no language server and no agent ran). About 24 to 29
          MB of each resident figure is file-backed pages, mostly the program file itself, and about 9 MB is the
          window’s shared buffers. Memory was not measured on Windows.
        </p>
      </Section>
      <Section title="Idle means idle">
        <p>
          Ferrum redraws only when something changes. It has no render loop, and no timer runs while nothing is
          pending. Tests count wakeups and fail when an idle window is not at zero. The one exception is the caret
          blink, which stops after 10 seconds. No background network: no connection at start-up and no update check.
        </p>
      </Section>
      <Section title="No GPU needed, GPU when you want it" band>
        <List items={group('settings').filter(x => x.startsWith('Renderer') || x.startsWith('If the GPU'))} />
        <p>
          Ferrum has its own CPU renderer, a rasterizer that draws every pixel itself, and a GPU renderer on wgpu
          (Vulkan, OpenGL or Metal).
        </p>
      </Section>
      <Section title="Only what you use">
        <List items={group('optional')} />
      </Section>
      <Section title="Native and small" band>
        <p>
          One program: no Node, no browser engine, no Electron. The Linux release binary is 39.3 MB without its optional
          components.
        </p>
      </Section>
    </>
  );
}

export function RemotePage() {
  return (
    <>
      <PageHead
        id="remote"
        lead="Ferrum is WSL-first on Windows: the editor runs on Windows, and a small server inside your WSL distribution does the file, git, language-server and terminal work there. Typing never crosses the link."
      >
        A WSL-first editor for Windows, with SSH and containers
      </PageHead>
      <Section title="WSL, SSH and containers">
        <List items={group('remote')} />
      </Section>
      <Section title="On Windows" band>
        <p>
          Windows 10 and 11 are Ferrum’s main target. The CPU renderer is the default there, so no GPU is needed. The
          MSI installs per user with no administrator rights, adds Ferrum and Ferrum Agent to the Start menu, puts{' '}
          <code>ferrum</code> on your PATH and adds “Open with Ferrum” to Explorer.
        </p>
        <ReadMore id="download">Download for Windows</ReadMore>
      </Section>
    </>
  );
}

export function DownloadPage() {
  const v = VERSION;
  return (
    <>
      <PageHead
        id="download"
        lead={`Ferrum ${v} for Windows, macOS and Linux. Click a file to download it. The builds are not code-signed yet.`}
      >
        Download Ferrum
      </PageHead>
      <div className="wrap">
        <DownloadButtons left />
        <div className="os-grid">
          <article className="os">
            <h2>Windows 10/11 (x64)</h2>
            <ul>
              <li>
                <a href={fileUrl(`ferrum-${v}-windows-x86_64.msi`)} download><code>ferrum-{v}-windows-x86_64.msi</code></a>: installer, per user, no administrator rights. Adds Start
                menu entries Ferrum and Ferrum Agent, <code>ferrum</code> on your PATH and “Open with Ferrum”.
              </li>
              <li>
                <a href={fileUrl(`ferrum-${v}-windows-x86_64.zip`)} download><code>ferrum-{v}-windows-x86_64.zip</code></a>: portable. Unzip anywhere, run <code>ferrum.exe</code>.
              </li>
            </ul>
            <p className="os-note">
              Windows SmartScreen may warn because the file is not signed: click <strong>More info</strong>, then{' '}
              <strong>Run anyway</strong>.
            </p>
          </article>
          <article className="os">
            <h2>macOS (Apple silicon)</h2>
            <ul>
              <li>
                <a href={fileUrl(`ferrum-${v}-macos-arm64.dmg`)} download><code>ferrum-{v}-macos-arm64.dmg</code></a>: open it and drag Ferrum to Applications.
              </li>
              <li>
                <a href={fileUrl(`ferrum-${v}-macos-arm64.zip`)} download><code>ferrum-{v}-macos-arm64.zip</code></a>: the same app, zipped.
              </li>
            </ul>
            <p className="os-note">
              The app is not notarized: on the first start, right-click the app and choose <strong>Open</strong>.
            </p>
          </article>
          <article className="os">
            <h2>Linux (x86_64)</h2>
            <p>Debian / Ubuntu 24.04+:</p>
            <pre tabIndex={0}>
              <code>
                {`sudo apt install ./ferrum_${v}_amd64.deb \\\n  ./ferrum-grammars_${v}_amd64.deb \\\n  ./ferrum-symbols-font_${v}_all.deb`}
              </code>
            </pre>
            <p>Other distributions (glibc 2.39+), per user, no root:</p>
            <pre tabIndex={0}>
              <code>{`tar xzf ferrum-${v}-x86_64.tar.gz\ncd ferrum-${v}-x86_64\n./install.sh`}</code>
            </pre>
          </article>
        </div>
      </div>
      <Section title="Checksums and the other files">
        <p>
          Check a download against <code>SHA256SUMS.txt</code> on the <a href={LINKS.latest}>release page</a>. The
          other files there (the remote server, grammar libraries, the symbols font, an offline bundle) are downloaded
          by Ferrum itself, only when a feature needs them, and checked against a SHA-256 built into the editor.
        </p>
        <p>
          More in the <a href={LINKS.install}>install guide</a> and the <a href={LINKS.windowsGuide}>Windows guide</a>.
        </p>
      </Section>
      <Section title="Build from source" band>
        <p>
          Install Rust, clone the repository and run <code>cargo build --release -p ferrum</code>. On Windows you also
          need the Visual Studio Build Tools (“Desktop development with C++”) and Git. Steps per system are in the{' '}
          <a href={LINKS.buildFromSource}>README</a>.
        </p>
      </Section>
      <Section title="Known limits">
        <List kind="dashes" items={NOT_YET} />
      </Section>
    </>
  );
}

export function ChangelogPage() {
  return (
    <>
      <PageHead id="changelog" lead="What changed in each Ferrum release.">
        Ferrum changelog
      </PageHead>
      <div className="wrap">
        <ol className="releases">
          {CHANGELOG.map(r => (
            <li key={r.version}>
              <h2>
                <a href={r.url}>Ferrum {r.version}</a> <time dateTime={r.date}>{r.date}</time>
              </h2>
              <ul>
                {r.items.map(x => (
                  <li key={x}>{rich(x)}</li>
                ))}
              </ul>
              {r.note ? <p className="warn">{rich(r.note)}</p> : null}
            </li>
          ))}
        </ol>
        <p>
          <a href={LINKS.releases}>All releases on GitHub</a>
        </p>
      </div>
    </>
  );
}

export function FaqPage() {
  return (
    <>
      <PageHead id="faq" lead="Short answers about Ferrum, the agent-first code editor written in Rust.">
        Ferrum FAQ
      </PageHead>
      <div className="wrap prose faq">
        {FAQ.map(f => (
          <section key={f.q} aria-label={f.q}>
            <h2>{f.q}</h2>
            <p>{f.a}</p>
          </section>
        ))}
      </div>
    </>
  );
}

export function NotFoundPage() {
  return (
    <>
      <PageHead id="notFound" lead="This page does not exist. These pages do:">
        Page not found
      </PageHead>
      <div className="wrap">
        <p>
          <a className="btn btn-primary" href={href('home')}>
            Ferrum home
          </a>
        </p>
      </div>
    </>
  );
}
