import { batch, createSignal, type Accessor } from 'solid-js';
import type {
  LiveItem,
  SessionBatch,
  SessionHistory,
  SessionItem,
  SessionMessage,
  LiveMessage,
  SessionScope,
  SessionSnapshot,
  SessionState,
} from './session-wire';

export function agentSourceSessionId(source: SessionMessage['source'] | null): string | null {
  return source?.kind === 'agent' || source?.kind === 'agent_finished' ? source.session_id : null;
}

type ItemValue = { kind: 'committed'; item: SessionItem } | { kind: 'live' | 'recovering'; item: LiveItem };
type Changes = Map<string, ItemValue | null>;
type HistoryRequest = Readonly<SessionScope & { through: string; after?: string; before?: string }>;
export type TranscriptRow = {
  readonly id: string;
  readonly kind: ItemValue['item']['kind'];
  readonly position: bigint;
  readonly value: Accessor<ItemValue>;
};
export type HistoryCoverage = {
  ranges: readonly (readonly [bigint, bigint])[];
  closedTails: readonly bigint[];
  elapsedAt?: ReadonlyMap<bigint, number>;
  elapsedBefore?: ReadonlyMap<bigint, number>;
};

type Entry = { row: TranscriptRow; set: (value: ItemValue) => void; current: ItemValue };
function entry(value: ItemValue): Entry {
  const [read, set] = createSignal(value);
  return {
    row: { id: value.item.id, kind: value.item.kind, position: BigInt(value.item.position), value: read },
    set,
    current: value,
  };
}

type BatchResult = 'applied' | 'ignored' | 'reopen';
const utf8 = new TextEncoder();
const position = (value: string | null) => (value === null ? 0n : BigInt(value));

