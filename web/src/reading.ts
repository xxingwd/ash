const margin = 16;
const placedTops = new WeakMap<Element, { top: number }>();
const tailPauses = new WeakMap<HTMLElement, () => void>();

export function scrollEnd(host: HTMLElement) {
  return Math.max(0, host.scrollHeight - host.clientHeight);
}

export function nearScrollTail(host: HTMLElement, tolerance: number) {
  return scrollEnd(host) - host.scrollTop <= tolerance;
}

/** Selection and thumb dragging suspend passive following without changing saved intent. */
export function tailFollowBlocked(dragging: boolean) {
  return dragging || !!window.getSelection()?.toString();
}

/** A programmatic scroll is not the reader resuming tail following. */
export function assignScroll(host: HTMLElement, top: number) {
  const next = Math.max(0, Math.min(top, scrollEnd(host)));
  if (Math.abs(host.scrollTop - next) <= 0.5) return;
  placedTops.set(host, { top: next });
  host.scrollTop = next;
}

export function isPlacedScroll(host: HTMLElement) {
  const placed = placedTops.get(host);
  return placed !== undefined && Math.abs(host.scrollTop - placed.top) <= 1;
}

export function placedScroll(host: HTMLElement) {
  const placed = placedTops.get(host);
  if (placed === undefined) return false;
  placedTops.delete(host);
  return Math.abs(host.scrollTop - placed.top) <= 1;
}

/** Clear an unclaimed placement after every listener for its scroll event has run. */
export function settlePlacedScroll(host: HTMLElement) {
  const placed = placedTops.get(host);
  if (!placed) return 0;
  return requestAnimationFrame(() => {
    // Another listener may have placed the viewport again before this frame.
    if (placedTops.get(host) === placed) placedTops.delete(host);
  });
}

/** The scrollport owns tail following. Opening content asks it to pause. */
export function bindTailPause(host: HTMLElement, pause: () => void) {
  tailPauses.set(host, pause);
  return () => {
    if (tailPauses.get(host) === pause) tailPauses.delete(host);
  };
}

/** Atomic DOM moves keep focus, but still reset live selection ranges. */
export function preserveSelection(root: HTMLElement, update: () => void) {
  const selection = window.getSelection();
  const saved =
    selection?.rangeCount && !selection.isCollapsed && selection.getRangeAt(0).intersectsNode(root)
      ? {
          anchor: selection.anchorNode,
          anchorOffset: selection.anchorOffset,
          focus: selection.focusNode,
          focusOffset: selection.focusOffset,
        }
      : undefined;
  update();
  if (!selection || !saved?.anchor?.isConnected || !saved.focus?.isConnected) return;
  if (
    selection.anchorNode !== saved.anchor ||
    selection.anchorOffset !== saved.anchorOffset ||
    selection.focusNode !== saved.focus ||
    selection.focusOffset !== saved.focusOffset
  )
    selection.setBaseAndExtent(saved.anchor, saved.anchorOffset, saved.focus, saved.focusOffset);
}

export function revealShift(
  revealed: { top: number; bottom: number; height: number },
  viewport: { top: number; bottom: number },
): number {
  const visibleTop = viewport.top + margin;
  const visibleBottom = viewport.bottom - margin;
  if (revealed.bottom <= visibleBottom && revealed.top >= visibleTop) return 0;
  if (revealed.top < visibleTop) return 0;
  const room = viewport.bottom - viewport.top - margin * 2;
  const target = revealed.height > room ? revealed.top - visibleTop : revealed.bottom - visibleBottom;
  return Math.max(0, target);
}

export function pauseExpansion(node: HTMLElement | null | undefined) {
  for (const selector of ['.process-window', '.conversation']) {
    const host = node?.closest<HTMLElement>(selector);
    if (host) tailPauses.get(host)?.();
  }
}

export function revealExpansion(node: HTMLElement | null | undefined) {
  const conversation = node?.closest<HTMLElement>('.conversation');
  if (!node || !conversation) return;
  const process = node.closest<HTMLElement>('.process-window');
  // Reveal the clipped process viewport to the page, not its potentially much taller contents.
  const areas = (
    process
      ? [
          { node, host: process },
          { node: process, host: conversation },
        ]
      : [{ node, host: conversation }]
  ).map((area) => ({ ...area, top: area.host.scrollTop }));
  pauseExpansion(node);
  requestAnimationFrame(() => {
    if (!conversation.isConnected) return;
    const stale =
      !node.isConnected ||
      areas.some(({ host, top }) => !host.isConnected || host.scrollTop !== top) ||
      !!window.getSelection()?.toString() ||
      node.hasAttribute('data-closed');
    if (!stale) {
      for (const { node: target, host } of areas) {
        const revealed = target.getBoundingClientRect();
        const frame = host.getBoundingClientRect();
        const shift = revealShift(
          { top: revealed.top, bottom: revealed.bottom, height: revealed.height },
          { top: frame.top, bottom: frame.bottom },
        );
        if (shift) assignScroll(host, host.scrollTop + shift);
      }
    }
  });
}
