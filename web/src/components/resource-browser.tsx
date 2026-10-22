import { ToggleButton } from '@kobalte/core/toggle-button';
import { FolderTree } from 'lucide-solid';
import { createEffect, createMemo, createSignal, onCleanup, Show, type JSX } from 'solid-js';
import { SplitPane } from './split-pane';
import { ResourceHeader } from './resource-header';
import { ResourceDetails } from './resource-details';
import type { BrowserState } from '../panel-state';
import { registerShortcut, shortcutLabel } from '../shortcuts';

/** Tree visibility belongs to the browser; hiding it retains navigation and details. */
export function ResourceBrowser(props: {
  name: 'files' | 'git';
  initialTreeVisible?: boolean;
  title: JSX.Element;
  navigation: JSX.Element;
  browser: BrowserState;
  active: boolean;
  empty: string;
}) {
  const active = createMemo(() => props.active);
  const [treeVisible, setTreeVisible] = props.browser.treeVisible;
  if (treeVisible() === undefined) setTreeVisible(props.initialTreeVisible ?? true);
  const [treeOpened, setTreeOpened] = createSignal(treeVisible());
  createEffect(() => {
    if (treeVisible()) setTreeOpened(true);
  });
  const labels =
    props.name === 'git'
      ? { show: '显示 Git 树', hide: '隐藏 Git 树' }
      : { show: '显示文件树', hide: '隐藏文件树' };
  const toggleTree = () => {
    setTreeVisible((visible) => !visible);
    const focused = document.activeElement;
    if (treeVisible() || !(focused instanceof Element)) return;
    const navigation = focused.closest('.resource-navigation, .tree-resize');
    if (!navigation) return;
    // The browser remains focusable when its navigation is hidden.
    (navigation.parentElement as HTMLElement | null)?.focus({ preventScroll: true });
  };
  onCleanup(
    registerShortcut({
      command: 'toggleNavigation',
      scope: 'workspace',
      enabled: active,
      run: toggleTree,
    }),
  );
  const toggle = () => (
    <ToggleButton
      class="icon-button"
      pressed={treeVisible()}
      onChange={toggleTree}
      aria-label={labels.show}
      title={`${treeVisible() ? labels.hide : labels.show}（${shortcutLabel('toggleNavigation')}）`}
    >
      <FolderTree />
    </ToggleButton>
  );
  return (
    <SplitPane
      name={props.name}
      ratio={props.browser.ratio}
      collapsed={!treeVisible()}
      navigation={<Show when={treeOpened()}>{props.navigation}</Show>}
    >
      <Show when={!props.browser.details.selected()}>
        <ResourceHeader actions={toggle()}>{props.title}</ResourceHeader>
      </Show>
      <ResourceDetails state={props.browser.details} empty={props.empty} navigation={toggle()} />
    </SplitPane>
  );
}
