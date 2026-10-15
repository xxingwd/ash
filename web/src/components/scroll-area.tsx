import { createSignal, onCleanup, onMount, splitProps, type JSX } from 'solid-js';

/** A native scrollport with a draggable vertical thumb that takes no layout space. */
export function ScrollArea(props: JSX.HTMLAttributes<HTMLDivElement>) {
  const [local, attributes] = splitProps(props, ['children', 'class', 'ref']);
  let viewport!: HTMLDivElement;
  let track!: HTMLDivElement;
  const [metrics, setMetrics] = createSignal({ height: 0, top: 0, overflow: false });
  const [active, setActive] = createSignal(false);
  const [dragging, setDragging] = createSignal(false);
  let drag: { pointer: number; y: number; top: number } | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let frame = 0;
  const measure = () => {
    frame = 0;
    const height = viewport.clientHeight;
    const range = viewport.scrollHeight - height;
    const thumb = Math.min(height, Math.max(28, (height * height) / Math.max(viewport.scrollHeight, 1)));
    const progress = range > 0 ? viewport.scrollTop / range : 0;
    setMetrics({ height: thumb, top: progress * (height - thumb), overflow: range > 1 });
  };
  const schedule = () => {
    if (!frame) frame = requestAnimationFrame(measure);
  };
  const scroll = () => {
    schedule();
    setActive(true);
    clearTimeout(timer);
    timer = setTimeout(() => setActive(false), 900);
  };
  onMount(() => {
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
    viewport.addEventListener('scroll', scroll, { passive: true });
    onCleanup(() => {
      resize.disconnect();
      mutations.disconnect();
      viewport.removeEventListener('scroll', scroll);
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
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          event.preventDefault();
          const travel = viewport.clientHeight - metrics().height;
          if (event.target === track && travel > 0) {
            const y = event.clientY - track.getBoundingClientRect().top - metrics().height / 2;
            viewport.scrollTop = (y / travel) * (viewport.scrollHeight - viewport.clientHeight);
            measure();
          }
          drag = { pointer: event.pointerId, y: event.clientY, top: viewport.scrollTop };
          setDragging(true);
          track.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          if (!drag || drag.pointer !== event.pointerId) return;
          const travel = viewport.clientHeight - metrics().height;
          if (travel > 0)
            viewport.scrollTop =
              drag.top +
              ((event.clientY - drag.y) / travel) * (viewport.scrollHeight - viewport.clientHeight);
        }}
        onLostPointerCapture={() => {
          drag = undefined;
          setDragging(false);
        }}
        onPointerUp={(event) => track.releasePointerCapture(event.pointerId)}
      >
        <div
          class="scroll-thumb"
          style={{ height: `${metrics().height}px`, transform: `translateY(${metrics().top}px)` }}
        />
      </div>
    </div>
  );
}
