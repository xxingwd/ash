import { createRoot, createSignal } from 'solid-js';
import { describe, expect, it, vi } from 'vite-plus/test';
import { createItemDetail } from './item-detail';
import { subscriptions } from './subscriptions';
import { conversation } from './store';

describe('item detail demand', () => {
  it('keeps the in-flight reader when a preview changes without changing demand', async () => {
    const [preview, setPreview] = createSignal({ hasDetail: true, text: 'first' });
    const release = vi.fn();
    const load = vi.fn(() => new Promise<undefined>(() => {}));
    const identity = vi.spyOn(subscriptions, 'identity').mockReturnValue('observation');
    const retain = vi.spyOn(subscriptions, 'retainDetail').mockReturnValue({ load, release });
    let dispose!: () => void;
    try {
      createRoot((end) => {
        dispose = end;
        createItemDetail({ observed: 's', sessionId: 's', itemId: 'i', needed: () => preview().hasDetail });
      });
      await Promise.resolve();
      expect(retain).toHaveBeenCalledTimes(1);
      setPreview({ hasDetail: true, text: 'updated' });
      conversation.publish();
      await Promise.resolve();
      expect(retain).toHaveBeenCalledTimes(1);
      expect(release).not.toHaveBeenCalled();
      setPreview({ hasDetail: false, text: 'hidden' });
      await Promise.resolve();
      expect(release).toHaveBeenCalledOnce();
    } finally {
      dispose();
      identity.mockRestore();
      retain.mockRestore();
    }
  });
});
