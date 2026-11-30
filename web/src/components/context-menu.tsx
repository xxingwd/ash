import { createEffect, onCleanup, Show, type JSX } from 'solid-js';
import { ContextMenu, useContextMenuContext } from '@kobalte/core/context-menu';
import { useMenuContext } from '@kobalte/core/menu';
import { actions } from '../actions';
import { facts, header, sessionInteractionLocked, projectOrderBusy, projects, ui } from '../store';
import type { Project } from '../protocol';
import { modalOpen, setDeleteSessionTarget, setRenameSessionTarget } from '../overlays';

let activeMenu: ((restoreFocus: boolean) => HTMLElement | null) | null = null;
export function isMenuOpen() {
  return activeMenu !== null;
}
export function closeContextMenu(restoreFocus = true) {
  return activeMenu?.(restoreFocus) ?? null;
}
export function MenuTrigger(props: {
  focus: { restore: boolean };
  focusTarget: () => HTMLElement | null;
  children: JSX.Element;
  class?: string;
  ref?: (element: HTMLDivElement) => void;
  onTarget?: (target: EventTarget | null) => void;
}) {
  const menu = useMenuContext();
  const context = useContextMenuContext();
  let trigger!: HTMLDivElement;
  let held = false;
  const close = (restoreFocus = true) => {
    const target = props.focusTarget();
    props.focus.restore = restoreFocus;
    menu.close();
    return target;
  };
  createEffect(() => {
    if (menu.isOpen()) {
      activeMenu?.(false);
      props.focus.restore = true;
      activeMenu = close;
    } else if (activeMenu === close) activeMenu = null;
  });
  onCleanup(() => {
    if (activeMenu === close) activeMenu = null;
  });
  return (
    <ContextMenu.Trigger
      ref={(element: HTMLDivElement) => {
        trigger = element;
        props.ref?.(element);
      }}
      class={props.class ?? 'row-menu-trigger'}
      data-menu-open={menu.isOpen() ? '' : undefined}
      onContextMenu={(event: MouseEvent) => props.onTarget?.(event.target)}
      onKeyDown={(event: KeyboardEvent) => {
        if (event.key !== 'ContextMenu' && !(event.shiftKey && event.key === 'F10')) return;
        event.preventDefault();
        props.onTarget?.(event.target);
        const bounds = trigger.getBoundingClientRect();
        context.setAnchorRect({ x: bounds.left + 16, y: bounds.bottom });
        menu.open(true);
      }}
      onPointerDown={(event: PointerEvent) => {
        props.onTarget?.(event.target);
        held = event.pointerType === 'touch' || event.pointerType === 'pen';
      }}
      oncapture:click={(event: MouseEvent) => {
        if (held && menu.isOpen()) {
          event.preventDefault();
          event.stopPropagation();
        }
        held = false;
      }}
    >
      {props.children}
    </ContextMenu.Trigger>
  );
}
export function RowMenu(props: {
  project: Project;
  session?: string;
  onArchiveBelow?: (id: string, returnFocus: HTMLElement | null) => void;
  children: JSX.Element;
}) {
  let trigger!: HTMLDivElement;
  const focus = { restore: true };
  const focusTarget = () => trigger.querySelector<HTMLElement>('button');
  const busy = () => {
    header.version();
    return props.session !== undefined && sessionInteractionLocked(props.session);
  };
  const projectIndex = () => {
    projects.version();
    return ui.projects.findIndex((project) => project.id === props.project.id);
  };
  const moveProject = (direction: -1 | 1) => {
    const index = projectIndex();
    const before = direction < 0 ? ui.projects[index - 1] : ui.projects[index + 2];
    void actions.reorderProject(props.project.id, before?.id ?? null);
  };
  const copyDisabled = () => {
    projects.version();
    return busy() || !!facts.sessions.get(props.session!)?.active_turn_id;
  };
  return (
    <ContextMenu modal={false} placement="right-start" flip slide shift={8} gutter={2}>
      <div ref={trigger} class="row-menu-anchor">
        <MenuTrigger focus={focus} focusTarget={focusTarget}>
          {props.children}
        </MenuTrigger>
      </div>
      <ContextMenu.Portal>
        <ContextMenu.Content
          id="context-menu"
          class="context-menu"
          aria-label={props.session ? '会话操作' : '项目操作'}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (focus.restore && !modalOpen()) focusTarget()?.focus({ preventScroll: true });
          }}
        >
          <Show
            when={props.session}
            fallback={
              <>
                <ContextMenu.Item
                  as="button"
                  type="button"
                  data-menu-action="new"
                  onSelect={() => actions.openProject(props.project)}
                >
                  新建会话
                </ContextMenu.Item>
                <ContextMenu.Item
                  as="button"
                  type="button"
                  data-menu-action="move-up"
                  disabled={projectOrderBusy() || projectIndex() <= 0}
                  onSelect={() => moveProject(-1)}
                >
                  上移项目
                </ContextMenu.Item>
                <ContextMenu.Item
                  as="button"
                  type="button"
                  data-menu-action="move-down"
                  disabled={
                    projectOrderBusy() || projectIndex() < 0 || projectIndex() >= ui.projects.length - 1
                  }
                  onSelect={() => moveProject(1)}
                >
                  下移项目
                </ContextMenu.Item>
                <ContextMenu.Item
                  as="button"
                  type="button"
                  data-menu-action="copy-path"
                  onSelect={() => actions.copyText(props.project.directory)}
                >
                  复制项目路径
                </ContextMenu.Item>
                <ContextMenu.Item
                  as="button"
                  type="button"
                  data-menu-action="remove"
                  onSelect={() => actions.removeProject(props.project.directory)}
                >
                  移出项目列表
                </ContextMenu.Item>
              </>
            }
          >
            <ContextMenu.Item
              as="button"
              type="button"
              data-menu-action="rename"
              disabled={busy()}
              onSelect={() => {
                const id = props.session!;
                const title = facts.sessions.get(id)?.title || '新会话';
                const returnFocus = trigger.querySelector<HTMLElement>('button');
                setTimeout(() => setRenameSessionTarget({ id, title, returnFocus }), 0);
              }}
            >
              重命名
            </ContextMenu.Item>
            <ContextMenu.Item
              as="button"
              data-menu-action="copy-session"
              disabled={copyDisabled()}
              onSelect={() => actions.duplicateSession(props.session!)}
            >
              复制会话
            </ContextMenu.Item>
            <ContextMenu.Item
              as="button"
              data-menu-action="archive"
              disabled={busy()}
              onSelect={() => actions.setSessionArchived(props.session!, true)}
            >
              归档会话
            </ContextMenu.Item>
            <Show when={props.onArchiveBelow}>
              <ContextMenu.Item
                as="button"
                type="button"
                disabled={busy()}
                onSelect={() =>
                  props.onArchiveBelow?.(props.session!, trigger.querySelector<HTMLElement>('button'))
                }
              >
                归档此会话及以下会话
              </ContextMenu.Item>
            </Show>
            <ContextMenu.Item
              as="button"
              data-menu-action="delete"
              disabled={busy()}
              onSelect={() => {
                const id = props.session!;
                const title = facts.sessions.get(id)?.title || '新会话';
                const returnFocus = trigger.querySelector<HTMLElement>('button');
                setTimeout(() => setDeleteSessionTarget({ id, title, returnFocus }), 0);
              }}
            >
              删除会话
            </ContextMenu.Item>
          </Show>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu>
  );
}
