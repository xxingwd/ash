import { Tabs } from '@kobalte/core/tabs';
import { Button } from '@kobalte/core/button';
import { Icon } from './icon';
import { createEffect, onCleanup } from 'solid-js';

export function ClosableTab(props: {
  value: string;
  title: string;
  description?: string;
  selected: boolean;
  close: () => void;
}) {
  let root!: HTMLDivElement,
    frame = 0;
  createEffect(() => {
    if (!props.selected) return;
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const list = root.parentElement;
      if (!list) return;
      const tab = root.getBoundingClientRect(),
        viewport = list.getBoundingClientRect();
      if (tab.right > viewport.right) list.scrollLeft += tab.right - viewport.right;
      else if (tab.left < viewport.left) list.scrollLeft -= viewport.left - tab.left;
    });
  });
  onCleanup(() => cancelAnimationFrame(frame));
  return (
    <div
      ref={root}
      class="closable-tab"
      data-tab-value={props.value}
      data-selected={props.selected ? '' : undefined}
      onAuxClick={(event) => {
        if (event.button === 1) {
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
        {props.title}
      </Tabs.Trigger>
      <Button
        class="tab-close"
        aria-label={`关闭 ${props.title}`}
        title={`关闭 ${props.title}`}
        onClick={props.close}
      >
        <Icon name="close" />
      </Button>
    </div>
  );
}
