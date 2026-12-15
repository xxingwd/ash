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

export function prepareDisclosure(node: HTMLElement, pauseProcess: boolean) {
  const conversation = node.closest<HTMLElement>('.conversation');
  if (conversation) tailPauses.get(conversation)?.();
  if (pauseProcess) {
    const process = node.closest<HTMLElement>('.process-window');
    if (process) tailPauses.get(process)?.();
  }
}

/** Reveal detail within the process window, never by moving the main transcript. */
export function revealProcessExpansion(node: HTMLElement) {
  const host = node.closest<HTMLElement>('.process-window');
  if (!host) return;
  const top = host.scrollTop;
  requestAnimationFrame(() => {
    if (
      !node.isConnected ||
      host.scrollTop !== top ||
      window.getSelection()?.toString() ||
      node.hasAttribute('data-closed')
    )
      return;
    const shift = revealShift(node.getBoundingClientRect(), host.getBoundingClientRect());
    if (shift) assignScroll(host, top + shift);
  });
}

export function shouldWaitForReadingAnchor(
  anchorMissing: boolean,
  savedTop: number,
  maxTop: number,
  canLoadOlder: boolean,
) {
  return canLoadOlder && (anchorMissing || savedTop > maxTop);
}

/** Keep a saved reading offset until older pages can no longer reveal its Item anchor. */
export function restoreReadingAnchor(
  viewport: HTMLElement,
  saved: { top: number; anchor?: { item: string; offset: number } },
  canLoadOlder: boolean,
) {
  const rows = [...viewport.querySelectorAll<HTMLElement>(':scope > :is([data-item], [data-reading-item])')];
  const row = saved.anchor && rows.find((candidate) => candidate.dataset.item === saved.anchor?.item);
  const box =
    row &&
    [row, ...row.querySelectorAll<HTMLElement>('*')].find((node) => {
      const rect = node.getBoundingClientRect();
      return node.getClientRects().length > 0 && rect.height > 0;
    });
  if (box && saved.anchor) {
    assignScroll(
      viewport,
      viewport.scrollTop +
        box.getBoundingClientRect().top -
        viewport.getBoundingClientRect().top -
        saved.anchor.offset,
    );
    return 'restored' as const;
  }
  if (shouldWaitForReadingAnchor(!!saved.anchor && !box, saved.top, scrollEnd(viewport), canLoadOlder))
    return 'pending' as const;
  assignScroll(viewport, saved.top);
  return 'clamped' as const;
}

export function readingAnchorBox(viewport: HTMLElement, item: string) {
  const row = [
    ...viewport.querySelectorAll<HTMLElement>(':scope > :is([data-item], [data-reading-item])'),
  ].find((candidate) => (candidate.dataset.readingItem ?? candidate.dataset.item) === item);
  return (
    row &&
    [row, ...row.querySelectorAll<HTMLElement>('*')].find((node) => {
      const rect = node.getBoundingClientRect();
      return node.getClientRects().length > 0 && rect.height > 0;
    })
  );
}

export function visibleReadingAnchor(viewport: HTMLElement) {
  const top = viewport.getBoundingClientRect().top;
  for (const row of viewport.querySelectorAll<HTMLElement>(
    ':scope > :is([data-item], [data-reading-item])',
  )) {
    const box = readingAnchorBox(viewport, (row.dataset.readingItem ?? row.dataset.item)!);
    if (box && box.getBoundingClientRect().bottom > top)
      return {
        item: (row.dataset.readingItem ?? row.dataset.item)!,
        offset: box.getBoundingClientRect().top - top,
      };
  }
}
