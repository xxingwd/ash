import { createEffect, createMemo, createSignal, on, onCleanup, type Accessor } from 'solid-js';
import { createScrollMotion } from './scroll-motion';
import type { PaneJump, PaneReading } from './pane-state';
import { assignScroll, placedScroll, scrollEnd, tailFollowBlocked } from './reading';

const tailTolerance = 24;

type ScrollReading = Pick<PaneReading, 'scrollTop' | 'following' | 'anchor'>;

/** Reading intent belongs to the pane; viewport measurement and placement belong here. */
export function createConversationScroll(options: {
  reading: Accessor<ScrollReading | null>;
  host: () => HTMLElement;
  tail: () => HTMLElement;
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
  let pinnedTop: number | undefined;
  let spacerSize = 0;
  // The marker stays at the end of the real history, independent of the spacer and overflow.
  const contentEnd = (host: HTMLElement) => {
    const offset = options.tail().getBoundingClientRect().top - host.getBoundingClientRect().top;
    const padding = parseFloat(getComputedStyle(host).paddingBottom);
    return Math.round(offset + host.scrollTop - host.clientTop + padding - host.clientHeight);
  };
  const setSpacer = (size: number) => {
    if (size === spacerSize) return;
    spacerSize = size;
    options.host().style.setProperty('--conversation-tail-space', size ? `${size}px` : '');
  };
  const fitSpacer = (host: HTMLElement, top: number) => {
    if (!spacerSize && top <= scrollEnd(host)) return;
    setSpacer(top > 0 ? Math.max(0, Math.ceil(top - contentEnd(host))) : 0);
  };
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
    // The padded end still counts as the bottom for the return button.
    setAtBottom(measuredEnd - host.scrollTop <= tailTolerance);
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
      pinnedTop = undefined;
      setSpacer(0);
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
    // Layout can clamp a previous placement before the next size notification.
    // Only a scroll through stable geometry changes following or releases the pin.
    if (!placed && moved && !resized) {
      pinnedTop = undefined;
      if (spacerSize) fitSpacer(host, host.scrollTop);
      bottomMotion.cancel();
    }
    recordPosition(host, current);
    if (placed || !moved || resized) return;
    current.following = !spacerSize && atBottom() && !dragging;
    options.onScrollAway(host);
  };
  const toBottom = () => {
    const current = reading();
    if (!current) return;
    bottomMotion.cancel();
    pinnedTop = undefined;
    current.following = true;
    restoring = false;
    window.getSelection()?.removeAllRanges();
    const host = options.host();
    bottomMotion.start({
      host,
      target: () => (spacerSize ? Math.max(0, contentEnd(host)) : scrollEnd(host)),
      place: (top) => {
        assignScroll(host, top);
        if (spacerSize) fitSpacer(host, host.scrollTop);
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
  };
  return {
    atBottom,
    schedule,
    pause,
    beforeDisclosure() {
      pause();
      pinnedTop = options.host().scrollTop;
    },
    onSizeChange() {
      // The virtual list may apply a measured shrink a frame after the disclosure changed.
      const host = options.host();
      if (host.clientHeight && !bottomMotion.active() && (pinnedTop !== undefined || spacerSize)) {
        const top = pinnedTop ?? host.scrollTop;
        fitSpacer(host, top);
        if (spacerSize) assignScroll(host, top);
      }
      schedule();
    },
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
    toBottom,
  };
}
