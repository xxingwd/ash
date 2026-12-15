import { expect, it } from 'vite-plus/test';
import { shouldWaitForReadingAnchor } from './reading';

it('keeps a saved transcript position pending while older history can still reveal its anchor', () => {
  expect(shouldWaitForReadingAnchor(true, 80, 120, true)).toBe(true);
  expect(shouldWaitForReadingAnchor(false, 240, 120, true)).toBe(true);
});

it('allows placement once the anchor exists, no older page exists, or saved offset is reachable', () => {
  expect(shouldWaitForReadingAnchor(false, 80, 120, true)).toBe(false);
  expect(shouldWaitForReadingAnchor(true, 80, 120, false)).toBe(false);
  expect(shouldWaitForReadingAnchor(false, 120, 120, true)).toBe(false);
});
