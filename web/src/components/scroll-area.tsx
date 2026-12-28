import { createSignal, onCleanup, onMount, splitProps, type JSX } from 'solid-js';
import { assignScroll, isPlacedScroll, settlePlacedScroll } from '../reading';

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
  let track!: HTMLSpanElement;
  const [metrics, setMetrics] = createSignal({ height: 0, top: 0, overflow: false });
  const [geometry, setGeometry] = createSignal({ width: 0, height: 0, top: 0, right: 0, gap: 0 });
  const [active, setActive] = createSignal(false);
  const [dragging, setDragging] = createSignal(false);
  let drag: { pointer: number; y: number; pendingY?: number } | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let frame = 0;
  let placementFrame = 0;
  let lastContentHeight = 0;
  const measure = () => {
    const height = viewport.clientHeight;
    const style = getComputedStyle(viewport);
    const left = parseFloat(style.paddingLeft) || 0;
    const right = parseFloat(style.paddingRight) || 0;
    const width = viewport.clientWidth - left - right;
    const contentHeight = viewport.scrollHeight;
    // A display: contents wrapper has no box for ResizeObserver to measure when text grows.
    const resized =
      height !== geometry().height || width !== geometry().width || contentHeight !== lastContentHeight;
    lastContentHeight = contentHeight;
    setGeometry({
      width,
      height,
      top: parseFloat(style.paddingTop) || 0,
      right,
      gap: style.display === 'flex' && style.flexDirection === 'column' ? parseFloat(style.rowGap) || 0 : 0,
    });
    if (resized) local.onSizeChange?.();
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
  const scroll = (event: Event) => {
    if (event.target !== viewport) return;
    if (local.position) local.position.top = viewport.scrollTop;
    schedule();
    cancelAnimationFrame(placementFrame);
    placementFrame = settlePlacedScroll(viewport);
    if (isPlacedScroll(viewport)) {
      clearTimeout(timer);
      setActive(false);
      return;
    }
    setActive(true);
    clearTimeout(timer);
    timer = setTimeout(() => setActive(false), 900);
  };
  const wheel = (event: WheelEvent) => {
    if (event.ctrlKey || event.shiftKey) return;
    const top = viewport.scrollTop;
    const end = viewport.scrollHeight - viewport.clientHeight;
    // Keep reading intent local while this viewport can scroll. At its boundary,
    // let the browser chain to the next scrollport without canceling native input.
    if ((event.deltaY < 0 && top > 0) || (event.deltaY > 0 && top < end - 1)) event.stopPropagation();
  };
  onMount(() => {
    if (local.position) assignScroll(viewport, local.position.top);
    const resize = new ResizeObserver(schedule);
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
    viewport.addEventListener('scroll', scroll, { passive: true, capture: true });
    viewport.addEventListener('wheel', wheel, { passive: true });
    onCleanup(() => {
      resize.disconnect();
      mutations.disconnect();
      viewport.removeEventListener('scroll', scroll, true);
      viewport.removeEventListener('wheel', wheel);
      clearTimeout(timer);
      cancelAnimationFrame(frame);
      cancelAnimationFrame(placementFrame);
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
        {/* Being inside the scrollport lets wheel input on the thumb stay native.
            The zero-height sticky anchor leaves the content width and height unchanged. */}
        <span
          class="scroll-overlay"
          style={{
            width: `${geometry().width}px`,
            'margin-bottom': geometry().gap ? `${-geometry().gap}px` : undefined,
          }}
        >
          <span
            class="scroll-track"
            style={{
              top: `${-geometry().top}px`,
              right: `${-geometry().right}px`,
              height: `${geometry().height}px`,
            }}
            ref={track}
            hidden={!metrics().overflow}
            aria-hidden="true"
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
            <span
              class="scroll-thumb"
              style={{ height: `${metrics().height}px`, transform: `translateY(${metrics().top}px)` }}
            />
          </span>
        </span>
        {local.children}
      </div>
    </div>
  );
}
