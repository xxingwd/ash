import { createEffect, createMemo, createSignal, on, onCleanup, type Accessor } from 'solid-js';
import { createScrollMotion } from './scroll-motion';
import type { PaneJump, PaneReading } from './pane-state';
import { assignScroll, nearScrollTail, placedScroll, scrollEnd, tailFollowBlocked } from './reading';

const tailTolerance = 24;

type ScrollReading = Pick<PaneReading, 'scrollTop' | 'following' | 'anchor'>;

/** Reading intent belongs to the pane; viewport measurement and placement belong here. */
export function createConversationScroll(options: {
  reading: Accessor<ScrollReading | null>;
  host: () => HTMLElement;
  restoreAnchor: (target: PaneJump, offset: number) => boolean;
  onScrollAway: (host: HTMLElement) => void;
}) {
  const reading = createMemo(options.reading);
  const [atBottom, setAtBottom] = createSignal(true);
  let restoring = true;
  let dragging = false;
  let frame = 0;
  const bottomMotion = createScrollMotion();
  let measuredEnd = 0;
  const recordPosition = (host: HTMLElement, current: ScrollReading) => {
    current.scrollTop = host.scrollTop;
    measuredEnd = scrollEnd(host);
    const top = host.getBoundingClientRect().top;
    const node = [...host.querySelectorAll<HTMLElement>('.conversation-slot')].find(
      (node) => node.getBoundingClientRect().bottom > top,
    );
    const item =
      node &&
      [...node.querySelectorAll<HTMLElement>('[data-item]')].find((entry) => {
        const rect = entry.getBoundingClientRect();
        return (
          !!entry.getClientRects().length &&
          rect.bottom > top &&
          rect.top < host.getBoundingClientRect().bottom
        );
      });
    current.anchor = node
      ? {
          turnId: node.dataset.turnKey!,
          itemId: item?.dataset.item,
          offset: (item ?? node).getBoundingClientRect().top - top,
        }
      : undefined;
    setAtBottom(nearScrollTail(host, tailTolerance));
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
      if (bottomMotion.active()) return;
      if (restoring && !current.following) {
        if (!current.anchor) assignScroll(host, current.scrollTop);
        else if (!options.restoreAnchor(current.anchor, current.anchor.offset)) {
          assignScroll(host, current.scrollTop);
          if (current.anchor.itemId) return;
        }
      } else if (current.following && !tailFollowBlocked(dragging)) assignScroll(host, scrollEnd(host));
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
    const resized = scrollEnd(host) !== measuredEnd;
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
      current.following = true;
      restoring = false;
      window.getSelection()?.removeAllRanges();
      const host = options.host();
      bottomMotion.start({
        host,
        target: () => scrollEnd(host),
        place: (top) => {
          assignScroll(host, top);
          recordPosition(host, current);
        },
        canContinue: () => {
          if (reading() !== current || !host.clientHeight) return false;
          if (tailFollowBlocked(dragging)) {
            pause();
            return false;
          }
          return true;
        },
      });
    },
  };
}
