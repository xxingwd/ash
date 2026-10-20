import { ToggleButton } from '@kobalte/core/toggle-button';
import { FolderTree } from 'lucide-solid';
import { createEffect, createSignal, Show, type JSX } from 'solid-js';
import { SplitPane } from './split-pane';
import { ResourceHeader } from './resource-header';
import { createDetails, ResourceDetails } from './resource-details';

/** Tree visibility belongs to the browser; hiding it retains navigation and details. */
export function ResourceBrowser(props: {
  name: 'files' | 'git';
  storageKey?: string;
  initialTreeVisible?: boolean;
  title: JSX.Element;
  navigation: JSX.Element;
  state: ReturnType<typeof createDetails>;
  active: boolean;
  empty: string;
}) {
  const [treeVisible, setTreeVisible] = createSignal(props.initialTreeVisible ?? true);
  const [treeOpened, setTreeOpened] = createSignal(treeVisible());
  createEffect(() => {
    if (treeVisible()) setTreeOpened(true);
  });
  const labels =
    props.name === 'git'
      ? { show: '显示 Git 树', hide: '隐藏 Git 树' }
      : { show: '显示文件树', hide: '隐藏文件树' };
  const toggle = () => (
    <ToggleButton
      class="icon-button"
      pressed={treeVisible()}
      onChange={setTreeVisible}
      aria-label={labels.show}
      title={treeVisible() ? labels.hide : labels.show}
    >
      <FolderTree />
    </ToggleButton>
  );
  return (
    <SplitPane
      name={props.name}
      storageKey={props.storageKey}
      collapsed={!treeVisible()}
      navigation={<Show when={treeOpened()}>{props.navigation}</Show>}
    >
      <Show when={!props.state.selected()}>
        <ResourceHeader actions={toggle()}>{props.title}</ResourceHeader>
      </Show>
      <ResourceDetails state={props.state} active={props.active} empty={props.empty} navigation={toggle()} />
    </SplitPane>
  );
}
