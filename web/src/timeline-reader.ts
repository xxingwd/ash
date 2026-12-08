import { batch, createEffect, createMemo, createSignal, onCleanup, untrack, type Accessor } from 'solid-js';
import type { ItemCursor, ItemPosition, TimelinePage } from './protocol';
import { facts, conversation } from './store';
import { subscriptions } from './subscriptions';
import { sameTimeline, timelineStart, type DirectoryRow } from './timeline';

type Target = { observed: string; session: string; turn: string };
type ReadState =
  | { kind: 'idle' }
  | { kind: 'loading'; position: ItemPosition }
  | { kind: 'failed'; position: ItemPosition; message: string };
type ReadOutcome<T> = { kind: 'loaded'; page: T } | { kind: 'failed' | 'skipped' };

function createPageRead<T>(
  target: Accessor<Target | undefined>,
  request: (target: Target, position: ItemPosition, current: () => boolean) => Promise<T>,
) {
  const [state, setState] = createSignal<ReadState>({ kind: 'idle' });
  let serial = 0;
  let disposed = false;
  const key = createMemo(() => {
    conversation.version();
    const value = target();
    return (
      value &&
      `${subscriptions.identity(value.observed)}/${value.observed}/${value.session}/${value.turn}/${facts.sessions.get(value.session)?.selected_branch_id}`
    );
  });
  const ready = createMemo(() => {
    conversation.version();
    const value = target();
    return (
      !!value &&
      !!subscriptions.identity(value.observed) &&
      !facts.existingContent(value.observed)?.historyRecovering()
    );
  });
  createEffect(() => {
    key();
    serial++;
    setState({ kind: 'idle' });
  });
  onCleanup(() => {
    disposed = true;
    serial++;
  });
  const load = async (position: ItemPosition): Promise<ReadOutcome<T>> => {
    const value = target();
    if (disposed || !value || !ready() || state().kind === 'loading') return { kind: 'skipped' };
    const identity = key();
    const ticket = ++serial;
    const current = () => serial === ticket && key() === identity;
    setState({ kind: 'loading', position });
    try {
      const page = await request(value, position, current);
      if (!current()) return { kind: 'skipped' };
      // Publish the installed page and unlock its reader together; otherwise an open
      // group can observe idle with a stale empty range and request latest again.
      batch(() => {
        conversation.publish();
        setState({ kind: 'idle' });
      });
      return { kind: 'loaded', page };
    } catch (failure) {
      if (!current()) return { kind: 'skipped' };
      setState({
        kind: 'failed',
        position,
        message: failure instanceof Error ? failure.message : String(failure),
      });
      return { kind: 'failed' };
    }
  };
  return {
    state,
    load,
    loading: () => state().kind === 'loading',
    error: () => {
      const value = state();
      return value.kind === 'failed' ? value.message : '';
    },
    key,
    ready,
  };
}

function coversOldest(page: TimelinePage, oldest: DirectoryRow): boolean {
  const sameCursor = (a: ItemCursor, b: ItemCursor) =>
    a.turn_id === b.turn_id && a.item_id === b.item_id && a.position === b.position;
  return page.rows.some((row) => {
    if (row.kind === 'group' && oldest.kind === 'group')
      return sameCursor(row.start, oldest.start) && sameCursor(row.end, oldest.end);
    if (row.kind === 'item' && oldest.kind === 'item')
      return sameCursor(
        { turn_id: row.item.turn_id, item_id: row.item.id, position: row.item.position },
        oldest.cursor,
      );
    return false;
  });
}

