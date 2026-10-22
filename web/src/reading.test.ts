import { describe, expect, it } from 'vitest';
import { revealShift } from './reading';

describe('expansion reading position', () => {
  it('follows the bottom when the reader is already there', () => {
    expect(
      revealShift({ top: 700, bottom: 760, height: 180 }, { top: 0, bottom: 800, following: true }),
    ).toBe('bottom');
  });

  it('scrolls only enough to show content that opened below the viewport', () => {
    expect(
      revealShift({ top: 760, bottom: 980, height: 220 }, { top: 0, bottom: 800, following: false }),
    ).toBe(196);
  });

  it('leaves a fully visible expansion and the clicked control alone', () => {
    expect(
      revealShift({ top: 200, bottom: 420, height: 220 }, { top: 0, bottom: 800, following: false }),
    ).toBe(0);
    expect(
      revealShift({ top: -40, bottom: 180, height: 220 }, { top: 0, bottom: 800, following: false }),
    ).toBe(0);
  });
});
