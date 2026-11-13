import { afterEach, expect, it, vi } from 'vite-plus/test';
import { Bandwidth } from './bandwidth';

afterEach(() => vi.restoreAllMocks());

it('counts UTF-8 bytes and samples each direction over the actual elapsed time', () => {
  const clock = vi.spyOn(performance, 'now').mockReturnValue(0);
  const meter = new Bandwidth();
  meter.record('received', '中🙂');
  meter.record('sent', 'hi');
  clock.mockReturnValue(2000);
  expect(meter.sample()).toEqual({ received: 7, sent: 2, receiveRate: 3.5, sendRate: 1 });
  clock.mockReturnValue(3000);
  expect(meter.sample()).toEqual({ received: 7, sent: 2, receiveRate: 0, sendRate: 0 });
});

it('keeps bytes pending when sampled twice at the same time', () => {
  const clock = vi.spyOn(performance, 'now').mockReturnValue(0);
  const meter = new Bandwidth();
  meter.record('received', 'test');
  expect(meter.sample().receiveRate).toBe(0);
  clock.mockReturnValue(1000);
  expect(meter.sample().receiveRate).toBe(4);
});
