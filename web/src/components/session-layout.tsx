import { createMemo, Show } from 'solid-js';
import { header, openedProject, ui } from '../store';
import { terminalTabs } from '../terminal-state';
import { WorkspaceContext } from '../workspace-context';
import { SessionPane } from './session-pane';
import { TerminalDock } from './terminal-dock';
import { WorkspacePanel } from './workspace-panel';

export function SessionLayout() {
  const workspace = createMemo(() => {
    header.version();
    return ui.opened?.workspace;
  });
  const directory = createMemo(() => {
    header.version();
    return openedProject()?.directory;
  });
  return (
    <WorkspaceContext.Provider value={workspace}>
      <main id="main-content" class="center-workspace" tabIndex="-1">
        <SessionPane
          paneId="primary"
          route={(header.version(), ui.surface.kind === 'session' ? ui.surface.route : undefined)}
          target={() => {
            header.version();
            return ui.opened;
          }}
        />
        <Show when={directory()} keyed>
          <Show when={terminalTabs().length > 0}>
            <TerminalDock />
          </Show>
        </Show>
      </main>
      <Show
        when={workspace()}
        keyed
        fallback={<aside class="right-rail workspace-rail" aria-label="工作区侧栏" />}
      >
        {(value) => <WorkspacePanel workspace={value} />}
      </Show>
    </WorkspaceContext.Provider>
  );
}
