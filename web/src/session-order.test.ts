import { describe, expect, it } from 'vite-plus/test';
import { creationOrder, recentActivityOrder } from './session-order';

describe('shared session order', () => {
  it('orders fixed-width UTC timestamps lexically without losing precision', () => {
    const sessions = [
      { id: 'whole', updated_at: '2026-10-22T00:00:00.000000000Z' },
      { id: 'fraction', updated_at: '2026-10-22T00:00:00.123000000Z' },
      { id: 'later', updated_at: '2026-10-22T00:00:01.000000000Z' },
    ];
    expect(sessions.sort(recentActivityOrder).map((s) => s.id)).toEqual(['later', 'fraction', 'whole']);
  });

  it('keeps Agent creation order chronological with stable ID ties', () => {
    const sessions = [
      { id: 'b', created_at: '2026-10-22T00:00:00.123900000Z' },
      { id: 'a', created_at: '2026-10-22T00:00:00.123100000Z' },
      { id: 'whole', created_at: '2026-10-22T00:00:00.000000000Z' },
    ];
    expect(sessions.sort(creationOrder).map((s) => s.id)).toEqual(['whole', 'a', 'b']);
  });
});
