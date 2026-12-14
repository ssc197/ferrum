import type { ReactNode } from 'react';
import Picture from '../Picture';
import { rich } from '../rich';
import { href, type RouteId } from '../routes';
import { MEMORY_ROWS, shot } from '../content';

export function ReadMore({ id, children }: { id: RouteId; children: ReactNode }) {
  return (
    <p className="read-more">
      <a href={href(id)}>
        {children} <span aria-hidden="true">→</span>
      </a>
    </p>
  );
}

export function List({ items, kind = 'plain' }: { items: string[]; kind?: 'plain' | 'checks' | 'dashes' }) {
  return (
    <ul className={kind === 'plain' ? 'prose-list' : kind}>
      {items.map(x => (
        <li key={x}>{rich(x)}</li>
      ))}
    </ul>
  );
}

export function Shot({ file, caption, eager = false }: { file: string; caption?: string; eager?: boolean }) {
  const s = shot(file);
  return (
    <figure className="page-shot">
      <a href={`${import.meta.env.BASE_URL}img/${s.file}.png`}>
        <Picture shot={s} eager={eager} sizes="(max-width: 1120px) 100vw, 1120px" />
      </a>
      <figcaption>{caption ?? s.title}</figcaption>
    </figure>
  );
}

export function Section({ title, id, band, children }: { title: string; id?: string; band?: boolean; children: ReactNode }) {
  const hid = `${id ?? title.toLowerCase().replace(/[^a-z0-9]+/g, '-')}-title`;
  return (
    <section className={band ? 'band' : undefined} aria-labelledby={hid}>
      <div className="wrap prose">
        <h2 id={hid}>{title}</h2>
        {children}
      </div>
    </section>
  );
}

export function StartupStats() {
  return (
    <div className="stats">
      <div className="stat">
        <p className="stat-value">21–26 ms</p>
        <p className="stat-label">process start to first painted frame, editor with a repository open</p>
      </div>
      <div className="stat">
        <p className="stat-value">17–21 ms</p>
        <p className="stat-label">process start to first painted frame, Agent Mode</p>
      </div>
      <div className="stat">
        <p className="stat-value">~40 MB</p>
        <p className="stat-label">resident memory, editor with a repository open, idle</p>
      </div>
      <div className="stat">
        <p className="stat-value">~4 ms</p>
        <p className="stat-label">a full redraw of the window on the CPU</p>
      </div>
    </div>
  );
}

export function MemoryTable() {
  return (
    <div className="table-scroll" role="region" aria-labelledby="mem-caption" tabIndex={0}>
      <table>
        <caption id="mem-caption">Memory, idle for 20 seconds, three runs each, lowest to highest</caption>
        <thead>
          <tr>
            <th scope="col">State</th>
            <th scope="col">Resident (RSS)</th>
            <th scope="col">Proportional (PSS)</th>
            <th scope="col">Private, not file-backed</th>
          </tr>
        </thead>
        <tbody>
          {MEMORY_ROWS.map(r => (
            <tr key={r.state}>
              <th scope="row">{r.state}</th>
              <td>{r.rss}</td>
              <td>{r.pss}</td>
              <td>{r.priv}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
