import { createRoot, createSignal } from 'solid-js';
import { afterEach, expect, it, vi } from 'vite-plus/test';
import { createDelayedLoading } from './delayed-loading';

function fixture() {
  vi.useFakeTimers();
  return createRoot((dispose) => {
    const [pending, setPending] = createSignal(false);
    return { show: createDelayedLoading(pending), setPending, dispose };
  });
}

afterEach(() => vi.useRealTimers());

it('suppresses quick requests and shows only after a full second of pending', () => {
  const { show, setPending, dispose } = fixture();
  try {
    setPending(true);
    vi.advanceTimersByTime(999);
    expect(show()).toBe(false);
    setPending(false);
    expect(vi.getTimerCount()).toBe(0);
    setPending(true);
    vi.advanceTimersByTime(999);
    expect(show()).toBe(false);
    vi.advanceTimersByTime(1);
    expect(show()).toBe(true);
    setPending(false);
    expect(show()).toBe(false);
  } finally {
    dispose();
  }
});

it('cancels the pending timer when its owning view is removed', () => {
  const { show, setPending, dispose } = fixture();
  setPending(true);
  dispose();
  expect(vi.getTimerCount()).toBe(0);
  vi.advanceTimersByTime(1000);
  expect(show()).toBe(false);
});
