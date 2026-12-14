// The one place that says where the site is served.
// Default: GitHub Pages project site https://ssc197.github.io/ferrum/
// Custom domain later: change SITE_ORIGIN (e.g. 'https://ferrum.example') and SITE_BASE to '/',
// or pass both as environment variables at build time.
export const SITE_ORIGIN = process.env.SITE_ORIGIN ?? 'https://ssc197.github.io';
export const SITE_BASE = process.env.SITE_BASE ?? '/ferrum/';
export const SITE_URL = SITE_ORIGIN.replace(/\/$/, '') + SITE_BASE;
