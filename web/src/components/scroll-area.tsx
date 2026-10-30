import { createSignal, onCleanup, onMount, splitProps, type JSX } from 'solid-js';

/** A native scrollport with a draggable vertical thumb that takes no layout space. */
export function ScrollArea(
  props: JSX.HTMLAttributes<HTMLDivElement> & {
    onScrollDragChange?: (dragging: boolean) => void;
    onSizeChange?: () => void;
    position?: { top: number };
  },
) {
  const [local, attributes] = splitProps(props, [
    'children',
    'class',
    'ref',
    'onScrollDragChange',
    'onSizeChange',
    'position',
  ]);
  let viewport!: HTMLDivElement;
  let track!: HTMLDivElement;
  const [metrics, setMetrics] = createSignal({ height: 0, top: 0, overflow: false });
  const [active, setActive] = createSignal(false);
  const [dragging, setDragging] = createSignal(false);
  let drag: { pointer: number; y: number; pendingY?: number } | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let frame = 0;
  const measure = () => {
    const height = viewport.clientHeight;
    const contentHeight = viewport.scrollHeight;
    const range = contentHeight - height;
    const thumb = Math.min(height, Math.max(28, (height * height) / Math.max(contentHeight, 1)));
    const travel = height - thumb;
    if (drag?.pendingY !== undefined) {
      // Continue from the current position if content or its reading anchor changed.
      const y = drag.pendingY;
      drag.pendingY = undefined;
      if (travel > 0 && range > 0) {
        const requested = viewport.scrollTop + ((y - drag.y) / travel) * range;
        const top = Math.max(0, Math.min(range, requested));
        viewport.scrollTop = top;
        // Keep overshoot until the pointer returns to the track, as a native thumb does.
        drag.y = y - ((requested - top) / range) * travel;
      } else drag.y = y;
    }
    const progress = range > 0 ? viewport.scrollTop / range : 0;
    setMetrics({ height: thumb, top: progress * (height - thumb), overflow: range > 1 });
  };
  const schedule = () => {
    if (!frame)
      frame = requestAnimationFrame(() => {
        frame = 0;
        measure();
      });
  };
  const finishDrag = () => {
    if (!drag) return;
    measure();
    drag = undefined;
    setDragging(false);
    local.onScrollDragChange?.(false);
  };
  const scroll = () => {
    if (local.position) local.position.top = viewport.scrollTop;
    schedule();
    setActive(true);
    clearTimeout(timer);
    timer = setTimeout(() => setActive(false), 900);
  };
  onMount(() => {
    if (local.position) viewport.scrollTop = local.position.top;
    const resize = new ResizeObserver(() => {
      schedule();
      local.onSizeChange?.();
    });
    // Observe content sizes too: fonts and async previews can change without DOM mutations.
    const observeContent = () => {
      resize.disconnect();
      resize.observe(viewport);
      for (const child of viewport.children) resize.observe(child);
      schedule();
    };
    const mutations = new MutationObserver((records) => {
      if (records.some((record) => record.type === 'childList' && record.target === viewport))
        observeContent();
      else schedule();
    });
    mutations.observe(viewport, { childList: true, subtree: true, characterData: true });
    observeContent();
    viewport.addEventListener('scroll', scroll, { passive: true });
    // The overlay is a sibling of the native scrollport, so its wheel events
    // cannot scroll the viewport through the browser's default action.
    const wheel = (event: WheelEvent) => {
      if (event.ctrlKey || !event.deltaY) return;
      const unit =
        event.deltaMode === 1
          ? parseFloat(getComputedStyle(viewport).lineHeight) || 16
          : event.deltaMode === 2
            ? viewport.clientHeight
            : 1;
      const before = viewport.scrollTop;
      viewport.scrollTop += event.deltaY * unit;
      if (viewport.scrollTop !== before) event.preventDefault();
    };
    track.addEventListener('wheel', wheel, { passive: false });
    onCleanup(() => {
      resize.disconnect();
      mutations.disconnect();
      viewport.removeEventListener('scroll', scroll);
      track.removeEventListener('wheel', wheel);
      clearTimeout(timer);
      cancelAnimationFrame(frame);
    });
  });
  return (
    <div class="scroll-area" classList={{ 'scroll-active': active(), 'scroll-dragging': dragging() }}>
      <div
        {...attributes}
        class={`scroll-viewport ${local.class ?? ''}`}
        ref={(element) => {
          viewport = element;
          if (typeof local.ref === 'function') local.ref(element);
        }}
      >
        {local.children}
      </div>
      <div
        class="scroll-track"
        ref={track}
        hidden={!metrics().overflow}
        aria-hidden="true"
        onWheel={(event) => {
          // The overlay is a sibling of the native scrollport, so forward its wheel input.
          const before = viewport.scrollTop;
          const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? viewport.clientHeight : 1;
          viewport.scrollTop += event.deltaY * unit;
          if (viewport.scrollTop !== before) event.preventDefault();
        }}
        onPointerDown={(event) => {
          if (event.button !== 0 || drag) return;
          event.preventDefault();
          measure();
          local.onScrollDragChange?.(true);
          const travel = viewport.clientHeight - metrics().height;
          if (event.target === track && travel > 0) {
            const y = event.clientY - track.getBoundingClientRect().top - metrics().height / 2;
            viewport.scrollTop = (y / travel) * (viewport.scrollHeight - viewport.clientHeight);
            measure();
          }
          drag = { pointer: event.pointerId, y: event.clientY };
          setDragging(true);
          track.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          if (!drag || drag.pointer !== event.pointerId) return;
          drag.pendingY = event.clientY;
          schedule();
        }}
        onLostPointerCapture={finishDrag}
        onPointerCancel={finishDrag}
        onPointerUp={(event) => {
          if (drag?.pointer !== event.pointerId) return;
          finishDrag();
          if (track.hasPointerCapture(event.pointerId)) track.releasePointerCapture(event.pointerId);
        }}
      >
        <div
          class="scroll-thumb"
          style={{ height: `${metrics().height}px`, transform: `translateY(${metrics().top}px)` }}
        />
      </div>
    </div>
  );
}
