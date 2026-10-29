import { createEffect, createMemo, createSignal, on, onCleanup, type Accessor } from 'solid-js';
import type { PaneReading } from './pane-state';
import { assignScroll, placedScroll } from './reading';

type ScrollReading = Pick<PaneReading, 'scrollTop' | 'following' | 'jumpTo'>;

/** Reading intent belongs to the pane; viewport measurement and placement belong here. */
export function createConversationScroll(options: {
  reading: Accessor<ScrollReading | null>;
  host: () => HTMLElement;
  mountMessage: (id: string) => HTMLElement | null;
  onScrollAway: (host: HTMLElement) => void;
}) {
  const reading = createMemo(options.reading);
  const [atBottom, setAtBottom] = createSignal(true);
  let restoring = true;
  let dragging = false;
  let frame = 0;
  const end = (host: HTMLElement) => Math.max(0, host.scrollHeight - host.clientHeight);
  const recordPosition = (host: HTMLElement, current: ScrollReading) => {
    current.scrollTop = host.scrollTop;
    setAtBottom(end(host) - host.scrollTop <= 24);
  };
  const pause = () => {
    const current = reading();
    if (current) current.following = false;
  };
  const schedule = () => {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      // Read the latest target here, never a session captured by an older update.
      const current = reading();
      const host = options.host();
      // A hidden viewport has no layout. Keep restoration pending until it is visible.
      if (!current || !host.clientHeight) return;
      if (current.jumpTo) {
        const target = options.mountMessage(current.jumpTo);
        if (!target) return;
        current.jumpTo = undefined;
        const bounds = target.getBoundingClientRect();
        const offset = bounds.top - host.getBoundingClientRect().top - host.clientTop;
        assignScroll(host, host.scrollTop + offset - (host.clientHeight - bounds.height) / 2);
      } else if (restoring && !current.following) assignScroll(host, current.scrollTop);
      else if (current.following && !dragging && !window.getSelection()?.toString())
        assignScroll(host, end(host));
      recordPosition(host, current);
      restoring = false;
    });
  };
  createEffect(
    on(reading, () => {
      restoring = true;
      setAtBottom(true);
      schedule();
    }),
  );
  onCleanup(() => cancelAnimationFrame(frame));
  const onScroll = () => {
    const host = options.host();
    const placed = placedScroll(host);
    const current = reading();
    if (restoring || !current || !host.clientHeight) return;
    recordPosition(host, current);
    // Anchor restoration and automatic following must not change the reader's intent.
    if (placed) return;
    current.following = atBottom() && !dragging;
    if (!current.following) options.onScrollAway(host);
  };
  return {
    atBottom,
    schedule,
    pause,
    onScroll,
    dragging: () => dragging,
    onDragChange(active: boolean) {
      dragging = active;
      if (active) pause();
      else onScroll();
    },
    toBottom() {
      const current = reading();
      if (!current) return;
      current.jumpTo = undefined;
      current.following = true;
      window.getSelection()?.removeAllRanges();
      const host = options.host();
      assignScroll(host, end(host));
      recordPosition(host, current);
    },
  };
}
