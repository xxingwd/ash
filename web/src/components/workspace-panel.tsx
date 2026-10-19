import { Tabs } from '@kobalte/core/tabs';
import { Button } from '@kobalte/core/button';
import { createSignal, createEffect, For, Show } from 'solid-js';
import { PanelRightClose } from 'lucide-solid';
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
} from '../panels';
import { PanelContent } from './panel-plugins';
import { ClosableTab } from './closable-tab';
import { Icon } from './icon';
import { WorkspaceHeaderMenu } from './workspace-menu';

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
                      <Show
                        when={panel().fixed}
                        fallback={
                          <ClosableTab
                            value={id}
                            title={panelTitle(panel())}
                            description={panelDescription(panel())}
                            selected={activePanel() === id}
                            close={() => closePanel(id)}
                          />
                        }
                      >
                        <Tabs.Trigger class="workspace-tab" value={id} data-tab-value={id}>
                          <Icon name={id === 'info' ? 'info' : id === 'files' ? 'folder' : 'git'} />
                          {panelTitle(panel())}
                        </Tabs.Trigger>
                      </Show>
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
