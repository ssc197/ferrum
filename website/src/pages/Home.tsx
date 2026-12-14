import type { CSSProperties } from 'react';
import SpotlightCard from '../components/reactbits/SpotlightCard/SpotlightCard';
import GradientText from '../components/reactbits/GradientText/GradientText';
import Picture from '../Picture';
import { rich } from '../rich';
import { BASE, byId, href, type RouteId } from '../routes';
import { AUDIENCE, CHANGELOG, FEATURES, GALLERY, HERO_SHOT, LINKS, NOT_YET, VERSION, VSCODE, WHY, WHY_LINKS } from '../content';
import { ReadMore, StartupStats } from './shared';

const RUST = ['#B7410E', '#F08A4B', '#F4C29A', '#F08A4B'];

// Which page each feature group on the home page leads to.
const GROUP_LINKS: Record<string, RouteId> = {
  editor: 'vscode',
  agents: 'agents',
  'agent-mode': 'agentMode',
  vault: 'vault',
  'built-in-agents': 'agents',
  terminal: 'terminal',
  remote: 'remote',
  resources: 'performance',
  settings: 'performance',
  optional: 'performance'
};

export default function Home() {
  return (
    <>
      <section className="hero" aria-labelledby="hero-title">
        <div className="wrap hero-text">
          <img
            className="hero-icon"
            src={`${BASE}ferrum-128.png`}
            width="88"
            height="88"
            alt="The Ferrum icon: a white letter F on a rust-coloured rounded square"
          />
          <p className="badge">Version {VERSION}</p>
          <h1 id="hero-title">
            <GradientText colors={RUST} animationSpeed={6} runFor={6} className="hero-name">
              Ferrum
            </GradientText>{' '}
            <span className="hero-sub">The VS Code experience, rebuilt natively in Rust. Agent-first.</span>
          </h1>
          <p className="hero-pitch">
            A fast, lightweight code editor with Claude Code and Codex built in. API keys kept out of the agent’s
            reach. VS Code’s feel, no Electron, no GPU needed, near-zero idle CPU. Windows, Linux and macOS, with WSL
            built in.
          </p>
          <div className="hero-actions">
            <a className="btn btn-primary" href={LINKS.latest}>
              Download Ferrum {VERSION}
            </a>
            <a className="btn btn-gh" href={LINKS.repo}>
              <svg className="gh-mark" viewBox="0 0 16 16" width="18" height="18" aria-hidden="true"><path fill="currentColor" d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z"/></svg>
              Star on GitHub
            </a>
          </div>
          <p className="fine">Licence: MIT OR Apache-2.0 · Windows 10/11, macOS (Apple silicon), Linux x86_64</p>
        </div>
        <div className="wrap-wide hero-shot">
          <Picture shot={HERO_SHOT} eager sizes="(max-width: 1280px) 100vw, 1280px" />
        </div>
      </section>

      <section id="why" aria-labelledby="why-title">
        <div className="wrap">
          <h2 id="why-title">Why Ferrum</h2>
          <ul className="tiles">
            {WHY.map(t => (
              <li key={t.title}>
                <SpotlightCard
                  className="tile"
                  spotlightColor="#F08A4B"
                  intensity={0.18}
                  proximity={0}
                  borderGlow={0.7}
                  style={{ '--spotlight-card-surface': '#1c1814' } as CSSProperties}
                >
                  <h3>{t.title}</h3>
                  <p>{rich(t.body)}</p>
                  {WHY_LINKS[t.title] ? (
                    <a className="tile-link" href={href(WHY_LINKS[t.title] as RouteId)}>
                      Read about {byId(WHY_LINKS[t.title] as RouteId).crumb}
                    </a>
                  ) : null}
                </SpotlightCard>
              </li>
            ))}
          </ul>
        </div>
      </section>

      <section id="vscode" className="band" aria-labelledby="vscode-title">
        <div className="wrap">
          <h2 id="vscode-title">If you use VS Code, you already know Ferrum</h2>
          <div className="two-col">
            <ul className="checks">
              {VSCODE.carries.map(x => (
                <li key={x}>{rich(x)}</li>
              ))}
            </ul>
            <ul className="dashes">
              {VSCODE.doesNot.map(x => (
                <li key={x}>{rich(x)}</li>
              ))}
            </ul>
          </div>
          <ReadMore id="vscode">The VS Code experience, rebuilt natively in Rust</ReadMore>
        </div>
      </section>

      <section id="screenshots" aria-labelledby="shots-title">
        <div className="wrap">
          <h2 id="shots-title">Screenshots</h2>
          <ul className="gallery">
            {GALLERY.slice(0, 4).map(s => (
              <li key={s.file}>
                <figure>
                  <a href={`${BASE}img/${s.file}.png`}>
                    <Picture shot={s} sizes="(max-width: 760px) 100vw, 560px" />
                  </a>
                  <figcaption>{s.title}</figcaption>
                </figure>
              </li>
            ))}
          </ul>
        </div>
      </section>

      <section id="numbers" className="band" aria-labelledby="numbers-title">
        <div className="wrap">
          <h2 id="numbers-title">Fast and lightweight, measured</h2>
          <StartupStats />
          <p className="note">
            Release build on Ubuntu 24.04 under WSL2, CPU renderer. Not measured on Windows or macOS.
          </p>
          <ReadMore id="performance">How start-up and memory were measured</ReadMore>
        </div>
      </section>

      <section id="who" aria-labelledby="who-title">
        <div className="wrap two-col">
          <div>
            <h2 id="who-title">Who it’s for</h2>
            <ul className="checks">
              {AUDIENCE.map(x => (
                <li key={x}>{rich(x)}</li>
              ))}
            </ul>
          </div>
          <div>
            <h2>Not there yet</h2>
            <ul className="dashes">
              {NOT_YET.map(x => (
                <li key={x}>{rich(x)}</li>
              ))}
            </ul>
          </div>
        </div>
      </section>

      <section id="features" className="band" aria-labelledby="features-title">
        <div className="wrap">
          <h2 id="features-title">All features</h2>
          <p className="lead">Every line describes what is in Ferrum today. Open a group to read it.</p>
          <div className="groups">
            {FEATURES.map(g => (
              <details key={g.id} id={`f-${g.id}`}>
                <summary>
                  <h3>{g.title}</h3>
                  <span className="count">{g.items.length}</span>
                </summary>
                <ul>
                  {g.items.map(x => (
                    <li key={x}>{rich(x)}</li>
                  ))}
                </ul>
                {GROUP_LINKS[g.id] ? (
                  <p className="group-more">
                    <a href={href(GROUP_LINKS[g.id])}>Read about {byId(GROUP_LINKS[g.id]).crumb}</a>
                  </p>
                ) : null}
              </details>
            ))}
          </div>
        </div>
      </section>

      <section id="download" aria-labelledby="download-title">
        <div className="wrap">
          <h2 id="download-title">Download</h2>
          <p className="lead">
            Ferrum {VERSION}: an MSI or a portable zip for Windows, a DMG or a zip for macOS (Apple silicon), a{' '}
            <code>.deb</code> or a <code>tar.gz</code> for Linux. The builds are not code-signed yet.
          </p>
          <div className="hero-actions left">
            <a className="btn btn-primary" href={LINKS.latest}>
              Download Ferrum {VERSION}
            </a>
            <a className="btn" href={href('download')}>
              Install notes per system
            </a>
          </div>
        </div>
      </section>

      <section id="changelog" className="band" aria-labelledby="changelog-title">
        <div className="wrap">
          <h2 id="changelog-title">New in {CHANGELOG[0].version}</h2>
          <ul>
            {CHANGELOG[0].items.map(x => (
              <li key={x}>{rich(x)}</li>
            ))}
          </ul>
          <ReadMore id="changelog">The full changelog</ReadMore>
        </div>
      </section>
    </>
  );
}
