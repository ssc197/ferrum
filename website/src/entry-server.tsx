import { StrictMode } from 'react';
import { renderToString } from 'react-dom/server';
import App from './App';
import type { RouteId } from './routes';

export { ROUTES } from './routes';
export { headFor, sitemap, robots } from './head';

export function render(route: RouteId): string {
  return renderToString(
    <StrictMode>
      <App route={route} />
    </StrictMode>
  );
}
