import { createEffect, on, onCleanup } from 'solid-js';

/** Refit a uniform virtual list without changing its reading position. */
export function resizeVirtualRows(
  rowHeight: () => number,
  viewport: () => HTMLElement | null | undefined,
  virtual: { measure(): void; scrollToOffset(offset: number): void },
) {
  createEffect(
    on(rowHeight, (height, previous) => {
      const list = viewport();
      const top = list?.scrollTop ?? 0;
      const atEnd = list && top > 0 && list.scrollHeight - list.clientHeight - top <= 1;
      const active = document.activeElement;
      const focused = active instanceof HTMLElement && list?.contains(active) ? active : undefined;
      virtual.measure();
      if (!list || !previous || height === previous) return;
      let frame = 0;
      onCleanup(() => cancelAnimationFrame(frame));
      // Wait for the new virtual content height before clamping the target offset.
      queueMicrotask(() => {
        if (!list.isConnected || viewport() !== list || rowHeight() !== height) return;
        if (top > 0)
          virtual.scrollToOffset(atEnd ? list.scrollHeight - list.clientHeight : (top / previous) * height);
        // The scroll event can move a retained row again; restore focus after that render.
        if (focused)
          frame = requestAnimationFrame(() => {
            if (list.contains(focused) && document.activeElement === document.body)
              focused.focus({ preventScroll: true });
          });
      });
    }),
  );
}
