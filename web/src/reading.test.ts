import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { assignScroll, isPlacedScroll, placedScroll, revealShift, settlePlacedScroll } from './reading';

describe('placed scroll lifecycle', () => {
  afterEach(() => vi.unstubAllGlobals());

  const fixture = () => {
    const callbacks: FrameRequestCallback[] = [];
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => callbacks.push(callback));
    const host = { scrollTop: 0, scrollHeight: 1000, clientHeight: 100 } as HTMLElement;
    return { host, settle: () => callbacks.splice(0).forEach((callback) => callback(0)) };
  };

  it('leaves a placement available to later listeners for the same event', () => {
    const { host, settle } = fixture();
    assignScroll(host, 100);
    settlePlacedScroll(host);
    expect(isPlacedScroll(host)).toBe(true);
    expect(placedScroll(host)).toBe(true);
    settle();
    expect(placedScroll(host)).toBe(false);
  });

  it('expires unclaimed and mismatched placements after the scroll event', () => {
    const { host, settle } = fixture();
    assignScroll(host, 100);
    settlePlacedScroll(host);
    settle();
    expect(placedScroll(host)).toBe(false);

    assignScroll(host, 200);
    settlePlacedScroll(host);
    host.scrollTop = 300;
    settle();
    host.scrollTop = 200;
    expect(placedScroll(host)).toBe(false);
  });

  it('does not clear a newer placement even when it returns to the same coordinate', () => {
    const { host, settle } = fixture();
    assignScroll(host, 100);
    settlePlacedScroll(host);
    assignScroll(host, 200);
    assignScroll(host, 100);
    settle();
    expect(placedScroll(host)).toBe(true);
  });
});

describe('expansion reading position', () => {
  it('scrolls only enough to show content that opened below the viewport', () => {
    expect(revealShift({ top: 760, bottom: 980, height: 220 }, { top: 0, bottom: 800 })).toBe(196);
  });

  it('leaves a fully visible expansion and the clicked control alone', () => {
    expect(revealShift({ top: 200, bottom: 420, height: 220 }, { top: 0, bottom: 800 })).toBe(0);
    expect(revealShift({ top: -40, bottom: 180, height: 220 }, { top: 0, bottom: 800 })).toBe(0);
  });
});
