import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { createRoot, createSignal } from 'solid-js';
import { createDebugReader } from './debug-reader';
import { createDebugState } from './debug-state';
import { rpc } from './rpc';
import { agents, facts } from './store';
import { subscriptions } from './subscriptions';

// Exercise effects with Solid's browser runtime, without mounting a DOM.
vi.mock('solid-js', () => vi.importActual('solid-js/dist/solid.js'));
vi.mock('./rpc', () => ({
  rpc: {
    connected: true,
    instanceId: 'debug-test',
    subscribe: vi.fn(),
    unsubscribe: vi.fn().mockResolvedValue(undefined),
    call: vi.fn(),
  },
  RpcError: class extends Error {},
}));
vi.mock('./store', async () => {
  const { createSignal } = await import('solid-js');
  const [version, publish] = createSignal(0);
  return {
    agents: { version, publish: () => publish((value) => value + 1) },
    facts: { sessions: new Map() },
  };
});

let dispose: (() => void) | undefined;
beforeEach(() => {
  vi.clearAllMocks();
  facts.sessions.set('s', {
    id: 's',
    project_id: 'p',
    parent_id: null,
    root_id: 's',
    selected_branch_id: 'b',
    name: 'Session',
    title: null,
    model: 'fixture',
    profile: null,
    archived: false,
    revision: '0',
    origin: null,
    created_at: '',
    updated_at: '',
    active_message_id: null,
    active_started_at: null,
    last_result: null,
    queued: 0,
    dispatch_enabled: true,
    bot_enabled: null,
    stopping: false,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    current_step: null,
  });
  vi.mocked(rpc.call).mockResolvedValue({ messages: [], before: null });
});
afterEach(() => {
  dispose?.();
  dispose = undefined;
  subscriptions.reset();
  facts.sessions.clear();
});

function reader() {
  return createRoot((cleanup) => {
    dispose = cleanup;
    const [active, setActive] = createSignal(true);
    const result = createDebugReader({
      sessionId: 's',
      get active() {
        return active();
      },
      state: createDebugState(),
    });
    return { ...result, setActive };
  });
}

describe('debug reader recovery', () => {
  it('detects revision changes without depending on the submission timestamp', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('revision');
    const view = reader();
    await vi.waitFor(() => expect(view.index()?.revision).toBe('0'));
    expect(view.changed()).toBe(false);

    const session = facts.sessions.get('s')!;
    facts.sessions.set('s', { ...session, revision: '1' });
    agents.publish();
    expect(view.changed()).toBe(true);
    await view.load('latest');
    expect(view.index()?.revision).toBe('1');
    expect(view.changed()).toBe(false);

    facts.sessions.set('s', {
      ...facts.sessions.get('s')!,
      updated_at: '2026-11-04T00:00:00.000000000Z',
    });
    agents.publish();
    expect(view.changed()).toBe(false);
    expect(rpc.call).toHaveBeenCalledTimes(2);
  });

  it('retries a failed observation on the same connection before loading the index', async () => {
    vi.mocked(rpc.subscribe)
      .mockRejectedValueOnce(new Error('Subscription failed'))
      .mockResolvedValueOnce('retry');
    const view = reader();
    await vi.waitFor(() =>
      expect(view.request()).toMatchObject({ kind: 'failed', error: 'Error: Subscription failed' }),
    );
    expect(rpc.call).not.toHaveBeenCalled();
    view.retry();
    view.retry();
    await vi.waitFor(() => expect(view.index()?.observation).toContain('/retry'));
    expect(rpc.subscribe).toHaveBeenCalledTimes(2);
    expect(rpc.call).toHaveBeenCalledTimes(1);
    expect(view.request()).toEqual({ kind: 'idle' });
  });

  it('refresh also reestablishes an observation after failure', async () => {
    vi.mocked(rpc.subscribe)
      .mockRejectedValueOnce(new Error('Subscription failed'))
      .mockResolvedValueOnce('refresh');
    const view = reader();
    await vi.waitFor(() => expect(view.request().kind).toBe('failed'));
    await view.load('latest');
    await vi.waitFor(() => expect(view.index()?.observation).toContain('/refresh'));
    expect(rpc.subscribe).toHaveBeenCalledTimes(2);
  });

  it('retries an index failure without creating another observation', async () => {
    vi.mocked(rpc.subscribe).mockResolvedValue('index');
    vi.mocked(rpc.call)
      .mockRejectedValueOnce(new Error('Index failed'))
      .mockResolvedValueOnce({ messages: [], before: null });
    const view = reader();
    await vi.waitFor(() =>
      expect(view.request()).toMatchObject({ kind: 'failed', error: 'Error: Index failed' }),
    );
    view.retry();
    await vi.waitFor(() => expect(view.request()).toEqual({ kind: 'idle' }));
    expect(rpc.subscribe).toHaveBeenCalledTimes(1);
    expect(rpc.call).toHaveBeenCalledTimes(2);
  });

  it('does not apply a late observation error after the panel is deactivated', async () => {
    let reject!: (error: Error) => void;
    vi.mocked(rpc.subscribe).mockReturnValueOnce(
      new Promise((_, fail) => {
        reject = fail;
      }),
    );
    const view = reader();
    view.setActive(false);
    reject(new Error('Late subscription failure'));
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(view.request()).toEqual({ kind: 'idle' });
    expect(rpc.call).not.toHaveBeenCalled();
  });
});
