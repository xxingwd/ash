import 'fake-indexeddb/auto';
import { IDBFactory } from 'fake-indexeddb';
import { afterEach, expect, it, vi } from 'vite-plus/test';
import { closeRecovery, readRecovery, writeRecovery } from './recovery';

it('persists the exact through-item fork cursor for retry', async () => {
  vi.stubGlobal('indexedDB', new IDBFactory());
  vi.stubGlobal('localStorage', { getItem: () => null, removeItem: () => {} });
  const request = {
    action: 'fork' as const,
    target: 'turn',
    params: {
      session_id: 's',
      branch_id: 'b',
      expected_revision: '3',
      after_cursor: { kind: 'through_item' as const, turn_id: 'turn', item_id: 'item' },
    },
  };
  await writeRecovery(await readRecovery('branch', 's'), request);
  expect((await readRecovery('branch', 's')).value).toEqual(request);
});
afterEach(async () => {
  await closeRecovery();
  vi.unstubAllGlobals();
});