/** Owns directory IO and recovery, independently of disclosure and DOM placement. */
export function createTimelineReader(options: {
  target: Accessor<Target | undefined>;
  open: Accessor<boolean>;
  running: Accessor<boolean>;
  active?: Accessor<boolean>;
}) {
  const read = createPageRead(
    options.target,
    (target, position, current) =>
      subscriptions.timeline(
        target.observed,
        target.session,
        target.turn,
        position,
        current,
      ) as Promise<TimelinePage>,
  );
  const pages = createMemo(() => {
    conversation.version();
    const target = options.target();
    return target ? facts.content(target.observed).timelinePages(target.turn) : [];
  });
  const rows = createMemo(
    () => {
      conversation.version();
      const target = options.target();
      return target ? facts.content(target.observed).timelineRows(target.turn) : [];
    },
    [],
    { equals: sameTimeline },
  );
  let attempted = '';
  const revision = () => {
    conversation.version();
    const target = options.target();
    return `${read.key()}/${target && (facts.content(target.observed).timelineVersions.get(target.turn) ?? 0)}`;
  };
  const refresh = async () => {
    attempted = revision();
    const oldest = pages()[0]?.rows[0];
    const result = await read.load({ kind: 'latest' });
    if (result.kind !== 'loaded' || options.active?.() === false) return;
    if (oldest && pages()[0]?.range.before && !coversOldest(result.page, oldest))
      await read.load({ kind: 'anchor', cursor: timelineStart(oldest) });
  };
  createEffect(() => {
    const target = options.target();
    const key = revision();
    const completed = !options.running() && pages().length > 0;
    if (
      options.active?.() === false ||
      !target ||
      !read.ready() ||
      pages().some((entry) => entry.cached) ||
      (!options.open() && !completed) ||
      attempted === key ||
      read.state().kind !== 'idle'
    )
      return;
    void untrack(refresh);
  });
  return {
    pages,
    rows,
    load: read.load,
    loading: read.loading,
    error: read.error,
    retry: () => {
      const state = read.state();
      if (state.kind !== 'failed') return;
      if (state.position.kind === 'latest') void refresh();
      else void read.load(state.position);
    },
  };
}

/** Members are paged within validated server group boundaries; no directory/body cache is added. */
export function createGroupReader(options: {
  target: Accessor<Target | undefined>;
  group: Accessor<{ start: ItemCursor; end: ItemCursor }>;
  open: Accessor<boolean>;
  active: Accessor<boolean>;
}) {
  const read = createPageRead(options.target, (target, position, current) => {
    const group = options.group();
    return subscriptions.groupItems(target.observed, target.session, target.turn, group, position, () => {
      const next = options.group();
      return (
        current() &&
        options.open() &&
        options.active() &&
        next.start.item_id === group.start.item_id &&
        next.end.item_id === group.end.item_id
      );
    });
  });
  const ranges = createMemo(() => {
    conversation.version();
    const target = options.target();
    const group = options.group();
    const branch = target && facts.sessions.get(target.session)?.selected_branch_id;
    return target
      ? [...facts.content(target.observed).itemRanges.values()]
          .filter(
            (entry) =>
              target &&
              entry.sessionId === target.observed &&
              entry.branchId === branch &&
              entry.range.turn_id === target.turn &&
              entry.range.start <= group.end.position &&
              entry.range.end > group.start.position,
          )
          .sort((a, b) => a.range.start - b.range.start)
      : [];
  });
  let attempted = '';
  createEffect(() => {
    const group = options.group();
    const key = `${read.key()}/${group.start.item_id}/${group.end.item_id}`;
    if (
      !options.active() ||
      !options.open() ||
      !read.ready() ||
      ranges().some((entry) => entry.cached) ||
      read.state().kind !== 'idle' ||
      (attempted === key && ranges().length)
    )
      return;
    attempted = key;
    void untrack(() => read.load({ kind: 'latest' }));
  });
  return {
    load: read.load,
    loading: read.loading,
    error: read.error,
    before: () => ranges()[0]?.range.before,
    after: () => ranges().at(-1)?.range.after,
    retry: () => {
      const state = read.state();
      if (state.kind === 'failed') void read.load(state.position);
    },
  };
}
