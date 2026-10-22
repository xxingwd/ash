import { ContextMenu } from '@kobalte/core/context-menu';
import { createSignal, type Component, type JSX } from 'solid-js';
import { panelDescription, type Workspace } from '../panels';
import { toggleSide } from '../layout';
import { actions } from '../actions';
import { MenuTrigger } from './context-menu';
import { modalOpen } from '../overlays';

export function WorkspaceHeaderMenu(props: {
  workspace: Workspace;
  children: (Trigger: Component<{ children: JSX.Element }>) => JSX.Element;
}) {
  const [target, setTarget] = createSignal(props.workspace.active());
  const focus = { restore: true };
  let trigger!: HTMLDivElement;
  const panel = () => props.workspace.find(target());
  const Trigger: Component<{ children: JSX.Element }> = (triggerProps) => (
    <MenuTrigger
      class="workspace-panel-heading"
      ref={(element) => (trigger = element)}
      focus={focus}
      onTarget={(element) => {
        const tab = element instanceof Element ? element.closest<HTMLElement>('[data-tab-value]') : null;
        setTarget(tab?.dataset.tabValue ?? props.workspace.active());
      }}
    >
      {triggerProps.children}
    </MenuTrigger>
  );
  // Tabs must provide their own collection beneath Kobalte's menu collection.
  return (
    <ContextMenu modal={false} placement="bottom-start" flip slide shift={8} gutter={2}>
      {props.children(Trigger)}
      <ContextMenu.Portal mount={trigger?.closest<HTMLElement>('.drawer-panel') ?? document.body}>
        <ContextMenu.Content
          id="context-menu"
          class="context-menu"
          aria-label="工作区标签操作"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (!focus.restore || modalOpen()) return;
            const tab =
              trigger.querySelector<HTMLElement>(`[role="tab"][data-tab-value="${CSS.escape(target())}"]`) ??
              trigger.querySelector<HTMLElement>(
                `[role="tab"][data-tab-value="${CSS.escape(props.workspace.active())}"]`,
              );
            tab?.focus({ preventScroll: true });
          }}
        >
          <ContextMenu.Item
            as="button"
            type="button"
            disabled={!panel() || panel()!.fixed}
            onSelect={() => props.workspace.close(target())}
          >
            关闭面板
          </ContextMenu.Item>
          <ContextMenu.Item
            as="button"
            type="button"
            disabled={!panel() || panel()!.fixed}
            onSelect={() => {
              const value = panel();
              if (value) void actions.copyText(panelDescription(value));
            }}
          >
            {panel()?.spec.kind === 'web'
              ? '复制网页链接'
              : panel()?.spec.kind === 'agent'
                ? '复制 Agent 信息'
                : '复制文件路径'}
          </ContextMenu.Item>
          <ContextMenu.Separator class="menu-separator" />
          <ContextMenu.Item
            as="button"
            type="button"
            onSelect={() => {
              focus.restore = false;
              toggleSide('right');
              document.getElementById('toggle-agents')?.focus({ preventScroll: true });
            }}
          >
            隐藏右侧面板
          </ContextMenu.Item>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu>
  );
}
