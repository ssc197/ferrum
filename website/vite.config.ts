import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { SITE_BASE, SITE_URL } from './site.config.ts';

// The client build and the server build (for prerendering, see scripts/prerender.mjs) share this config.
export default defineConfig({
  base: SITE_BASE,
  plugins: [react()],
  define: { __SITE_URL__: JSON.stringify(SITE_URL) },
  build: { target: 'es2022', cssCodeSplit: false }
});
