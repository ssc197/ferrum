// Every page of the site: its path (relative to the base), <title>, meta description, breadcrumb name and
// the pages it links to as "related". The prerender script writes one HTML file per entry.

export type RouteId =
  | 'home'
  | 'vscode'
  | 'agents'
  | 'customization'
  | 'handoff'
  | 'vault'
  | 'terminal'
  | 'agentMode'
  | 'performance'
  | 'remote'
  | 'download'
  | 'changelog'
  | 'faq'
  | 'notFound';

export type Route = {
  id: RouteId;
  path: string; // '' for home, 'vault/' etc.; notFound is written to 404.html
  title: string;
  description: string;
  crumb: string;
  related: RouteId[];
};

export const ROUTES: Route[] = [
  {
    id: 'home',
    path: '',
    title: 'Ferrum: the agent-first code editor in Rust, with Claude Code and Codex built in',
    description:
      'Ferrum is a fast, lightweight code editor written in Rust: the VS Code experience rebuilt natively, Claude Code and Codex built in, API keys the agent never sees, no Electron, no GPU needed. Windows, Linux, macOS.',
    crumb: 'Home',
    related: []
  },
  {
    id: 'vscode',
    path: 'vscode-in-rust/',
    title: 'The VS Code experience, rebuilt natively in Rust | Ferrum',
    description:
      'If you use VS Code, you already know Ferrum: the same layout, default keybindings, command palette, Quick Open, settings.json names and colour themes, rebuilt natively in Rust. Not a fork; no Electron.',
    crumb: 'VS Code experience in Rust',
    related: ['performance', 'faq', 'download']
  },
  {
    id: 'agents',
    path: 'ai-agents/',
    title: 'Claude Code and Codex built into a native editor (ACP) | Ferrum',
    description:
      'Ferrum runs Claude Code and Codex in a chat through its own Agent Client Protocol client: permission cards, review and revert per hunk, follow the agent, queued follow-ups, history, routines and inline chat.',
    crumb: 'AI agents',
    related: ['customization', 'handoff', 'agentMode']
  },
  {
    id: 'customization',
    path: 'agent-customization/',
    title: 'Claude Code agent customization: MCP servers, skills, subagents, hooks | Ferrum',
    description:
      'Agent Customizations in Ferrum: one view of the MCP servers, skills, plugins, commands, subagents, hooks and instruction files that Claude Code and Codex load. Add and test MCP servers, create skills and subagents.',
    crumb: 'Agent customization',
    related: ['agents', 'vault', 'handoff']
  },
  {
    id: 'handoff',
    path: 'handoff/',
    title: 'Handoff instead of compaction: a fresh Claude Code or Codex chat | Ferrum',
    description:
      'Avoid compaction and save tokens: Ferrum’s Handoff asks the agent for short notes, adds its own record of the chat, lets you edit it and starts a new chat, with the same agent or another. Automatic at a set percentage.',
    crumb: 'Handoff',
    related: ['agents', 'customization', 'agentMode']
  },
  {
    id: 'vault',
    path: 'vault/',
    title: 'The Vault: an API key vault for AI agents that never see the key | Ferrum',
    description:
      'Ferrum’s Vault lets Claude Code or Codex call an API by a key’s name while Ferrum adds the key: never in the chat, files, environment or output. Windows Hello lock, recovery key, daily budget per key.',
    crumb: 'Vault',
    related: ['agents', 'customization', 'faq']
  },
  {
    id: 'terminal',
    path: 'terminal-chat/',
    title: 'Terminal in chat: your own shell beside the agents | Ferrum',
    description:
      'Run your own shell in Ferrum’s chat area from the agent menu. Each terminal chat is listed in History, and Review lists the files that changed while it ran. Its own feature switch.',
    crumb: 'Terminal in chat',
    related: ['agents', 'agentMode', 'remote']
  },
  {
    id: 'agentMode',
    path: 'agent-mode/',
    title: 'Agent Mode: a chat-first window, Ctrl+Alt+E from the editor | Ferrum',
    description:
      'Agent Mode turns the Ferrum window into a chat list, the chat and file-change cards with a diff, with no editor services running. Ctrl+Alt+E switches to the full editor and back, keeping the chat and a running turn.',
    crumb: 'Agent Mode',
    related: ['agents', 'handoff', 'performance']
  },
  {
    id: 'performance',
    path: 'performance/',
    title: 'A fast, lightweight code editor: measured start-up and memory | Ferrum',
    description:
      'Ferrum’s first frame is on screen 21 to 26 ms after start in the editor and 17 to 21 ms in Agent Mode, at about 40 MB resident; an idle window uses no CPU and no GPU is needed. How it was measured.',
    crumb: 'Performance',
    related: ['vscode', 'remote', 'download']
  },
  {
    id: 'remote',
    path: 'remote-wsl/',
    title: 'A WSL-first code editor for Windows, with SSH and containers | Ferrum',
    description:
      'Ferrum runs on Windows while a small server inside your WSL distribution does the file, git, language-server and terminal work. Also SSH hosts and Docker or Podman containers. Typing never crosses the link.',
    crumb: 'Remote and WSL',
    related: ['performance', 'download', 'terminal']
  },
  {
    id: 'download',
    path: 'download/',
    title: 'Download Ferrum for Windows, macOS and Linux',
    description:
      'Download Ferrum 0.1.3: an MSI or portable zip for Windows 10/11, a DMG or zip for macOS on Apple silicon, a .deb or tar.gz for Linux. Checksums, first-start notes and building from source.',
    crumb: 'Download',
    related: ['changelog', 'faq', 'performance']
  },
  {
    id: 'changelog',
    path: 'changelog/',
    title: 'Changelog: what is new in each Ferrum release',
    description: 'What changed in Ferrum 0.1.3, 0.1.2, 0.1.1 and 0.1.0: language servers installed on request, Vault path rules, the daily budget per key, Windows Hello unlock and more.',
    crumb: 'Changelog',
    related: ['download', 'vault', 'faq']
  },
  {
    id: 'faq',
    path: 'faq/',
    title: 'Ferrum FAQ: VS Code fork? Extensions? GPU? Compaction? API keys?',
    description:
      'Answers about Ferrum: is it a VS Code fork, does it run VS Code extensions, does it need a GPU, how to avoid Claude Code compaction, how an agent uses an API key without seeing it, which agents and systems work.',
    crumb: 'FAQ',
    related: ['vscode', 'handoff', 'vault']
  },
  {
    id: 'notFound',
    path: '404.html',
    title: 'Page not found | Ferrum',
    description: 'This page does not exist. Ferrum is an agent-first code editor written in Rust.',
    crumb: 'Not found',
    related: ['vscode', 'agents', 'download']
  }
];

export const byId = (id: RouteId): Route => ROUTES.find(r => r.id === id)!;

export const BASE: string = import.meta.env.BASE_URL;

/** The site-relative URL of a page, with the base path. */
export const href = (id: RouteId): string => BASE + byId(id).path;
