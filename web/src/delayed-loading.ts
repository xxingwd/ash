import { createEffect, createMemo, createSignal, onCleanup, type Accessor } from 'solid-js';

/** Visual feedback only: requests and interaction guards use the real pending state. */
export function createDelayedLoading(pending: Accessor<boolean>): Accessor<boolean> {
  const active = createMemo(pending);
  const [elapsed, setElapsed] = createSignal(false);
  createEffect(() => {
    setElapsed(false);
    if (!active()) return;
    const timer = setTimeout(() => setElapsed(true), 1000);
    onCleanup(() => clearTimeout(timer));
  });
  return () => active() && elapsed();
}
