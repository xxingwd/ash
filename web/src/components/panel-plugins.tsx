import { lazy } from 'solid-js';
import type { PanelInstance } from '../panels';
import { createResourceView } from '../detail-state';
import { createBrowserState } from '../panel-state';

const Agent = lazy(() => import('./agent-plugin').then((m) => ({ default: m.AgentPlugin })));
const Explorer = lazy(() => import('./explorer-panel').then((m) => ({ default: m.ExplorerPanel })));
const Git = lazy(() => import('./git-panel').then((m) => ({ default: m.GitPanel })));
const Preview = lazy(() => import('./preview-panel').then((m) => ({ default: m.PreviewPanel })));
const Diff = lazy(() => import('./diff-panel').then((m) => ({ default: m.DiffPanel })));

/** Every target is explicit. Passive state survives unmounting; effects do not. */
export function PanelContent(props: { panel: PanelInstance; active: boolean }) {
  const spec = props.panel.spec;
  switch (spec.kind) {
    case 'agent':
      return <Agent sessionId={spec.sessionId} active={props.active} />;
    case 'web':
      return <Preview target={{ kind: 'url', url: spec.url }} />;
    case 'diff':
      return <Diff target={spec.target} view={(props.panel.view ??= createResourceView())} />;
    case 'explorer':
      return (
        <Explorer
          directory={spec.directory}
          path={spec.path}
          line={props.panel.spec.kind === 'explorer' ? props.panel.spec.line : undefined}
          state={(props.panel.browser ??= createBrowserState())}
          active={props.active}
        />
      );
    case 'git':
      return (
        <Git
          directory={spec.directory}
          path={spec.path}
          state={(props.panel.browser ??= createBrowserState())}
          active={props.active}
        />
      );
  }
}
