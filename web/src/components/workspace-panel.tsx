import { Tabs } from '@kobalte/core/tabs';
import { Button } from '@kobalte/core/button';
import { createSignal, createEffect, For, Show } from 'solid-js';
import { Globe, PanelRightClose } from 'lucide-solid';
import { Drawer } from './drawer';
import { closeDrawer } from '../overlays';
import { toggleSide } from '../layout';
import {
  panelList,
  activePanel,
  setActivePanel,
  closePanel,
  panelTitle,
  panelDescription,
  findPanel,
  type PanelInstance,
} from '../panels';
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
export function WorkspacePanel() {
  const [opened, setOpened] = createSignal(new Set(['info']));
  createEffect(() => {
    const id = activePanel();
    setOpened((previous) =>
      previous.has(id) ? previous : new Set([...previous, id].filter((key) => findPanel(key))),
    );
  });
  return (
    <Drawer name="agents" class="right-rail workspace-rail" label="工作区侧栏">
      <WorkspaceHeaderMenu>
        {(MenuHeader) => (
          <Tabs class="workspace-tabs" value={activePanel()} onChange={setActivePanel}>
            <MenuHeader>
              <Tabs.List class="workspace-tab-list" aria-label="工作区视图">
                <For each={panelList().map((panel) => panel.id)}>
                  {(id) => {
                    const panel = () => findPanel(id)!;
                    return (
                      <WorkspaceTab
                        value={id}
                        title={panelTitle(panel())}
                        description={panelDescription(panel())}
                        icon={<PanelIcon panel={panel()} />}
                        selected={activePanel() === id}
                        close={panel().fixed ? undefined : () => closePanel(id)}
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
            <For each={panelList().map((panel) => panel.id)}>
              {(id) => {
                const panel = () => findPanel(id)!;
                return (
                  <Tabs.Content
                    class="workspace-tab-content"
                    classList={{ 'standalone-preview': !panel().fixed }}
                    value={id}
                    forceMount
                    hidden={activePanel() !== id}
                  >
                    <Show when={opened().has(id)}>
                      <PanelContent panel={panel()} active={activePanel() === id} />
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
