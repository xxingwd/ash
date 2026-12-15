import { createEffect, createMemo, createSignal, on, onCleanup, type Accessor } from 'solid-js';
import { createDelayedLoading } from './delayed-loading';
import type { TranscriptRow } from './session-state';

/** An explicitly opened Item disclosure owns one read per observed lifetime. */
export function createDetail<T>(
  row: TranscriptRow,
  reader: {
    epoch: Accessor<number | undefined>;
    read: (row: TranscriptRow, epoch: number, terminal: boolean) => Promise<T | undefined>;
  },
  open: Accessor<boolean>,
) {
  const status = createMemo(() => row.value().kind);
  const key = createMemo(() => {
    const epoch = reader.epoch(),
      phase = status();
    return epoch === undefined || phase === 'recovering'
      ? undefined
      : { epoch, terminal: phase === 'committed' };
  });
  type Key = NonNullable<ReturnType<typeof key>>;
  const [read, setRead] = createSignal<{
    key: Key;
    state: { kind: 'loading' } | { kind: 'failed'; error: string } | { kind: 'ready'; value: T };
  }>();
  const current = () => {
    const result = read();
    return result?.key === key() ? result?.state : undefined;
  };
  let disposed = false;
  onCleanup(() => {
    disposed = true;
  });
  async function load(request: Key) {
    setRead({ key: request, state: { kind: 'loading' } });
    try {
      const value = await reader.read(row, request.epoch, request.terminal);
      if (value !== undefined && !disposed && request === key())
        setRead({ key: request, state: { kind: 'ready', value } });
    } catch (error) {
      if (!disposed && request === key())
        setRead({
          key: request,
          state: { kind: 'failed', error: error instanceof Error ? error.message : String(error) },
        });
    }
  }
  createEffect(
    on([open, key], ([expanded, request]) => {
      if (expanded && request && !current()) void load(request);
    }),
  );
  return {
    value: () => {
      const result = current();
      return result?.kind === 'ready' ? result.value : undefined;
    },
    error: () => {
      const result = current();
      return result?.kind === 'failed' ? result.error : '';
    },
    loading: createDelayedLoading(() => current()?.kind === 'loading'),
    retry: () => {
      const request = key();
      if (open() && request && current()?.kind === 'failed') void load(request);
    },
  };
}
