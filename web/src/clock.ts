import { createEffect, createSignal, onCleanup } from 'solid-js';

/** Tick only while the owning operation is active. */
export function createClock(active: () => boolean) {
  const [now, setNow] = createSignal(Date.now());
  createEffect(() => {
    if (!active()) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    onCleanup(() => clearInterval(timer));
  });
  return now;
}
