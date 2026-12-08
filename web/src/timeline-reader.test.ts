import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { createRoot, createSignal } from 'solid-js';
import { createGroupReader, createTimelineReader } from './timeline-reader';
import { conversation, facts } from './store';
import type { ItemCursor, TimelinePage, Session } from './protocol';
import type { DirectoryRow } from './timeline';

vi.mock('solid-js', () => vi.importActual('solid-js/dist/solid.js'));
const sessionRows = vi.hoisted(() => new Map<string, Pick<Session, 'selected_branch_id'>>());
vi.mock('./store', async () => {
  const { createSignal } = await import('solid-js');
  const [version, setVersion] = createSignal(0);
  const pages = new Map();
  const content = {
    timelineVersions: new Map(),
    itemRanges: new Map(),
    historyRecovering: mockRecovering,
    pages,
    timelinePages: (turn: string) => pages.get(turn) ?? [],
    timelineRows: (turn: string) =>
      (pages.get(turn) ?? []).flatMap((page: { rows: DirectoryRow[] }) => page.rows),
  };
  return {
    conversation: { version, publish: () => setVersion((value) => value + 1) },
    facts: { sessions: sessionRows, content: () => content, existingContent: () => content },
  };
});
const { mockIdentity, mockTimeline, mockGroupItems, mockRecovering } = vi.hoisted(() => ({
  mockIdentity: vi.fn<() => string | undefined>(),
  mockRecovering: vi.fn<() => boolean>(),
  mockTimeline: vi.fn<(...args: unknown[]) => Promise<TimelinePage>>(),
  mockGroupItems: vi.fn<(...args: unknown[]) => Promise<TimelinePage>>(),
}));
vi.mock('./subscriptions', () => ({
  subscriptions: { identity: mockIdentity, timeline: mockTimeline, groupItems: mockGroupItems },
}));

const cursor: ItemCursor = { turn_id: 't', item_id: 'old', position: 10 };
const row: Extract<DirectoryRow, { kind: 'group' }> = {
  kind: 'group',
  start: cursor,
  end: cursor,
  item_count: 1,
  active: false,
  tool_preview: null,
  failed: false,
  stats: { coverage: 'complete', tool_calls: 1, edited_files: 0 },
};
const result = {
  range: { session_id: 's', turn_id: 't', start: 10, end: 11, before: cursor, after: null },
  rows: [row],
} as TimelinePage;
const pending = () => {
  let resolve!: (value: TimelinePage) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<TimelinePage>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
};
let dispose: (() => void) | undefined;
function setup(open = true, running = true) {
  return createRoot((cleanup) => {
    dispose = cleanup;
    const [target, setTarget] = createSignal<{ observed: string; session: string; turn: string } | undefined>(
      { observed: 's', session: 's', turn: 't' },
    );
    const [isOpen, setOpen] = createSignal(open),
      [isRunning, setRunning] = createSignal(running);
    return {
      ...createTimelineReader({ target, open: isOpen, running: isRunning }),
      setTarget,
      setOpen,
      setRunning,
    };
  });
}
function setPage(page: unknown = result) {
  (facts.content('s') as unknown as { pages: Map<string, unknown[]> }).pages.set('t', [page]);
}
const otherCursor: ItemCursor = { turn_id: 't', item_id: 'later', position: 20 };
const otherResult: TimelinePage = {
  range: { ...result.range, start: 20, end: 21 },
  rows: [{ ...row, start: otherCursor, end: otherCursor }],
};
beforeEach(() => {
  vi.clearAllMocks();
  mockIdentity.mockReturnValue('observation-1');
  mockRecovering.mockReturnValue(false);
  mockTimeline.mockResolvedValue(result);
  mockGroupItems.mockResolvedValue(result);
  sessionRows.set('s', { selected_branch_id: 'branch-1' });
});
afterEach(() => {
  dispose?.();
  dispose = undefined;
  sessionRows.clear();
  facts.content('s').timelineVersions.clear();
  facts.content('s').itemRanges.clear();
  (facts.content('s') as unknown as { pages: Map<string, unknown[]> }).pages.clear();
});

