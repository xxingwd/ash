import { describe, expect, it } from 'vite-plus/test';
import { compareTimestamps, formatLocalTime } from './time';

describe('timestamps', () => {
  it('compares fixed-width timestamps without reducing precision', () => {
    expect(compareTimestamps('2026-10-22T00:00:00.123100000Z', '2026-10-22T00:00:00.123900000Z')).toBe(-1);
  });

  it('formats an instant with the browser local-time formatter', () => {
    const instant = new Date('2026-10-22T00:00:00.000Z');
    expect(formatLocalTime(instant)).toBe(instant.toLocaleString());
  });
});
