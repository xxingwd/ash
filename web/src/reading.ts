import { readingFor } from './pane-state';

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
  const host = node?.closest<HTMLElement>('.conversation');
  if (!node || !host) return;
  const scrollTop = host.scrollTop;
  const height = host.scrollHeight;
  const following = hostFollowing(host);
  requestAnimationFrame(() => {
    if (
      !node.isConnected ||
      !host.isConnected ||
      !!window.getSelection()?.toString() ||
      (host.scrollTop !== scrollTop && host.scrollHeight === height && !hostFollowing(host))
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

function hostFollowing(host: HTMLElement) {
  const paneId = host.dataset.pane;
  const sessionId = host.dataset.session;
  if (!paneId || !sessionId) return false;
  return readingFor(paneId, sessionId).following;
}
