import { batch, createMemo, createSignal, For, onCleanup, onMount, Show, type JSX } from 'solid-js';
import { usePane } from '../session-context';
import { historyPageSize, type PaneJump } from '../pane-state';
import { assignScroll } from '../reading';

export type MessageListControls = {
  restore: (target: PaneJump, offset: number) => boolean;
  hold: (anchor?: HTMLElement) => (restore: boolean) => void;
};

type Slot = {
  element: HTMLDivElement;
  near: (visible: boolean) => void;
  measure: (size: { layout: string; height: number }) => void;
};

/** Keep measured shells in flow; only nearby message bodies stay mounted. */
export function MessageList(props: {
  ids: readonly string[];
  render: (id: string) => JSX.Element;
  ref: (controls: MessageListControls) => void;
}) {
  const pane = usePane();
  let list!: HTMLDivElement;
  let visibility: IntersectionObserver | undefined;
  let frame = 0;
  const measurements = new Map<Element, ResizeObserverEntry>();
  const slots = new Map<string, Slot>();
  const [layout, setLayout] = createSignal('');
  const [retained, setRetained] = createSignal<Set<string>>(new Set());
  const [held, setHeld] = createSignal<Set<string>>(new Set());
  let anchor: { node: HTMLElement; top: number; scrollTop: number } | undefined;
  let anchorShift = 0;
  const updateVisibility = (elements: readonly HTMLElement[]) => {
    const host = pane.refs.host!;
    const bounds = host.getBoundingClientRect();
    const overscan = Math.max(600, host.clientHeight);
    // Read every rectangle before mounting or unmounting any body.
    const updates = elements.map((element) => {
      const rect = element.getBoundingClientRect();
      return {
        slot: slots.get(element.dataset.turnKey!),
        near: rect.bottom >= bounds.top - overscan && rect.top <= bounds.bottom + overscan,
      };
    });
    batch(() => {
      for (const { slot, near } of updates) slot?.near(near);
    });
  };
  const captureAnchor = () => {
    const host = pane.refs.host!;
    if (pane.reading().following || (anchor?.node.isConnected && anchor.scrollTop === host.scrollTop)) return;
    const top = host.getBoundingClientRect().top;
    const node = [...list.children].find((node) => node.getBoundingClientRect().bottom > top);
    if (node instanceof HTMLElement)
      anchor = { node, top: node.getBoundingClientRect().top, scrollTop: host.scrollTop };
  };
  const restoreAnchor = () => {
    const host = pane.refs.host!;
    if (!anchor?.node.isConnected || pane.reading().following || anchor.scrollTop !== host.scrollTop) return;
    const delta = anchor.node.getBoundingClientRect().top - anchor.top;
    if (Math.abs(delta) > 0.5) {
      const before = host.scrollTop;
      assignScroll(host, host.scrollTop + delta);
      anchorShift += host.scrollTop - before;
      anchor.scrollTop = host.scrollTop;
    }
  };
  const schedule = () => {
    if (!frame)
      frame = requestAnimationFrame(() => {
        frame = 0;
        if (measurements.size) {
          const entries = [...measurements.values()];
          measurements.clear();
          measureMessages(entries);
        }
        restoreAnchor();
      });
  };
  props.ref({
    restore: (target, offset) => {
      const slot = slots.get(target.turnId);
      if (!slot) return false;
      slot.near(true);
      const item =
        target.itemId &&
        [...slot.element.querySelectorAll<HTMLElement>('[data-item]')].find(
          (node) => node.dataset.item === target.itemId,
        );
      if (target.itemId && (!item || !item.getClientRects().length)) return false;
      const node = item || slot.element;
      const host = pane.refs.host!;
      const top = host.getBoundingClientRect().top + offset;
      assignScroll(host, host.scrollTop + node.getBoundingClientRect().top - top);
      // Keep this same node while its natural height settles, even if it is briefly above the viewport.
      anchor = { node, top, scrollTop: host.scrollTop };
      return true;
    },
    hold: (node) => {
      const saved = node
        ? { node, top: node.getBoundingClientRect().top, scrollTop: pane.refs.host!.scrollTop, anchorShift }
        : undefined;
      setHeld(new Set([...slots].filter(([, slot]) => slot.element.firstElementChild).map(([id]) => id)));
      return (restore) => {
        if (!list.isConnected) return;
        if (restore && saved?.node.isConnected) {
          const scrollTop = pane.refs.host!.scrollTop;
          // Preserve reader movement, excluding corrections already applied by the virtual list.
          const moved = scrollTop - saved.scrollTop - (anchorShift - saved.anchorShift);
          anchor = { node: saved.node, top: saved.top - moved, scrollTop };
          restoreAnchor();
        }
        updateVisibility([...held()].flatMap((id) => slots.get(id)?.element ?? []));
        setHeld(new Set<string>());
      };
    },
  });
  const observeVisibility = () => {
    const host = pane.refs.host!;
    captureAnchor();
    visibility?.disconnect();
    visibility = new IntersectionObserver(
      (entries) => {
        captureAnchor();
        updateVisibility(entries.map((entry) => entry.target as HTMLElement));
        schedule();
      },
      { root: host, rootMargin: `${Math.max(600, host.clientHeight)}px 0px` },
    );
    for (const slot of slots.values()) visibility.observe(slot.element);
  };
  const measureMessages = (entries: readonly ResizeObserverEntry[]) => {
    if (entries.some((entry) => entry.target === pane.refs.host)) observeVisibility();
    if (!list.clientWidth) return;
    const key = `${list.clientWidth}:${getComputedStyle(list).font}`;
    captureAnchor();
    batch(() => {
      setLayout(key);
      for (const entry of entries) {
        const id = (entry.target.parentElement as HTMLElement | null)?.dataset.turnKey;
        const box = entry.borderBoxSize[0];
        if (id && entry.target.isConnected && box?.blockSize > 0)
          slots.get(id)?.measure({ layout: key, height: box.blockSize });
      }
    });
  };
  const resize = new ResizeObserver((entries) => {
    // Apply size changes in the next frame, outside ResizeObserver's delivery loop.
    for (const entry of entries) measurements.set(entry.target, entry);
    schedule();
  });
  onMount(() => {
    const host = pane.refs.host!;
    resize.observe(host);
    const retainInteraction = () => {
      const ids = new Set<string>();
      const active = document.activeElement?.closest<HTMLElement>('.conversation-slot');
      if (active && list.contains(active)) ids.add(active.dataset.turnKey!);
      const selection = window.getSelection();
      if (selection?.rangeCount && !selection.isCollapsed) {
        const range = selection.getRangeAt(0);
        for (const slot of list.children)
          if (range.intersectsNode(slot)) ids.add((slot as HTMLElement).dataset.turnKey!);
      }
      setRetained(ids);
    };
    const releaseAnchor = () => {
      anchor = undefined;
    };
    const gestures = ['wheel', 'touchstart', 'pointerdown', 'keydown'] as const;
    for (const event of gestures)
      host.addEventListener(event, releaseAnchor, { capture: true, passive: true });
    document.addEventListener('selectionchange', retainInteraction);
    host.addEventListener('focusin', retainInteraction);
    host.addEventListener('focusout', retainInteraction);
    onCleanup(() => {
      resize.disconnect();
      visibility?.disconnect();
      cancelAnimationFrame(frame);
      measurements.clear();
      for (const event of gestures) host.removeEventListener(event, releaseAnchor, true);
      document.removeEventListener('selectionchange', retainInteraction);
      host.removeEventListener('focusin', retainInteraction);
      host.removeEventListener('focusout', retainInteraction);
    });
  });
  function MessageSlot(row: { id: string }) {
    let element!: HTMLDivElement;
    const [near, setNear] = createSignal(true);
    const [size, setSize] = createSignal<{ layout: string; height: number }>();
    const mounted = createMemo(
      () =>
        !size() ||
        size()!.layout !== layout() ||
        near() ||
        retained().has(row.id) ||
        held().has(row.id) ||
        props.ids.length <= historyPageSize,
    );
    onMount(() => {
      slots.set(row.id, { element, near: setNear, measure: setSize });
      visibility?.observe(element);
    });
    onCleanup(() => {
      slots.delete(row.id);
      visibility?.unobserve(element);
    });
    return (
      <div
        class="conversation-slot"
        data-turn-key={row.id}
        ref={element}
        style={{ 'min-height': size() ? `${size()!.height}px` : undefined }}
      >
        <Show when={mounted()}>
          <div
            class="conversation-content"
            ref={(node) => {
              onMount(() => resize.observe(node));
              onCleanup(() => resize.unobserve(node));
            }}
          >
            {props.render(row.id)}
          </div>
        </Show>
      </div>
    );
  }

  return (
    <div
      class="conversation-list"
      ref={list}
      data-message-count={props.ids.length}
      data-first-message={props.ids[0]}
    >
      <For each={props.ids}>{(id) => <MessageSlot id={id} />}</For>
    </div>
  );
}
