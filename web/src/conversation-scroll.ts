import { createEffect, createMemo, createSignal, on, onCleanup, type Accessor } from 'solid-js';
import { createScrollMotion } from './scroll-motion';
import type { PaneReading } from './pane-state';
import { assignScroll, placedScroll } from './reading';

type ScrollReading = Pick<PaneReading, 'scrollTop' | 'following' | 'jumpTo' | 'anchor'>;

/** Reading intent belongs to the pane; viewport measurement and placement belong here. */
export function createConversationScroll(options: {
  reading: Accessor<ScrollReading | null>;
  host: () => HTMLElement;
  mountMessage: (id: string) => HTMLElement | null;
  restoreAnchor: (id: string, offset: number) => boolean;
  onScrollAway: (host: HTMLElement) => void;
}) {
  const reading = createMemo(options.reading);
  const [atBottom, setAtBottom] = createSignal(true);
  let restoring = true;
  let dragging = false;
  let frame = 0;
  const bottomMotion = createScrollMotion();
  let measuredEnd = 0;
  const end = (host: HTMLElement) => Math.max(0, host.scrollHeight - host.clientHeight);
  const recordPosition = (host: HTMLElement, current: ScrollReading) => {
    current.scrollTop = host.scrollTop;
    measuredEnd = end(host);
    const top = host.getBoundingClientRect().top;
    const node = [...host.querySelectorAll<HTMLElement>('.conversation-slot')].find(
      (node) => node.getBoundingClientRect().bottom > top,
    );
    current.anchor = node
      ? { messageId: node.dataset.messageKey!, offset: node.getBoundingClientRect().top - top }
      : undefined;
    setAtBottom(end(host) - host.scrollTop <= 24);
  };
  const pause = () => {
    bottomMotion.cancel();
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
        bottomMotion.cancel();
        const target = options.mountMessage(current.jumpTo);
        if (!target) return;
        current.jumpTo = undefined;
        const bounds = target.getBoundingClientRect();
        const offset = bounds.top - host.getBoundingClientRect().top - host.clientTop;
        assignScroll(host, host.scrollTop + offset - (host.clientHeight - bounds.height) / 2);
      } else if (bottomMotion.active()) return;
      else if (restoring && !current.following) {
        if (!current.anchor || !options.restoreAnchor(current.anchor.messageId, current.anchor.offset))
          assignScroll(host, current.scrollTop);
      } else if (current.following && !dragging && !window.getSelection()?.toString())
        assignScroll(host, end(host));
      recordPosition(host, current);
      restoring = false;
    });
  };
  createEffect(
    on(reading, () => {
      bottomMotion.cancel();
      restoring = true;
      setAtBottom(true);
      schedule();
    }),
  );
  onCleanup(() => {
    cancelAnimationFrame(frame);
    bottomMotion.cancel();
  });
  const onScroll = () => {
    const host = options.host();
    const placed = placedScroll(host);
    const current = reading();
    if (restoring || !current || !host.clientHeight) return;
    const moved = host.scrollTop !== current.scrollTop;
    const resized = end(host) !== measuredEnd;
    recordPosition(host, current);
    // Layout can clamp a previous placement before the next size notification.
    // Only a scroll through stable geometry changes following; gestures can pause it directly.
    if (placed || !moved || resized) return;
    bottomMotion.cancel();
    current.following = atBottom() && !dragging;
    if (!current.following) options.onScrollAway(host);
  };
  return {
    atBottom,
    schedule,
    pause,
    interrupt() {
      if (bottomMotion.active()) pause();
    },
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
      bottomMotion.cancel();
      current.jumpTo = undefined;
      current.following = true;
      restoring = false;
      window.getSelection()?.removeAllRanges();
      const host = options.host();
      bottomMotion.start({
        host,
        target: () => end(host),
        place: (top) => {
          assignScroll(host, top);
          recordPosition(host, current);
        },
        canContinue: () => {
          if (reading() !== current || !host.clientHeight) return false;
          if (dragging || window.getSelection()?.toString()) {
            pause();
            return false;
          }
          return true;
        },
      });
    },
  };
}
