import { describe, expect, it } from 'vite-plus/test';
import { clampWidth, maxWidth } from './layout';

describe('side panel width limits', () => {
  it('caps each panel by its share of the viewport', () => {
    expect(maxWidth('left', 1440)).toBe(504);
    expect(maxWidth('right', 1440)).toBe(720);
    expect(clampWidth('left', 9999, 2560)).toBe(896);
    expect(clampWidth('right', 9999, 2560)).toBe(1280);
  });

  it('never shrinks a panel below its minimum width', () => {
    expect(maxWidth('left', 400)).toBe(200);
    expect(clampWidth('left', 0, 1440)).toBe(200);
    expect(clampWidth('right', 0, 400)).toBe(280);
  });

  it('falls back to the default width for a non-numeric value', () => {
    expect(clampWidth('left', Number.NaN, 1440)).toBe(240);
    expect(clampWidth('right', Number.NaN, 1440)).toBe(360);
  });
});
