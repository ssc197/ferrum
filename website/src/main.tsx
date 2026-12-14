import { StrictMode } from 'react';
import { hydrateRoot } from 'react-dom/client';
import App from './App';
import type { RouteId } from './routes';
import './styles.css';

// Every page is prerendered (scripts/prerender.mjs); the root says which page it is, and React hydrates it.
const root = document.getElementById('root')!;
hydrateRoot(
  root,
  <StrictMode>
    <App route={(root.dataset.route ?? 'notFound') as RouteId} />
  </StrictMode>
);
