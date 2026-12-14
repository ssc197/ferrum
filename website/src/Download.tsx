import { useEffect, useState } from 'react';
import { LINKS, VERSION } from './content';

// Direct links to the files of the release: clicking one starts the download (the files stay on GitHub's
// release hosting; the version comes from content.ts, so the links follow each release).
const base = `${LINKS.releases}/download/v${VERSION}/`;

export type Os = 'windows' | 'macos' | 'linux';

export const FILES: Record<Os, { label: string; main: { name: string; kind: string }; other: { name: string; kind: string }[] }> = {
  windows: {
    label: 'Windows',
    main: { name: `ferrum-${VERSION}-windows-x86_64.msi`, kind: 'installer (.msi)' },
    other: [{ name: `ferrum-${VERSION}-windows-x86_64.zip`, kind: 'portable .zip' }]
  },
  macos: {
    label: 'macOS',
    main: { name: `ferrum-${VERSION}-macos-arm64.dmg`, kind: '.dmg, Apple silicon' },
    other: [{ name: `ferrum-${VERSION}-macos-arm64.zip`, kind: '.zip' }]
  },
  linux: {
    label: 'Linux',
    main: { name: `ferrum_${VERSION}_amd64.deb`, kind: '.deb, x86_64' },
    other: [{ name: `ferrum-${VERSION}-x86_64.tar.gz`, kind: '.tar.gz' }]
  }
};

export const fileUrl = (name: string): string => base + name;

function detect(): Os | null {
  if (typeof navigator === 'undefined') return null;
  const nav = navigator as Navigator & { userAgentData?: { platform?: string } };
  const p = `${nav.userAgentData?.platform ?? ''} ${nav.platform ?? ''} ${nav.userAgent ?? ''}`.toLowerCase();
  if (/android|iphone|ipad|ipod/.test(p)) return null;
  if (p.includes('win')) return 'windows';
  if (p.includes('mac')) return 'macos';
  if (p.includes('linux') || p.includes('x11')) return 'linux';
  return null;
}

/** The main download button: the visitor's system once known (Windows in the prerendered page), with
 *  direct links to the other systems' files under it. */
export function DownloadButtons({ left = false }: { left?: boolean }) {
  const [os, setOs] = useState<Os>('windows');
  useEffect(() => {
    const d = detect();
    if (d) {
      setOs(d);
    }
  }, []);
  const f = FILES[os];
  const others = (Object.keys(FILES) as Os[]).filter(o => o !== os);
  return (
    <div className={`dl${left ? ' left' : ''}`}>
      <a className="btn btn-primary" href={fileUrl(f.main.name)} download>
        Download for {f.label}
        <span className="dl-kind"> {f.main.kind}</span>
      </a>
      <p className="dl-more">
        {f.other.map(o => (
          <a key={o.name} href={fileUrl(o.name)} download>
            {f.label} {o.kind}
          </a>
        ))}
        {others.map(o => (
          <a key={o} href={fileUrl(FILES[o].main.name)} download>
            {FILES[o].label} {FILES[o].main.kind}
          </a>
        ))}
        <a href={LINKS.latest}>All files and checksums</a>
      </p>
    </div>
  );
}
