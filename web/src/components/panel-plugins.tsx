import { createSignal, Show, type Component } from 'solid-js';
import { createDelayedLoading } from '../delayed-loading';
import type { PanelInstance } from '../panels';
import { createResourceView } from '../detail-state';
import { createBrowserState } from '../panel-state';
import { createDebugState } from '../debug-state';

// A refreshing resource suspends its ancestor. Keep module loading outside Suspense.
function loader(load: () => Promise<Component<any>>) {
  const [component, setComponent] = createSignal<Component<any>>();
  let pending: Promise<void> | undefined;
  return () => {
    pending ??= load().then((component) => {
      setComponent(() => component);
    });
    return component();
  };
}

const panels = {
  debug: loader(() => import('./debug-panel').then((module) => module.DebugPanel)),
  agent: loader(() => import('./agent-plugin').then((module) => module.AgentPlugin)),
  web: loader(() => import('./preview-panel').then((module) => module.PreviewPanel)),
  diff: loader(() => import('./diff-panel').then((module) => module.DiffPanel)),
  explorer: loader(() => import('./explorer-panel').then((module) => module.ExplorerPanel)),
  git: loader(() => import('./git-panel').then((module) => module.GitPanel)),
};

/** Every target is explicit. Passive state survives unmounting; effects do not. */
export function PanelContent(props: {
  panel: PanelInstance;
  active: boolean;
  selectAgent?: (id: string) => void;
}) {
  const spec = props.panel.spec;
  const panel = panels[spec.kind];
  const showLoading = createDelayedLoading(() => props.active && !panel());
  return (
    <Show
      when={panel()}
      fallback={
        <Show when={showLoading()}>
          <p class="resource-empty" role="status">
            正在加载面板…
          </p>
        </Show>
      }
    >
      {(component) => (
        <PanelBody
          component={component()}
          panel={props.panel}
          active={props.active}
          selectAgent={props.selectAgent}
        />
      )}
    </Show>
  );
}

function PanelBody(props: {
  component: Component<any>;
  panel: PanelInstance;
  active: boolean;
  selectAgent?: (id: string) => void;
}) {
  const Panel = props.component;
  const spec = props.panel.spec;
  switch (spec.kind) {
    case 'debug':
      return (
        <Panel
          sessionId={spec.sessionId}
          active={props.active}
          state={(props.panel.debug ??= createDebugState())}
        />
      );
    case 'agent':
      return (
        <Panel
          sessionId={spec.sessionId}
          active={props.active}
          select={props.selectAgent}
          showBotInfo={props.panel.id === 'info'}
        />
      );
    case 'web':
      return <Panel target={{ kind: 'url', url: spec.url }} />;
    case 'diff':
      return <Panel target={spec.target} view={(props.panel.view ??= createResourceView())} />;
    case 'explorer':
      return (
        <Panel
          directory={spec.directory}
          path={spec.path}
          line={props.panel.spec.kind === 'explorer' ? props.panel.spec.line : undefined}
          state={(props.panel.browser ??= createBrowserState())}
          active={props.active}
        />
      );
    case 'git':
      return (
        <Panel
          directory={spec.directory}
          path={spec.path}
          state={(props.panel.browser ??= createBrowserState())}
          active={props.active}
        />
      );
  }
}
