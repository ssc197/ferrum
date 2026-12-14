# Ferrum website

The website of [Ferrum](https://github.com/ssc197/ferrum), an agent-first code editor written in Rust.
A static single page: Vite, React and TypeScript. No analytics, no cookies, no external fonts or CDNs.

## Build

```sh
npm install
npm run build      # → dist/
npm run preview    # http://127.0.0.1:4173/ferrum/
```

`npm run build` runs three steps: the client build (`vite build`), a server build of `src/entry-server.tsx`
(`vite build --ssr`, into `dist-ssr/`, removed afterwards), and `scripts/prerender.mjs`. The prerender script
renders every page in `src/routes.ts` with `react-dom/server` and writes `dist/<page>/index.html` (and
`dist/404.html`) with the page text, its own `<title>`, description, canonical URL, Open Graph/Twitter tags and
JSON-LD (SoftwareApplication on the home page, BreadcrumbList on the others, FAQPage on the FAQ). It also writes
`sitemap.xml` and `robots.txt`. In the browser, `src/main.tsx` hydrates the prerendered HTML; every page
works with JavaScript off. Pages are real folders, linked with plain links.

To add a page: an entry in `src/routes.ts`, a component in `src/pages/`, and a line in `src/App.tsx`.

## Where it is served

`site.config.ts` holds the address: `SITE_ORIGIN` (default `https://ssc197.github.io`) and `SITE_BASE`
(default `/ferrum/`, a GitHub Pages project site). Both can also be set as environment variables.
For a custom domain: `SITE_ORIGIN=https://example.org SITE_BASE=/ npm run build`.
Canonical links, Open Graph tags, JSON-LD, `sitemap.xml` and `robots.txt` follow these values.
Search engines read `robots.txt` only at a domain's root, so on a project site submit `sitemap.xml` in the
search engines' webmaster tools; on a custom domain served at `/` the `robots.txt` here is used as is.

## Content

All copy is in `src/content.ts`, `src/routes.ts` (titles and descriptions) and `src/pages/`. Source of truth: Ferrum's README, the user guides in
`packaging/guides/`, and the release notes. `review/feature-coverage.md` maps every README feature line to
where it appears on the site.

## Images

`npm run images` (`scripts/optimise-images.sh`) copies the screenshots and brand files from the Ferrum
repository (`SRC`, default `~/ferrum-export/pub/assets`) and writes AVIF and WebP at 800 and 1600 px wide,
keeping the PNG as a fallback. It needs `cwebp`, `avifenc` and Python with Pillow.

## React Bits

Two components are copied from [React Bits](https://reactbits.dev) (github.com/DavidHDev/react-bits,
TypeScript + CSS variants) into `src/components/reactbits/`:

- `SpotlightCard`: the "Why Ferrum" tiles. Unchanged.
- `GradientText`: the "Ferrum" heading. Changed: a `runFor` prop stops its animation after a few seconds,
  so the page does no work while idle.

Both pause when off-screen and stay static with `prefers-reduced-motion: reduce`.

**Licence.** React Bits is under "MIT + Commons Clause License Condition v1.0", copyright (c) 2026 David Haz
(full text in `src/components/reactbits/LICENSE.md`, kept beside the components). It allows using, copying,
modifying and publishing the components **as part of an application, website or product**, including
commercially, provided the copyright and permission notice are kept. The Commons Clause forbids selling,
sublicensing or redistributing **the components themselves** (alone, in a bundle or as a port). Using them
inside this website is allowed. These files keep React Bits' licence and are not covered by any licence
chosen for the rest of this repository. If this repository is ever published, they stay part of the site,
not offered as components on their own.

## Trademarks

Ferrum is an independent project, not affiliated with, endorsed by or sponsored by Microsoft, Anthropic or
OpenAI. "Visual Studio Code", "VS Code" and "Windows" are trademarks of Microsoft; "Claude" and "Claude Code"
of Anthropic; "Codex" of OpenAI. The site uses no logos of these companies.
