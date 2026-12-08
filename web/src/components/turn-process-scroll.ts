import { createEffect, createSignal, onCleanup, type Accessor } from 'solid-js';
import type { PaneReading } from '../pane-state';
import {
  assignScroll,
  bindTailPause,
  nearScrollTail,
  placedScroll,
  scrollEnd,
  tailFollowBlocked,
} from '../reading';

const tailTolerance = 2;

/** The Turn owns vertical reading intent; groups only render and page against this viewport. */
export function createTurnProcessScroll(options: {
  id: string;
  reading: Accessor<PaneReading>;
  active: Accessor<boolean>;
  open: Accessor<boolean>;
}) {
  const [viewport, setViewport] = createSignal<HTMLDivElement>();
  const [anchor, setAnchor] = createSignal<string>();
  const saved = () => options.reading().processes.get(options.id);
  let following = true;
  let dragging = false;
  let frame = 0;
  let restoring = false;
  let position = 0;
  const remember = (host: HTMLDivElement, trigger?: HTMLElement) => {
    position = host.scrollTop;
    const bounds = host.getBoundingClientRect();
    const node =
      trigger ??
      (following
        ? undefined
        : [...host.querySelectorAll<HTMLElement>('[data-item], [data-process-group] > button')].find(
            (item) => {
              const rect = item.getBoundingClientRect();
              return item.getClientRects().length && rect.bottom > bounds.top && rect.top < bounds.bottom;
            },
          ));
    const itemId = node && (node.dataset.item ?? node.parentElement?.dataset.processGroup);
    options.reading().processes.set(options.id, {
      top: position,
      following,
      anchor: itemId && node ? { itemId, offset: node.getBoundingClientRect().top - bounds.top } : undefined,
    });
    setAnchor(itemId);
  };
  const schedule = () => {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      const host = viewport();
      if (!host?.clientHeight || !options.active() || !options.open()) return;
      const state = saved();
      if (!tailFollowBlocked(dragging)) {
        if (following) assignScroll(host, scrollEnd(host));
        else if (state?.anchor) {
          const { itemId, offset } = state.anchor;
          const key = CSS.escape(itemId);
          const node = host.querySelector<HTMLElement>(
            `[data-item="${key}"], [data-process-group="${key}"] > button`,
          );
          if (node?.getClientRects().length)
            assignScroll(
              host,
              host.scrollTop + node.getBoundingClientRect().top - host.getBoundingClientRect().top - offset,
            );
          else if (restoring) assignScroll(host, state.top);
        } else if (restoring && state) assignScroll(host, state.top);
      }
      restoring = false;
      remember(host);
    });
  };
  const pause = () => {
    const host = viewport();
    if (!host?.clientHeight || !following) return;
    following = false;
    remember(host);
  };
  createEffect(() => {
    const host = viewport();
    if (host) onCleanup(bindTailPause(host, pause));
  });
  createEffect(() => {
    if (!options.active() || !options.open()) return;
    const state = saved();
    following = state?.following ?? true;
    setAnchor(state?.anchor?.itemId);
    restoring = true;
    schedule();
  });
  onCleanup(() => cancelAnimationFrame(frame));
  return {
    viewport,
    setViewport,
    schedule,
    pause,
    pinGroup: (trigger: HTMLElement) => {
      const host = viewport();
      if (!host?.clientHeight) return;
      following = false;
      remember(host, trigger);
    },
    anchor,
    readingAway: () => {
      const host = viewport();
      return dragging || !!(host && !following && !nearScrollTail(host, tailTolerance));
    },
    onDragChange: (value: boolean) => {
      dragging = value;
      if (value) pause();
      else {
        const host = viewport();
        if (!host) return;
        following = nearScrollTail(host, tailTolerance);
        remember(host);
        schedule();
      }
    },
    onScroll: () => {
      const host = viewport();
      if (!host || !options.open() || restoring) return;
      const placed = placedScroll(host);
      if (host.scrollTop === position) return;
      // Only a shrink below the previous offset can clamp it. Growth can race a
      // real scroll; record that new reading position instead of restoring the old one.
      const end = scrollEnd(host);
      if (!placed && !dragging && position > end && end - host.scrollTop <= 1) return;
      if (!placed) following = !dragging && nearScrollTail(host, tailTolerance);
      remember(host);
      schedule();
    },
  };
}
