import { Tabs } from '@kobalte/core/tabs';
import { IconButton } from './icon-button';
import { Icon } from './icon';
import { createEffect, onCleanup, Show, type JSX } from 'solid-js';

export function PanelTab(props: {
  ref?: (root: HTMLDivElement) => void;
  value: string;
  title: string;
  description?: string;
  icon?: JSX.Element;
  selected: boolean;
  close?: () => void;
  closeLabel?: string;
}) {
  let root!: HTMLDivElement,
    frame = 0;
  function reveal() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const list = root.parentElement;
      if (!list) return;
      const tab = root.getBoundingClientRect(),
        viewport = list.getBoundingClientRect();
      if (tab.right > viewport.right) list.scrollLeft += tab.right - viewport.right;
      else if (tab.left < viewport.left) list.scrollLeft -= viewport.left - tab.left;
    });
  }
  createEffect(() => {
    if (props.selected) reveal();
  });
  onCleanup(() => cancelAnimationFrame(frame));
  return (
    <div
      ref={(node) => {
        root = node;
        props.ref?.(node);
      }}
      class="workspace-tab-item"
      data-closable={props.close ? '' : undefined}
      data-tab-value={props.value}
      data-selected={props.selected ? '' : undefined}
      onFocusIn={reveal}
      onAuxClick={(event) => {
        if (event.button === 1 && props.close) {
          event.preventDefault();
          props.close();
        }
      }}
    >
      <Tabs.Trigger
        class="workspace-tab"
        value={props.value}
        title={props.description ?? props.title}
        data-tab-value={props.value}
      >
        {props.icon}
        <span class="workspace-tab-label">{props.title}</span>
      </Tabs.Trigger>
      <Show when={props.close}>
        <IconButton
          variant="tab"
          aria-label={props.closeLabel ?? `关闭 ${props.title}`}
          tooltip={props.closeLabel ?? `关闭 ${props.title}`}
          onClick={props.close}
        >
          <Icon name="close" />
        </IconButton>
      </Show>
    </div>
  );
}
