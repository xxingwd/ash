import { describe, expect, it } from 'vite-plus/test';
import { thoughtChoice, thoughtVisible } from './thought';

describe('thought disclosure', () => {
  it('follows while thinking and collapses when thinking ends', () => {
    expect(thoughtVisible(true, 'auto')).toBe(true);
    expect(thoughtVisible(false, 'auto')).toBe(false);
  });
  it('keeps a manual close closed and a post-thought open pinned', () => {
    expect(thoughtChoice(true, false)).toBe('closed');
    expect(thoughtVisible(true, 'closed')).toBe(false);
    expect(thoughtChoice(true, true)).toBe('auto');
    expect(thoughtChoice(false, true)).toBe('open');
    expect(thoughtVisible(false, 'open')).toBe(true);
    expect(thoughtChoice(false, false)).toBe('auto');
  });
});
