import { ui } from './store';

const margin = 16;

export function revealShift(
  revealed: { top: number; bottom: number; height: number },
  viewport: { top: number; bottom: number; following: boolean },
): number | 'bottom' {
  if (viewport.following) return 'bottom';
  const visibleTop = viewport.top + margin;
  const visibleBottom = viewport.bottom - margin;
  if (revealed.bottom <= visibleBottom && revealed.top >= visibleTop) return 0;
  if (revealed.top < visibleTop) return 0;
  const room = viewport.bottom - viewport.top - margin * 2;
  const target = revealed.height > room ? revealed.top - visibleTop : revealed.bottom - visibleBottom;
  return Math.max(0, target);
}

export function revealExpansion(node: HTMLElement | null | undefined) {
  const host = document.getElementById('conversation');
  if (!node || !host) return;
  const view = ui.current;
  const scrollTop = host.scrollTop;
  const height = host.scrollHeight;
  const following = ui.local.following;
  requestAnimationFrame(() => {
    if (
      !node.isConnected ||
      ui.current !== view ||
      !!window.getSelection()?.toString() ||
      (host.scrollTop !== scrollTop && host.scrollHeight === height && !ui.local.following)
    )
      return;
    const revealed = node.getBoundingClientRect();
    const frame = host.getBoundingClientRect();
    const shift = revealShift(
      { top: revealed.top, bottom: revealed.bottom, height: revealed.height },
      { top: frame.top, bottom: frame.bottom, following },
    );
    if (shift === 'bottom') host.scrollTop = host.scrollHeight;
    else host.scrollTop += shift;
  });
}
