import { Show, type JSX } from 'solid-js';
import { SessionPane } from './session-pane';
import type { SessionWorkspace } from '../session-workspace';
import { sessionPath } from '../navigation';
import { WorkspacePanel } from './workspace-panel';
import { WorkspaceContext } from '../workspace-context';
import { TerminalDock } from './terminal-dock';
import { terminalTabs } from '../terminal-state';

export function SessionLayout(props: {
  workspace: SessionWorkspace;
  bots?: boolean;
  botInfo?: (id: string) => JSX.Element;
}) {
  const workspace = props.workspace;
  return (
    <WorkspaceContext.Provider value={workspace.panel}>
      <main id="main-content" class="center-workspace" tabIndex="-1">
        <SessionPane paneId="primary" workspace={workspace} bots={props.bots} />
        <Show when={terminalTabs().length > 0}>
          <TerminalDock />
        </Show>
      </main>
      <Show when={workspace.sidePanel() && workspace.panel()} keyed>
        {(panel) => (
          <WorkspacePanel
            workspace={panel}
            source={workspace}
            info={{
              session: workspace.session,
              sessionId: workspace.sessionId,
              tree: workspace.tree,
              tasks: workspace.tasks,
              refresh: workspace.connect,
              refreshing: workspace.connecting,
              resume: () => (props.bots ? undefined : workspace.resumeQueue()),
              select: (id) => workspace.open(sessionPath(id)),
              extra: (session) => props.botInfo?.(session.root_id),
            }}
          />
        )}
      </Show>
    </WorkspaceContext.Provider>
  );
}
