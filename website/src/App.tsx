import type { ComponentType } from 'react';
import Layout from './Layout';
import type { RouteId } from './routes';
import Home from './pages/Home';
import {
  AgentModePage,
  AgentsPage,
  ChangelogPage,
  CustomizationPage,
  DownloadPage,
  FaqPage,
  HandoffPage,
  NotFoundPage,
  PerformancePage,
  RemotePage,
  TerminalPage,
  VaultPage,
  VsCodePage
} from './pages/Pages';

const PAGES: Record<RouteId, ComponentType> = {
  home: Home,
  vscode: VsCodePage,
  agents: AgentsPage,
  customization: CustomizationPage,
  handoff: HandoffPage,
  vault: VaultPage,
  terminal: TerminalPage,
  agentMode: AgentModePage,
  performance: PerformancePage,
  remote: RemotePage,
  download: DownloadPage,
  changelog: ChangelogPage,
  faq: FaqPage,
  notFound: NotFoundPage
};

export default function App({ route }: { route: RouteId }) {
  const Page = PAGES[route] ?? NotFoundPage;
  return (
    <Layout id={route}>
      <Page />
    </Layout>
  );
}