describe('timeline reader', () => {
  it('waits for recovered history before requesting the directory', () => {
    mockRecovering.mockReturnValue(true);
    setup();
    expect(mockTimeline).not.toHaveBeenCalled();
    mockRecovering.mockReturnValue(false);
    conversation.publish();
    expect(mockTimeline).toHaveBeenCalledTimes(1);
  });
  it('skips anchor when latest contains the same complete group', async () => {
    setPage();
    const view = setup();
    await vi.waitFor(() => expect(view.loading()).toBe(false));
    expect(mockTimeline.mock.calls.map((args) => (args[3] as { kind: string }).kind)).toEqual(['latest']);
  });
  it('skips anchor when latest contains the same direct item', async () => {
    setPage({ ...result, rows: [{ kind: 'item', cursor }] });
    mockTimeline.mockResolvedValue({
      ...result,
      rows: [
        { kind: 'item', item: { id: cursor.item_id, turn_id: cursor.turn_id, position: cursor.position } },
      ],
    } as TimelinePage);
    const view = setup();
    await vi.waitFor(() => expect(view.loading()).toBe(false));
    expect(mockTimeline).toHaveBeenCalledTimes(1);
  });
  for (const [name, latest] of [
    ['different position', { ...result, rows: [{ ...row, start: { ...cursor, position: 11 } }] }],
    ['changed group end', { ...result, rows: [{ ...row, end: otherCursor }] }],
    ['different group start', { ...result, rows: [{ ...row, start: otherCursor }] }],
    ['missing row', { ...result, rows: [] }],
    [
      'different row kind',
      {
        ...result,
        rows: [
          { kind: 'item', item: { id: cursor.item_id, turn_id: cursor.turn_id, position: cursor.position } },
        ],
      },
    ],
  ] as const) {
    it(`reads anchor when latest has ${name}`, async () => {
      setPage();
      mockTimeline.mockResolvedValueOnce(latest as unknown as TimelinePage);
      const view = setup();
      await vi.waitFor(() => expect(mockTimeline).toHaveBeenCalledTimes(2));
      await vi.waitFor(() => expect(view.loading()).toBe(false));
      expect(mockTimeline.mock.calls[1][3]).toEqual({ kind: 'anchor', cursor });
    });
  }
  it('does not start an anchor after the pane is hidden during latest', async () => {
    setPage();
    const delayed = pending();
    mockTimeline.mockReturnValueOnce(delayed.promise);
    const view = createRoot((cleanup) => {
      dispose = cleanup;
      const [active, setActive] = createSignal(true);
      return {
        ...createTimelineReader({
          target: () => ({ observed: 's', session: 's', turn: 't' }),
          open: () => true,
          running: () => true,
          active,
        }),
        setActive,
      };
    });
    await vi.waitFor(() => expect(view.loading()).toBe(true));
    view.setActive(false);
    delayed.resolve(otherResult);
    await vi.waitFor(() => expect(view.loading()).toBe(false));
    expect(mockTimeline).toHaveBeenCalledTimes(1);
  });
  it('does not start the optional anchor read after its owner is disposed', async () => {
    setPage();
    const publish = vi.spyOn(conversation, 'publish').mockImplementationOnce(() => {
      dispose?.();
      dispose = undefined;
      return 0;
    });
    try {
      setup();
      await vi.waitFor(() => expect(publish).toHaveBeenCalled());
      expect(mockTimeline.mock.calls.map((args) => (args[3] as { kind: string }).kind)).toEqual(['latest']);
    } finally {
      publish.mockRestore();
    }
  });
  it('retains latest failure without anchor or auto-retry, then retries latest and anchor', async () => {
    setPage();
    mockTimeline.mockResolvedValue(otherResult);
    mockTimeline.mockRejectedValueOnce(new Error('latest failed'));
    const view = setup();
    await vi.waitFor(() => expect(view.error()).toBe('latest failed'));
    expect(mockTimeline.mock.calls.map((args) => (args[3] as { kind: string }).kind)).toEqual(['latest']);
    conversation.publish();
    conversation.publish();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mockTimeline).toHaveBeenCalledTimes(1);
    view.retry();
    await vi.waitFor(() => expect(mockTimeline).toHaveBeenCalledTimes(3));
    expect(mockTimeline.mock.calls.map((args) => (args[3] as { kind: string }).kind)).toEqual([
      'latest',
      'latest',
      'anchor',
    ]);
    expect(view.error()).toBe('');
  });
  it('retries only the anchor when latest succeeds but the anchor fails', async () => {
    setPage();
    mockTimeline.mockResolvedValueOnce(otherResult).mockRejectedValueOnce(new Error('anchor failed'));
    const view = setup();
    await vi.waitFor(() => expect(view.error()).toBe('anchor failed'));
    expect(mockTimeline.mock.calls.map((args) => (args[3] as { kind: string }).kind)).toEqual([
      'latest',
      'anchor',
    ]);
    conversation.publish();
    expect(mockTimeline).toHaveBeenCalledTimes(2);
    view.retry();
    await vi.waitFor(() => expect(view.error()).toBe(''));
    expect(mockTimeline.mock.calls.map((args) => (args[3] as { kind: string }).kind)).toEqual([
      'latest',
      'anchor',
      'anchor',
    ]);
  });
  it('refreshes a previously loaded directory after completion while closed and exposes failures', async () => {
    setPage();
    mockTimeline.mockResolvedValue(otherResult);
    const view = setup(true, true);
    await vi.waitFor(() => expect(mockTimeline).toHaveBeenCalledTimes(2));
    await vi.waitFor(() => expect(view.loading()).toBe(false));
    mockTimeline.mockRejectedValueOnce(new Error('completion failed'));
    view.setRunning(false);
    view.setOpen(false);
    facts.content('s').timelineVersions.set('t', 1);
    conversation.publish();
    await vi.waitFor(() => expect(view.error()).toBe('completion failed'));
    expect(mockTimeline).toHaveBeenCalledTimes(3);
  });
  it('does not cancel an in-flight request on ordinary publishes', async () => {
    const delayed = pending();
    mockTimeline.mockReturnValueOnce(delayed.promise);
    const view = setup();
    await vi.waitFor(() => expect(view.loading()).toBe(true));
    conversation.publish();
    conversation.publish();
    delayed.reject(new Error('still current'));
    await vi.waitFor(() => expect(view.error()).toBe('still current'));
    expect(mockTimeline).toHaveBeenCalledTimes(1);
  });
  for (const change of ['target', 'branch', 'observation'] as const) {
    it(`ignores an old failure after ${change} changes`, async () => {
      const delayed = pending();
      mockTimeline.mockReturnValueOnce(delayed.promise);
      const view = setup();
      await vi.waitFor(() => expect(view.loading()).toBe(true));
      if (change === 'target') view.setTarget({ observed: 's', session: 's', turn: 'new' });
      if (change === 'branch') {
        sessionRows.set('s', { selected_branch_id: 'branch-2' });
        conversation.publish();
      }
      if (change === 'observation') {
        mockIdentity.mockReturnValue('observation-2');
        conversation.publish();
      }
      await vi.waitFor(() => expect(mockTimeline).toHaveBeenCalledTimes(2));
      delayed.reject(new Error('stale failure'));
      await new Promise((resolve) => setTimeout(resolve, 20));
      expect(view.error()).toBe('');
      expect(view.loading()).toBe(false);
      expect(mockTimeline).toHaveBeenCalledTimes(2);
    });
  }
  it('group failures remain visible until explicit retry', async () => {
    mockGroupItems.mockRejectedValueOnce(new Error('group failed')).mockImplementationOnce(async () => {
      facts.content('s').itemRanges.set('group', {
        sessionId: 's',
        branchId: 'branch-1',
        range: { turn_id: 't', start: 10, end: 11, before: null, after: null },
        ids: new Set(),
      } as never);
      conversation.publish();
      return result;
    });
    const view = createRoot((cleanup) => {
      dispose = cleanup;
      return createGroupReader({
        target: () => ({ observed: 's', session: 's', turn: 't' }),
        group: () => ({ start: cursor, end: cursor }),
        open: () => true,
        active: () => true,
      });
    });
    await vi.waitFor(() => expect(view.error()).toBe('group failed'));
    conversation.publish();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mockGroupItems).toHaveBeenCalledTimes(1);
    view.retry();
    await vi.waitFor(() => expect(view.error()).toBe(''));
    expect(mockGroupItems).toHaveBeenCalledTimes(2);
  });
});
