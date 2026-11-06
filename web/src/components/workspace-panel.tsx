import { Tabs } from '@kobalte/core/tabs';
import { createEffect, For, Show } from 'solid-js';
import { Bug, Globe } from 'lucide-solid';
import { PanelSidebar } from './panel-sidebar';
import { panelTitle, panelDescription, type Workspace, type PanelInstance } from '../panels';
import { collapsed } from '../layout';
import { drawer } from '../overlays';
import { createMediaQuery } from '../media';
import { PanelContent } from './panel-plugins';
import { PanelTab } from './panel-tab';
import { Icon } from './icon';
import { WorkspaceHeaderMenu } from './workspace-menu';

function PanelIcon(props: { panel: PanelInstance }) {
  const kind = props.panel.spec.kind;
  if (kind === 'debug') return <Bug aria-hidden="true" />;
  return kind === 'web' ? (
    <Globe aria-hidden="true" />
  ) : (
    <Icon name={kind === 'agent' ? 'info' : kind === 'explorer' ? 'folder' : 'git'} />
  );
}

/** The host owns tab lifecycle; content and resource state belong to each plugin instance. */
export function WorkspacePanel(props: { workspace: Workspace }) {
  const workspace = props.workspace;
  // The board's conversation tab belongs to its layout, not the resource list.
  if (!workspace.find(workspace.active())) workspace.select('info');
  return (
    <WorkspaceHeaderMenu workspace={workspace} value={workspace.active()}>
      {(MenuHeader) => (
        <PanelSidebar
          label="工作区侧栏"
          value={workspace.active()}
          onChange={workspace.select}
          heading={MenuHeader}
          tabs={<WorkspaceTabs workspace={workspace} />}
        >
          <WorkspaceContents workspace={workspace} />
        </PanelSidebar>
      )}
    </WorkspaceHeaderMenu>
  );
}

/** Resource tabs are shared by the session and board sidebars. */
export function WorkspaceTabs(props: { workspace: Workspace }) {
  const workspace = props.workspace;
  return (
    <For each={workspace.panels().map((panel) => panel.id)}>
      {(id) => {
        const panel = () => workspace.find(id)!;
        return (
          <PanelTab
            value={id}
            title={panelTitle(panel())}
            description={panelDescription(panel())}
            icon={<PanelIcon panel={panel()} />}
            selected={workspace.active() === id}
            close={panel().fixed ? undefined : () => workspace.close(id)}
          />
        );
      }}
    </For>
  );
}

export function WorkspaceContents(props: { workspace: Workspace; selectAgent?: (id: string) => void }) {
  const workspace = props.workspace;
  const desktop = createMediaQuery('(min-width: 1051px)');
  const visible = () => (desktop() ? !collapsed().right : drawer() === 'agents');
  createEffect(() => {
    if (visible()) workspace.find(workspace.active())?.opened[1](true);
  });
  return (
    <For each={workspace.panels().map((panel) => panel.id)}>
      {(id) => {
        const panel = () => workspace.find(id)!;
        return (
          <Tabs.Content
            class="workspace-tab-content"
            classList={{ 'standalone-preview': !panel().fixed }}
            value={id}
            forceMount
            hidden={workspace.active() !== id}
          >
            <Show when={panel().opened[0]()}>
              <PanelContent
                panel={panel()}
                active={visible() && workspace.active() === id}
                selectAgent={props.selectAgent}
              />
            </Show>
          </Tabs.Content>
        );
      }}
    </For>
  );
}
