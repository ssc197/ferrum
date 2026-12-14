import type { ReactNode } from 'react';
import { BASE, byId, href, type RouteId } from './routes';
import { LINKS, VERSION } from './content';

const NAV: [RouteId, string][] = [
  ['vscode', 'VS Code users'],
  ['agents', 'AI agents'],
  ['vault', 'Vault'],
  ['handoff', 'Handoff'],
  ['performance', 'Performance'],
  ['faq', 'FAQ'],
  ['download', 'Download']
];

const SITEMAP: [RouteId, string][] = [
  ['vscode', 'The VS Code experience in Rust'],
  ['agents', 'Claude Code and Codex built in'],
  ['customization', 'Agent customization: MCP, skills, subagents, hooks'],
  ['handoff', 'Handoff instead of compaction'],
  ['vault', 'Vault: API keys the agent never sees'],
  ['terminal', 'Terminal in chat'],
  ['agentMode', 'Agent Mode'],
  ['performance', 'Performance: start-up and memory'],
  ['remote', 'WSL, SSH and containers'],
  ['download', 'Download'],
  ['changelog', 'Changelog'],
  ['faq', 'FAQ']
];

function Header({ current }: { current: RouteId }) {
  const links = NAV.map(([id, label]) => (
    <li key={id}>
      <a href={href(id)} aria-current={id === current ? 'page' : undefined}>
        {label}
      </a>
    </li>
  ));
  return (
    <header className="site-header">
      <a className="skip" href="#main">
        Skip to content
      </a>
      <div className="wrap header-row">
        <a className="brand" href={href('home')}>
          <img src={`${BASE}favicon.svg`} width="28" height="28" alt="" />
          <span>Ferrum</span>
        </a>
        <nav className="nav-wide" aria-label="Main">
          <ul>{links}</ul>
        </nav>
        <details className="nav-menu">
          <summary>Menu</summary>
          <nav aria-label="Main, small screens">
            <ul>{links}</ul>
          </nav>
        </details>
        <a className="btn btn-small btn-primary header-cta" href={LINKS.latest}>
          Download
        </a>
      </div>
    </header>
  );
}

function Footer() {
  return (
    <footer className="site-footer">
      <div className="wrap">
        <div className="footer-cols">
          <nav aria-label="All pages">
            <h2 className="footer-h">Ferrum</h2>
            <ul className="footer-list">
              <li>
                <a href={href('home')}>Home</a>
              </li>
              {SITEMAP.map(([id, label]) => (
                <li key={id}>
                  <a href={href(id)}>{label}</a>
                </li>
              ))}
            </ul>
          </nav>
          <nav aria-label="Project">
            <h2 className="footer-h">Project</h2>
            <ul className="footer-list">
              <li>
                <a href={LINKS.repo}>Source on GitHub</a>
              </li>
              <li>
                <a href={LINKS.latest}>Latest release ({VERSION})</a>
              </li>
              <li>
                <a href={LINKS.newIssue}>Report a bug or request a feature</a>
              </li>
              <li>
                <a href={LINKS.security}>Report a security problem privately</a>
              </li>
              <li>
                <a href={LINKS.contributing}>Contributing</a>
              </li>
              <li>
                <a href={LINKS.license}>Licence: MIT OR Apache-2.0</a>
              </li>
            </ul>
          </nav>
        </div>
        <p>
          Ferrum is an independent project. It is not affiliated with, endorsed by or sponsored by Microsoft, Anthropic
          or OpenAI.
        </p>
        <p>
          “Visual Studio Code”, “VS Code” and “Windows” are trademarks of Microsoft. “Claude” and “Claude Code” are
          trademarks of Anthropic. “Codex” is a trademark of OpenAI. The names appear here only to say what Ferrum works
          with or resembles.
        </p>
        <p>This site sets no cookies, runs no analytics and loads nothing from other servers.</p>
      </div>
    </footer>
  );
}

export function Related({ ids }: { ids: RouteId[] }) {
  if (!ids.length) return null;
  return (
    <aside className="related" aria-labelledby="related-title">
      <div className="wrap">
        <h2 id="related-title">Related</h2>
        <ul className="related-list">
          {ids.map(id => (
            <li key={id}>
              <a href={href(id)}>
                <strong>{byId(id).crumb}</strong>
                <span>{byId(id).description}</span>
              </a>
            </li>
          ))}
        </ul>
      </div>
    </aside>
  );
}

export function PageHead({ id, lead, children }: { id: RouteId; lead?: ReactNode; children: ReactNode }) {
  return (
    <div className="page-head">
      <div className="wrap">
        <nav aria-label="Breadcrumb" className="crumbs">
          <ol>
            <li>
              <a href={href('home')}>Home</a>
            </li>
            <li>
              <span aria-current="page">{byId(id).crumb}</span>
            </li>
          </ol>
        </nav>
        <h1>{children}</h1>
        {lead ? <p className="lead">{lead}</p> : null}
      </div>
    </div>
  );
}

export default function Layout({ id, children }: { id: RouteId; children: ReactNode }) {
  return (
    <>
      <Header current={id} />
      <main id="main">
        {children}
        <Related ids={byId(id).related} />
      </main>
      <Footer />
    </>
  );
}
