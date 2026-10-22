import { Tabs } from '@kobalte/core/tabs';
import { Button } from '@kobalte/core/button';
import { createEffect, For, Show, Suspense } from 'solid-js';
import { Globe, PanelRightClose } from 'lucide-solid';
import { Drawer } from './drawer';
import { closeDrawer } from '../overlays';
import { toggleSide } from '../layout';
import { panelTitle, panelDescription, type Workspace, type PanelInstance } from '../panels';
import { collapsed } from '../layout';
import { drawer } from '../overlays';
import { createMediaQuery } from '../media';
import { PanelContent } from './panel-plugins';
import { WorkspaceTab } from './workspace-tab';
import { Icon } from './icon';
import { WorkspaceHeaderMenu } from './workspace-menu';

function PanelIcon(props: { panel: PanelInstance }) {
  const kind = props.panel.spec.kind;
  return kind === 'web' ? (
    <Globe aria-hidden="true" />
  ) : (
    <Icon name={kind === 'agent' ? 'info' : kind === 'explorer' ? 'folder' : 'git'} />
  );
}

/** The host owns tab lifecycle; content and resource state belong to each plugin instance. */
export function WorkspacePanel(props: { workspace: Workspace }) {
  const workspace = props.workspace;
  const desktop = createMediaQuery('(min-width: 1051px)');
  const visible = () => (desktop() ? !collapsed().right : drawer() === 'agents');
  createEffect(() => {
    if (visible()) workspace.find(workspace.active())?.opened[1](true);
  });
  return (
    <Drawer name="agents" class="right-rail workspace-rail" label="工作区侧栏">
      <WorkspaceHeaderMenu workspace={workspace}>
        {(MenuHeader) => (
          <Tabs
            class="workspace-tabs"
            data-shortcut-scope="workspace"
            value={workspace.active()}
            onChange={workspace.select}
          >
            <MenuHeader>
              <Tabs.List class="workspace-tab-list" aria-label="工作区视图">
                <For each={workspace.panels().map((panel) => panel.id)}>
                  {(id) => {
                    const panel = () => workspace.find(id)!;
                    return (
                      <WorkspaceTab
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
              </Tabs.List>
              <Button
                class="icon-button desktop-right-toggle"
                aria-label="折叠工作区侧栏"
                onClick={() => toggleSide('right')}
              >
                <PanelRightClose />
              </Button>
              <Button
                class="icon-button drawer-close"
                data-close-drawer
                aria-label="关闭状态侧栏"
                onClick={() => closeDrawer()}
              >
                <Icon name="close" />
              </Button>
            </MenuHeader>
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
                      <Suspense fallback={<p class="resource-empty">正在加载面板…</p>}>
                        <PanelContent panel={panel()} active={visible() && workspace.active() === id} />
                      </Suspense>
                    </Show>
                  </Tabs.Content>
                );
              }}
            </For>
          </Tabs>
        )}
      </WorkspaceHeaderMenu>
    </Drawer>
  );
}
