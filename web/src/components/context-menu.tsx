import { createEffect, For, onCleanup, type JSX } from 'solid-js';
import { ContextMenu, useContextMenuContext } from '@kobalte/core/context-menu';
import { useMenuContext } from '@kobalte/core/menu';
import { modalOpen } from '../overlays';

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
export type RowMenuAction = {
  id: string;
  label: string;
  disabled: boolean;
  run: (returnFocus: HTMLElement | null) => void;
};

export function RowMenu(props: { label: string; actions: readonly RowMenuAction[]; children: JSX.Element }) {
  let trigger!: HTMLDivElement;
  const focus = { restore: true };
  const focusTarget = () => trigger.querySelector<HTMLElement>('button');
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
          aria-label={props.label}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (focus.restore && !modalOpen()) focusTarget()?.focus({ preventScroll: true });
          }}
        >
          <For each={props.actions.map(({ id }) => id)}>
            {(id) => {
              const item = () => props.actions.find((action) => action.id === id)!;
              return (
                <ContextMenu.Item
                  as="button"
                  type="button"
                  data-menu-action={id}
                  disabled={item().disabled}
                  onSelect={() => item().run(focusTarget())}
                >
                  {item().label}
                </ContextMenu.Item>
              );
            }}
          </For>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu>
  );
}
