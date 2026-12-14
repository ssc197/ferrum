import { ROUTES, type Route } from './routes';
import { FAQ, VERSION } from './content';

// The <head> tags of one page: title, description, canonical, Open Graph, Twitter card and JSON-LD.
export const SITE_URL: string = __SITE_URL__;

const esc = (s: string) =>
  s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const json = (o: unknown) => JSON.stringify(o).replace(/</g, '\\u003c');

export const pageUrl = (r: Route) => SITE_URL + r.path;

function jsonLd(r: Route): unknown[] {
  if (r.id === 'notFound') return [];
  if (r.id === 'home') {
    return [
      {
        '@context': 'https://schema.org',
        '@type': 'SoftwareApplication',
        name: 'Ferrum',
        description: r.description,
        applicationCategory: 'DeveloperApplication',
        operatingSystem: 'Windows, macOS, Linux',
        softwareVersion: VERSION,
        license: 'https://github.com/ssc197/ferrum#license',
        url: SITE_URL,
        downloadUrl: 'https://github.com/ssc197/ferrum/releases/latest',
        image: SITE_URL + 'social-preview.png',
        offers: { '@type': 'Offer', price: '0', priceCurrency: 'USD' }
      }
    ];
  }
  const out: unknown[] = [
    {
      '@context': 'https://schema.org',
      '@type': 'BreadcrumbList',
      itemListElement: [
        { '@type': 'ListItem', position: 1, name: 'Ferrum', item: SITE_URL },
        { '@type': 'ListItem', position: 2, name: r.crumb, item: pageUrl(r) }
      ]
    }
  ];
  if (r.id === 'faq') {
    out.push({
      '@context': 'https://schema.org',
      '@type': 'FAQPage',
      mainEntity: FAQ.map(f => ({ '@type': 'Question', name: f.q, acceptedAnswer: { '@type': 'Answer', text: f.a } }))
    });
  }
  return out;
}

export function headFor(r: Route): string {
  const url = pageUrl(r);
  const img = SITE_URL + 'social-preview.png';
  const tags = [
    `<title>${esc(r.title)}</title>`,
    `<meta name="description" content="${esc(r.description)}" />`,
    r.id === 'notFound' ? '<meta name="robots" content="noindex" />' : `<link rel="canonical" href="${url}" />`,
    `<meta property="og:type" content="website" />`,
    `<meta property="og:site_name" content="Ferrum" />`,
    `<meta property="og:title" content="${esc(r.title)}" />`,
    `<meta property="og:description" content="${esc(r.description)}" />`,
    `<meta property="og:url" content="${url}" />`,
    `<meta property="og:image" content="${img}" />`,
    `<meta property="og:image:width" content="1280" />`,
    `<meta property="og:image:height" content="640" />`,
    `<meta property="og:image:alt" content="The Ferrum icon and name: an agent-first code editor written in Rust" />`,
    `<meta name="twitter:card" content="summary_large_image" />`,
    `<meta name="twitter:title" content="${esc(r.title)}" />`,
    `<meta name="twitter:description" content="${esc(r.description)}" />`,
    `<meta name="twitter:image" content="${img}" />`,
    ...jsonLd(r).map(o => `<script type="application/ld+json">${json(o)}</script>`)
  ];
  return tags.join('\n    ');
}

export function sitemap(lastmod: string): string {
  const urls = ROUTES.filter(r => r.id !== 'notFound')
    .map(r => `  <url><loc>${pageUrl(r)}</loc><lastmod>${lastmod}</lastmod></url>`)
    .join('\n');
  return `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${urls}\n</urlset>\n`;
}

export function robots(): string {
  return `User-agent: *\nAllow: /\n\nSitemap: ${SITE_URL}sitemap.xml\n`;
}
