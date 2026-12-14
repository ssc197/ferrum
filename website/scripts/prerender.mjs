// Writes one static HTML file per page from the client build's index.html and the server build:
// dist/index.html, dist/<page>/index.html, dist/404.html, plus sitemap.xml and robots.txt.
// The text is in the HTML (readable with JavaScript off); main.tsx hydrates it.
import { execSync } from 'node:child_process';
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const dist = join(root, 'dist');
const ssr = await import(pathToFileURL(join(root, 'dist-ssr', 'entry-server.js')).href);
const template = readFileSync(join(dist, 'index.html'), 'utf8');

let lastmod;
try {
  lastmod = execSync('git log -1 --format=%cs', { cwd: root }).toString().trim();
} catch {}
if (!/^\d{4}-\d{2}-\d{2}$/.test(lastmod ?? '')) lastmod = new Date().toISOString().slice(0, 10);

for (const route of ssr.ROUTES) {
  const html = template
    .replace('<!--head-->', () => ssr.headFor(route))
    .replace('<!--route-->', route.id)
    .replace('<!--app-->', () => ssr.render(route.id));
  const file = route.path.endsWith('.html') ? join(dist, route.path) : join(dist, route.path, 'index.html');
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, html);
  console.log(`prerendered ${route.path || '/'} (${(html.length / 1024).toFixed(1)} KB)`);
}
writeFileSync(join(dist, 'sitemap.xml'), ssr.sitemap(lastmod));
writeFileSync(join(dist, 'robots.txt'), ssr.robots());
rmSync(join(root, 'dist-ssr'), { recursive: true, force: true });
