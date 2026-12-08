import { createDelayedLoading } from '../delayed-loading';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { Tooltip, TooltipTrigger } from './tooltip';
import { FolderTree } from 'lucide-solid';
import { createEffect, createMemo, createSignal, onCleanup, Show, type JSX } from 'solid-js';
import { SplitPane } from './split-pane';
import { ResourceHeader } from './resource-header';
import { ResourceDetails } from './resource-details';
import type { BrowserState } from '../panel-state';
import type { PreviewTarget } from '../inspector';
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
  defaultRatio?: number;
  wideNavigation?: boolean;
  navigationLabel?: string;
  separatorLabel?: string;
}) {
  const active = createMemo(() => props.active);
  const [treeVisible, setTreeVisible] = props.browser.treeVisible;
  if (treeVisible() === undefined) setTreeVisible(props.initialTreeVisible ?? true);
  const [treeOpened, setTreeOpened] = createSignal(treeVisible());
  createEffect(() => {
    if (treeVisible()) setTreeOpened(true);
  });
  const labels = () =>
    props.navigationLabel
      ? { show: `显示${props.navigationLabel}`, hide: `隐藏${props.navigationLabel}` }
      : props.name === 'git'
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
    <Tooltip
      content={`${treeVisible() ? labels().hide : labels().show}（${shortcutLabel('toggleNavigation')}）`}
    >
      <TooltipTrigger
        as={ToggleButton}
        class="icon-button"
        pressed={treeVisible()}
        onChange={toggleTree}
        aria-label={labels().show}
      >
        <FolderTree />
      </TooltipTrigger>
    </Tooltip>
  );
  // A newly opened file stays hidden until it can render. A loading placeholder would replace the current detail.
  const [shown, setShown] = createSignal<PreviewTarget>();
  createEffect(() => {
    const entries = props.browser.details.entries();
    const current = props.browser.details.selected();
    if (!current) {
      setShown(undefined);
      return;
    }
    if (props.browser.details.view(current).ready[0]()) setShown(current);
    else if (shown() && !entries.includes(shown()!)) setShown(undefined);
  });
  const loading = createDelayedLoading(() => {
    const current = props.browser.details.selected();
    return !!current && !props.browser.details.view(current).ready[0]();
  });
  return (
    <SplitPane
      name={props.name}
      ratio={props.browser.ratio}
      collapsed={!treeVisible()}
      defaultRatio={props.defaultRatio}
      wideNavigation={props.wideNavigation}
      separatorLabel={props.separatorLabel}
      navigation={<Show when={treeOpened()}>{props.navigation}</Show>}
    >
      <Show when={!shown()}>
        <ResourceHeader actions={toggle()}>{props.title}</ResourceHeader>
      </Show>
      <ResourceDetails
        shown={shown()}
        state={props.browser.details}
        empty={props.empty}
        pending={!!props.browser.details.selected() && !shown()}
        loading={loading()}
        navigation={toggle()}
      />
    </SplitPane>
  );
}