/** One projection for a single server instance and exact session/branch. */
export function createSessionState(scope: SessionScope) {
  const [rows, setRows] = createSignal<readonly TranscriptRow[]>([]);
  const [coverage, setCoverage] = createSignal<HistoryCoverage>({ ranges: [], closedTails: [] });
  const [state, setState] = createSignal<SessionState>();
  const items = new Map<string, Entry>();
  const draftBytes = new WeakMap<LiveMessage, number>();
  let active: object | undefined;
  let latest: SessionState | undefined;
  let covered: string | null = null;
  const [older, setOlder] = createSignal<HistoryRequest>();
  const scoped = (session: SessionState['session']) =>
    session.id === scope.session_id && session.selected_branch_id === scope.branch_id;

  // Ranges overlap only at a proven cut; adjacent numbers are not evidence.
  function cover(from: bigint, through: bigint, closedTail?: bigint, elapsed?: number) {
    setCoverage((previous) => {
      const ranges = [...previous.ranges, [from, through] as const].sort(([a], [b]) =>
        a < b ? -1 : a > b ? 1 : 0,
      );
      const joined: (readonly [bigint, bigint])[] = [];
      for (const [start, end] of ranges) {
        const last = joined.at(-1);
        if (!last || last[1] < start) joined.push([start, end]);
        else if (last[1] < end) joined[joined.length - 1] = [last[0], end];
      }
      const closedTails =
        closedTail === undefined || previous.closedTails.includes(closedTail)
          ? previous.closedTails
          : [...previous.closedTails, closedTail];
      return {
        ...previous,
        ranges: joined,
        closedTails,
        ...(closedTail !== undefined && elapsed !== undefined
          ? { elapsedAt: new Map(previous.elapsedAt).set(closedTail, elapsed) }
          : {}),
      };
    });
  }
  function publish(next: SessionState, changes: Changes, proof?: () => void) {
    batch(() => {
      proof?.();
      const appended: TranscriptRow[] = [];
      let removed = false;
      for (const [id, value] of changes) {
        const previous = items.get(id);
        if (!value) {
          removed = items.delete(id) || removed;
        } else if (previous) {
          previous.current = value;
          previous.set(value);
        } else {
          const added = entry(value);
          items.set(id, added);
          appended.push(added.row);
        }
      }
      if (removed || appended.length) {
        setRows((current) => {
          const ordered = appended.every(
            (row, i) => row.position > (i ? appended[i - 1].position : (current.at(-1)?.position ?? 0n)),
          );
          if (!removed && ordered) return current.concat(appended);
          return Array.from(items.values(), (item) => item.row).sort((a, b) =>
            a.position < b.position ? -1 : 1,
          );
        });
      }
      latest = next;
      setState(next);
    });
  }

  function installSnapshot(snapshot: SessionSnapshot) {
    const through = snapshot.state.history_head;
    if (
      snapshot.seq !== '0' ||
      !scoped(snapshot.state.session) ||
      position(through) < position(latest?.history_head ?? null)
    )
      throw new Error('Invalid session snapshot');
    let seq = 0n;
    const baseline = position(through);
    let frontier = baseline;
    const owner = {};
    const changes: Changes = new Map();
    for (const item of snapshot.live_items) {
      const prior = items.get(item.id);
      if (
        position(item.position) <= position(through) ||
        changes.has(item.id) ||
        (prior &&
          (prior.current.kind === 'committed' ||
            prior.current.item.kind !== item.kind ||
            prior.current.item.position !== item.position))
      )
        throw new Error('Invalid live Item in session snapshot');
      changes.set(item.id, { kind: 'live', item });
      if (position(item.position) > frontier) frontier = position(item.position);
    }
    for (const [id, record] of items) {
      if (record.current.kind === 'committed' || changes.has(id)) continue;
      // Briefly retain a former live row without an active delta baseline only
      // where the fixed history cut can still prove the same ID committed.
      changes.set(
        id,
        record.row.position <= position(through) ? { kind: 'recovering', item: record.current.item } : null,
      );
    }
    active = owner;
    publish(snapshot.state, changes, () =>
      cover(
        baseline,
        frontier,
        snapshot.state.tail_closed ? baseline : undefined,
        snapshot.state.tail_elapsed_ms,
      ),
    );

    let requested: HistoryRequest | undefined;
    const needsHistory = () => through !== null && position(covered) < position(through);
    // Pass this same request object back with the reply to prove watch ownership.
    const historyRequest = (): HistoryRequest | undefined =>
      active === owner && through !== null && needsHistory()
        ? (requested ??= { ...scope, ...(covered === null ? {} : { after: covered }), through })
        : undefined;
    let previousEdge: HistoryRequest | undefined;
    let requestedOlder: HistoryRequest | undefined;
    const olderRequest = () => {
      if (active !== owner) return;
      const edge = older();
      if (edge !== previousEdge) {
        previousEdge = edge;
        requestedOlder = edge && { ...edge };
      }
      return requestedOlder;
    };

    function installHistory(request: HistoryRequest, page: SessionHistory) {
      const prepend = request.before !== undefined;
      if (request !== (prepend ? olderRequest() : historyRequest())) return 'ignored';
      const cut = position(request.through);
      const before = prepend ? position(request.before!) : undefined;
      const after = position(request.after ?? null);
      const invalid = () => new Error('Invalid session history page');
      if (page.through !== request.through || !page.items.length) throw invalid();
      const changes: Changes = new Map();
      const seen = new Set<string>();
      const boundaryPositions = new Set<string>();
      let last = after;
      for (const item of page.items) {
        const at = position(item.position);
        const prior = items.get(item.id);
        if (
          at <= last ||
          at > cut ||
          (before !== undefined && at >= before) ||
          seen.has(item.id) ||
          (prior &&
            (prior.row.position !== at ||
              prior.current.kind === 'live' ||
              prior.current.item.kind !== item.kind))
        )
          throw invalid();
        seen.add(item.id);
        if (item.break_before) boundaryPositions.add(item.position);
        last = at;
        if (prior?.current.kind !== 'committed') changes.set(item.id, { kind: 'committed', item });
      }
      const boundaries = page.elapsed_before?.map(([at, ms]) => {
        if (!boundaryPositions.has(at) || !Number.isSafeInteger(ms) || ms < 0) throw invalid();
        return [position(at), ms] as const;
      });
      const forward = request.after !== undefined;
      if (!prepend) {
        if (forward ? page.more === (last === cut) : last !== cut) throw invalid();
        for (const [id, record] of items) {
          if (record.current.kind === 'recovering' && record.row.position <= last && !changes.has(id))
            changes.set(id, null);
        }
      }
      const next = latest!;
      if (!prepend) {
        // Only fixed-cut forward completion joins to the live commits since open.
        covered = forward && page.more ? last.toString() : next.history_head;
        requested = undefined;
      }
      const first = page.items[0].position;
      publish(next, changes, () => {
        if (!forward) setOlder(page.more ? { ...scope, through: request.through, before: first } : undefined);
        cover(forward ? after : page.more ? position(first) : 0n, before ?? last);
        if (boundaries?.length)
          setCoverage((current) => ({
            ...current,
            elapsedBefore: new Map([...(current.elapsedBefore ?? []), ...boundaries]),
          }));
      });
      return 'applied';
    }

    function apply(frame: SessionBatch): BatchResult {
      if (active !== owner || frame.watch_id !== snapshot.watch_id) return 'ignored';
      const reopen = () => {
        active = undefined;
        return 'reopen' as const;
      };
      if (!/^\d+$/.test(frame.seq)) return reopen();
      const incoming = BigInt(frame.seq);
      if (incoming <= seq) return 'ignored';
      if (incoming !== seq + 1n) return reopen();
      let next = latest!;
      let tailChanged = false;
      let elapsed: number | undefined;
      const changes: Changes = new Map();
      const current = (id: string) => changes.get(id) ?? items.get(id)?.current;
      for (const event of frame.events) {
        switch (event.type) {
          case 'reasoning.started':
          case 'tool.started':
          case 'summary.started':
          case 'message.started':
          case 'message.updated': {
            const previous = current(event.item.id);
            if (
              event.type !== 'message.updated'
                ? previous
                : previous?.kind !== 'live' ||
                  previous.item.kind !== 'message' ||
                  previous.item.position !== event.item.position
            )
              return reopen();
            changes.set(event.item.id, { kind: 'live', item: event.item });
            break;
          }
          case 'reasoning.progress': {
            const previous = current(event.item_id);
            if (previous?.kind !== 'live' || previous.item.kind !== 'reasoning') return reopen();
            const { preview, elapsed_seconds } = event;
            changes.set(event.item_id, {
              kind: 'live',
              item: { ...previous.item, preview, elapsed_seconds },
            });
            break;
          }
          case 'tool.progress': {
            const previous = current(event.item_id);
            if (previous?.kind !== 'live' || previous.item.kind !== 'tool') return reopen();
            const { phase, preview } = event;
            changes.set(event.item_id, {
              kind: 'live',
              item: { ...previous.item, phase, preview },
            });
            break;
          }
          case 'message.delta': {
            const previous = current(event.item_id);
            if (
              previous?.kind !== 'live' ||
              previous.item.kind !== 'message' ||
              previous.item.open_text[0] !== event.index ||
              event.index !== 0
            )
              return reopen();
            const [slot] = previous.item.content;
            const bytes = draftBytes.get(previous.item) ?? utf8.encode(slot.text).length;
            if (slot.truncated || bytes !== event.from_bytes) return reopen();
            const item: LiveMessage = {
              ...previous.item,
              content: [{ ...slot, text: slot.text + event.delta }],
            };
            draftBytes.set(item, bytes + utf8.encode(event.delta).length);
            changes.set(item.id, { kind: 'live', item });
            break;
          }
          case 'message.added':
          case 'message.ended':
          case 'reasoning.ended':
          case 'tool.ended':
          case 'summary.ended':
          case 'context.added':
          case 'error.added': {
            const previous = current(event.item.id);
            if (
              (next.history_head !== null && BigInt(event.item.position) <= BigInt(next.history_head)) ||
              (previous &&
                ((event.type !== 'message.ended' &&
                  event.type !== 'reasoning.ended' &&
                  event.type !== 'tool.ended' &&
                  event.type !== 'summary.ended') ||
                  previous.item.kind !== event.item.kind ||
                  previous.kind !== 'live' ||
                  previous.item.position !== event.item.position))
            )
              return reopen();
            changes.set(event.item.id, { kind: 'committed', item: event.item });
            next = { ...next, history_head: event.item.position };
            break;
          }
          case 'queue.updated':
            next = { ...next, queue: event.queue };
            break;
          case 'members.updated':
            next = { ...next, members: event.members };
            break;
          case 'tasks.updated':
            next = { ...next, tasks: event.tasks };
            break;
          case 'execution.updated':
            next = {
              ...next,
              execution_id: event.execution_id,
              held_input_ids: event.held_input_ids,
              retry: event.retry,
            };
            break;
          case 'session.updated':
            if (!scoped(event.session)) return reopen();
            next = { ...next, session: event.session, revision: event.revision };
            break;
          case 'execution.elapsed':
            if (!Number.isSafeInteger(event.elapsed_ms) || event.elapsed_ms < 0) return reopen();
            elapsed = event.elapsed_ms;
            break;
          case 'tail.updated':
            next = { ...next, tail_closed: event.closed, tail_elapsed_ms: undefined };
            tailChanged = true;
            break;
          default:
            return reopen();
        }
      }
      const closedTail = tailChanged && next.tail_closed ? position(next.history_head) : undefined;
      if (elapsed !== undefined && closedTail === undefined) return reopen();
      seq = incoming;
      if (!needsHistory()) covered = next.history_head;
      const oldFrontier = frontier;
      for (const value of changes.values()) {
        if (value && position(value.item.position) > frontier) frontier = position(value.item.position);
      }
      publish(
        next,
        changes,
        oldFrontier < frontier || closedTail !== undefined
          ? () => cover(baseline, frontier, closedTail, elapsed)
          : undefined,
      );
      return 'applied';
    }
    return { apply, historyRequest, olderRequest, installHistory };
  }
  function parentTool(id: string) {
    // Subscribe to history prepends as well as progress on the parent itself.
    rows();
    const item = items.get(id)?.row.value().item;
    if (item && (item.kind !== 'tool' || item.parent_tool_id !== undefined))
      throw new Error('Invalid parent tool');
    return item;
  }
  return { rows, coverage, state, older, installSnapshot, parentTool };
}
