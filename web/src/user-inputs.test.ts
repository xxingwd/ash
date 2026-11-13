import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import type { Message } from './protocol';
import { rpc, RpcError } from './rpc';
import { facts, messages } from './store';
import { readUserInputs } from './user-inputs';

vi.mock('./rpc', async (original) => {
  const { RpcError } = await original<typeof import('./rpc')>();
  return { RpcError, rpc: { call: vi.fn() } };
});
vi.mock('./store', async () => {
  const { Projection } = await import('./state');
  return { facts: new Projection(), messages: { publish: vi.fn() } };
});

const input = (id: string): Message => ({
  id,
  session_id: 's',
  branch_id: 'b',
  parent_id: null,
  role: 'user',
  kind: 'normal',
  overview: {
    user_receipts: [],
    outside: [`part-${id}`],
    process_count: 0,
    tool_count: 0,
    copy: null,
    has_output: true,
    phase: 'working',
  },
  parts: [{ id: `part-${id}`, position: 0, durability: 'confirmed', body: { kind: 'text', text: 'input' } }],
  queue_order: '1',
  queue: { kind: 'consumed', by: { session_id: 's', message_id: 'out', part_id: 'receipt' } },
  execution: null,
  reply_to: null,
  mode: 'steer',
  origin: { kind: 'user' },
  created_at: '',
});

let frames: FrameRequestCallback[];
beforeEach(() => {
  vi.clearAllMocks();
  frames = [];
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => frames.push(callback));
  vi.mocked(rpc.call).mockResolvedValue([]);
});
afterEach(() => {
  facts.resetInstance();
  vi.unstubAllGlobals();
});
const flushFrames = () => frames.splice(0).forEach((callback) => callback(0));

describe('shared receipt input reads', () => {
  it('evicts a late response after its last reader is released', async () => {
    let respond!: (value: Message[]) => void;
    vi.mocked(rpc.call).mockReturnValueOnce(new Promise((resolve) => (respond = resolve)));
    const reader = facts.reader();
    reader.use('s', ['in']);
    const loaded = readUserInputs('s', ['in']);
    await Promise.resolve();
    reader.release();

    const message = input('in');
    message.parts[0].body = { kind: 'text', text: 'x'.repeat(1024 * 1024) };
    respond([message]);
    await loaded;
    expect(messages.publish).toHaveBeenCalledOnce();
    flushFrames();
    expect(facts.messages.has('in')).toBe(false);
  });

  it('preserves shared input facts while another pane still reads them', async () => {
    vi.mocked(rpc.call).mockResolvedValueOnce([input('in')]);
    const first = facts.reader();
    const second = facts.reader();
    first.use('s', ['in']);
    second.use('s', ['in']);
    const loaded = readUserInputs('s', ['in']);
    first.release();
    await loaded;
    flushFrames();
    expect(facts.messages.get('in')?.parts).toEqual(input('in').parts);
    second.release();
    expect(facts.messages.has('in')).toBe(false);
  });

  it('coalesces overlapping input reads and skips already loaded bodies', async () => {
    vi.mocked(rpc.call).mockResolvedValueOnce([input('a'), input('b')]);
    const reader = facts.reader();
    reader.use('s', ['a', 'b']);
    await Promise.all([readUserInputs('s', ['a']), readUserInputs('s', ['a', 'b'])]);
    flushFrames();
    await readUserInputs('s', ['a', 'b']);
    expect(rpc.call).toHaveBeenCalledExactlyOnceWith('session/inputs', {
      session_id: 's',
      input_ids: ['a', 'b'],
    });
    reader.release();
  });

  it('also trims orphaned bodies returned by split oversized batches', async () => {
    vi.mocked(rpc.call)
      .mockRejectedValueOnce(new RpcError('Too large', 'PayloadTooLarge'))
      .mockResolvedValueOnce([input('a')])
      .mockResolvedValueOnce([input('b')]);
    await readUserInputs('s', ['a', 'b']);
    expect(rpc.call).toHaveBeenCalledTimes(3);
    flushFrames();
    expect(facts.messages.size).toBe(0);
  });
});
