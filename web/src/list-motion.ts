import { motionOptions } from './motion';

/** Keyed list feedback: animate retained nodes, never ghost copies or delayed removals. */
export function createListMotion<Key>(host: () => HTMLElement | undefined, key: (node: HTMLElement) => Key) {
  let previous: { scope: unknown; ids: readonly Key[] } | undefined;
  let revision = 0;
  let disposed = false;
  const animations = new Set<Animation>();
  const entrances = new Set<Animation>();
  const pressed = new Set<Animation>();
  let releaseFrame = 0;
  const releasePointer = () => {
    if (!pressed.size) return;
    cancelAnimationFrame(releaseFrame);
    // Resume after the pointerup/click pair, not while native hit testing is still in progress.
    releaseFrame = requestAnimationFrame(() => {
      releaseFrame = 0;
      for (const animation of pressed)
        if (animations.has(animation) && animation.playState === 'paused') animation.play();
      pressed.clear();
    });
  };
  window.addEventListener('pointerup', releasePointer);
  window.addEventListener('pointercancel', releasePointer);
  const preference = window.matchMedia('(prefers-reduced-motion: reduce)');
  const stop = (keepEntrances: boolean) => {
    // Sequential file reads can append several rows before the prior entrance ends.
    // Keep both their active fades and already queued pure-addition microtasks.
    if (!keepEntrances) revision++;
    for (const animation of animations) {
      if (keepEntrances && (entrances.has(animation) || pressed.has(animation))) continue;
      animation.cancel();
      animations.delete(animation);
      entrances.delete(animation);
      pressed.delete(animation);
    }
  };
  const cancel = () => stop(false);
  preference.addEventListener('change', cancel);
  window.addEventListener('resize', cancel);
  window.addEventListener('blur', cancel);
  const selected = (list: HTMLElement) => {
    const selection = window.getSelection();
    return !!(
      selection?.rangeCount &&
      !selection.isCollapsed &&
      selection.getRangeAt(0).intersectsNode(list)
    );
  };
  const select = () => {
    const list = host();
    if (animations.size && list && selected(list)) cancel();
  };
  document.addEventListener('selectionchange', select);
  const rows = (list: HTMLElement) => Array.from(list.children) as HTMLElement[];
  const run = (row: HTMLElement, frames: Keyframe[], options: KeyframeAnimationOptions, entrance = false) => {
    const animation = row.animate(frames, options);
    animations.add(animation);
    if (entrance) entrances.add(animation);
    const release = () => {
      animations.delete(animation);
      entrances.delete(animation);
      pressed.delete(animation);
    };
    void animation.finished.then(release, release);
  };
  const onPointerDown = (event: PointerEvent | TouchEvent) => {
    if (!(event.target instanceof Element) || !event.target.closest('button, a, input, textarea, select')) {
      cancel();
      return;
    }
    // Freeze moving hit regions until release; neither cancellation nor a continuing
    // FLIP may move a pressed button away between pointerdown and click.
    cancelAnimationFrame(releaseFrame);
    for (const animation of animations) {
      if (entrances.has(animation) || animation.playState !== 'running') continue;
      animation.pause();
      pressed.add(animation);
    }
  };
  return {
    /** Capture old nodes before keyed reconciliation; play against the new layout in a microtask. */
    beforeUpdate(scope: unknown, ids: readonly Key[]) {
      const before = previous;
      previous = { scope, ids };
      if (
        before &&
        before.scope === scope &&
        before.ids.length === ids.length &&
        before.ids.every((id, index) => id === ids[index])
      )
        return;
      const list = host();
      const positions = new Map(
        list?.isConnected
          ? rows(list).map((row) => {
              const rect = row.getBoundingClientRect();
              // Include host movement (e.g. a bottom-anchored composer shrinking), but
              // exclude the list's own reveal scrolling from the apparent displacement.
              return [key(row), { x: rect.left + list.scrollLeft, y: rect.top + list.scrollTop }] as const;
            })
          : [],
      );
      // Capture the current visual positions before cancelling a rapid second change.
      const removed = before?.ids.some((id) => !ids.includes(id)) ?? false;
      const sameScope = !!scope && !!before && scope === before.scope;
      const hasSelection = !!list && selected(list);
      stop(sameScope && !removed && !hasSelection);
      if (!sameScope || !before || hasSelection) return;
      const current = revision;
      queueMicrotask(() => {
        const list = host();
        if (
          disposed ||
          revision !== current ||
          !list?.isConnected ||
          !list.getClientRects().length ||
          selected(list)
        )
          return;
        const options = motionOptions(list);
        if (!(options.duration > 0)) return;
        for (const row of rows(list)) {
          const id = key(row);
          if (!ids.includes(id)) continue;
          if (!before.ids.includes(id)) {
            run(row, [{ opacity: 0 }, { opacity: 1 }], options, true);
          } else if (removed) {
            const from = positions.get(id);
            const rect = row.getBoundingClientRect();
            const x = from ? from.x - (rect.left + list.scrollLeft) : 0;
            const y = from ? from.y - (rect.top + list.scrollTop) : 0;
            if (Math.abs(x) > 1 || Math.abs(y) > 1)
              run(row, [{ transform: `translate(${x}px, ${y}px)` }, { transform: 'none' }], options);
          }
        }
      });
    },
    cancel,
    /** Bind a real host; the caller owns its lifetime and any extra keyboard/resize policy. */
    bind(this: void, list: HTMLElement) {
      list.addEventListener('pointerdown', onPointerDown);
      list.addEventListener('touchstart', onPointerDown, { passive: true });
      list.addEventListener('wheel', cancel, { passive: true });
      return () => {
        list.removeEventListener('pointerdown', onPointerDown);
        list.removeEventListener('touchstart', onPointerDown);
        list.removeEventListener('wheel', cancel);
      };
    },
    dispose() {
      disposed = true;
      cancel();
      cancelAnimationFrame(releaseFrame);
      window.removeEventListener('pointerup', releasePointer);
      window.removeEventListener('pointercancel', releasePointer);
      preference.removeEventListener('change', cancel);
      window.removeEventListener('resize', cancel);
      window.removeEventListener('blur', cancel);
      document.removeEventListener('selectionchange', select);
    },
  };
}
