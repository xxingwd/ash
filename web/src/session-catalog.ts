import { batch, createSignal, getListener, type Signal } from 'solid-js';
import { catalogSessionOrder, type BoardSession } from './board';
import { RpcClient, RpcError } from './rpc-client';
import type { CatalogBatch, CatalogSnapshot, SessionClosed, SessionSummary } from './session-wire';

/** Compare one bounded DTO, including nested previews/usage, independent of JSON key order. */
function sameRecord(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
  const left = a as Record<string, unknown>;
  const right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  return (
    keys.length === Object.keys(right).length &&
    keys.every((key) => Object.hasOwn(right, key) && sameRecord(left[key], right[key]))
  );
}

function reconcile<T>(previous: readonly T[], next: readonly T[], key: (row: T) => string): readonly T[] {
  if (previous === next) return previous;
  const known = new Map(previous.map((row) => [key(row), row]));
  const rows = next.map((row) => {
    const old = known.get(key(row));
    return old && sameRecord(old, row) ? old : row;
  });
  return rows.length === previous.length && rows.every((row, index) => row === previous[index])
    ? previous
    : rows;
}

/** Parent and child membership come from the same committed catalog cut. */
function catalogChildren(sessions: readonly SessionSummary[]): ReadonlyMap<string, readonly string[]> {
  const children = new Map<string, string[]>();
  for (const { id, parent_id: parent, archived } of sessions) {
    if (parent === null || archived) continue;
    const siblings = children.get(parent);
    if (siblings) siblings.push(id);
    else children.set(parent, [id]);
  }
  for (const siblings of children.values()) siblings.sort();
  return children;
}

/** One owner per app, independent of the current conversation route. */
export function bindCatalog(
  rpc: RpcClient,
  changed?: (previous: SessionSummary, next: SessionSummary) => void,
) {
  const byId = new Map<string, SessionSummary>();
  type Header = Omit<CatalogSnapshot, 'sessions'>;
  const [record, setRecord] = createSignal<Header>();
  const snapshot = () => (available() ? record() : undefined);
  // Keep one index. Only observed rows need their own invalidation signal.
  const observed = new Map<string, Signal<void>>();
  const [owner, setOwner] = createSignal<string | undefined>(undefined, { equals: false });
  const [order, publishDirectory] = createSignal<void>(undefined, { equals: false });
  const [labels, publishLabels] = createSignal<void>(undefined, { equals: false });
  const [activity, publishActivity] = createSignal<void>(undefined, { equals: false });
  function available() {
    const instance = owner();
    return rpc.identity() === undefined || instance === rpc.instanceId;
  }
  function session(id: string) {
    if (!available()) return;
    const row = byId.get(id);
    if (!row) labels();
    else if (getListener()) {
      let signal = observed.get(id);
      if (!signal) {
        signal = createSignal<void>(undefined, { equals: false });
        observed.set(id, signal);
      }
      signal[0]();
    }
    return row;
  }
  let all: readonly SessionSummary[] | undefined;
  const rows = () => (all ??= [...byId.values()]);
  const sessions = () => (snapshot() ? rows() : []);
  function install({ sessions: incoming, ...next }: CatalogSnapshot) {
    const prior = snapshot();
    const installed = prior ? reconcile(rows(), incoming, (row) => row.id) : incoming;
    byId.clear();
    for (const row of installed) byId.set(row.id, row);
    all = installed;
    setRecord(
      prior
        ? {
            ...next,
            projects: reconcile(prior.projects, next.projects, (row) => row.id),
            bots: reconcile(prior.bots, next.bots, (row) => row.session.id),
          }
        : next,
    );
    observed.clear();
    setOwner(rpc.instanceId);
  }
  const [botVersion, bumpBots] = createSignal(0);
  const [scheduleVersions, setScheduleVersions] = createSignal<ReadonlyMap<string, string>>(new Map());
  const [openingVersion, bumpOpening] = createSignal(0);
  const [archiveVersion, bumpArchives] = createSignal(0);
  const [failure, fail] = createSignal<Error>();
  const [epoch, setEpoch] = createSignal<number>();
  let opening: Promise<CatalogSnapshot> | undefined;
  let generation: number | undefined;
  const ready = () => epoch() !== undefined && epoch() === rpc.identity();
  const stop = rpc.listenNotifications((method, params) => {
    const current = snapshot();
    if (!ready() || !current) return;
    if (method === 'watch.closed' && (params as SessionClosed).watch_id === current.watch_id) {
      generation = undefined;
      batch(() => {
        setEpoch(undefined);
        fail(new RpcError('目录观察已关闭', (params as SessionClosed).reason));
      });
    }
    if (method !== 'watch.events') return;
    const frame = params as CatalogBatch;
    if (frame.watch_id !== current.watch_id || BigInt(frame.seq) <= BigInt(current.seq)) return;
    if (BigInt(frame.seq) !== BigInt(current.seq) + 1n) {
      generation = undefined;
      batch(() => {
        setEpoch(undefined);
        fail(new RpcError('目录事件不连续，正在重新读取目录', 'Conflict'));
      });
      void rpc.call('watch/close', { watch_id: current.watch_id }).catch(() => {});
      return;
    }
    let projects = current.projects;
    const previous = new Map<string, SessionSummary | undefined>();
    let bots: Map<string, CatalogSnapshot['bots'][number]> | undefined;
    const scheduleIds = new Set<string>();
    let botsChanged = false;
    let archivesChanged = false;
    for (const event of frame.events) {
      switch (event.type) {
        case 'bot_sessions.updated':
          bots ??= new Map(current.bots.map((row) => [row.session.id, row]));
          for (const id of event.removed) bots.delete(id);
          for (const row of event.sessions) bots.set(row.session.id, row);
          break;
        case 'bots.updated':
          botsChanged = true;
          break;
        case 'schedules.updated':
          scheduleIds.add(event.bot_id);
          break;
        case 'archives.invalidated':
          archivesChanged = true;
          break;
        case 'projects.updated':
          projects = event.projects;
          break;
        case 'sessions.updated':
          for (const id of event.removed) {
            if (!previous.has(id)) previous.set(id, byId.get(id));
            byId.delete(id);
          }
          for (const row of event.sessions) {
            if (!previous.has(row.id)) previous.set(row.id, byId.get(row.id));
            const old = previous.get(row.id);
            byId.set(row.id, old && sameRecord(old, row) ? old : row);
          }
          break;
      }
    }
    batch(() => {
      const next = {
        ...current,
        seq: frame.seq,
        projects: reconcile(current.projects, projects, (row) => row.id),
        bots: bots ? reconcile(current.bots, [...bots.values()], (row) => row.session.id) : current.bots,
      };
      setRecord(next);
      for (const [id, old] of previous) {
        const row = byId.get(id);
        if (old === row) continue;
        all = undefined;
        observed.get(id)?.[1]();
        if (!row) observed.delete(id);
        const membership = !old || !row || old.project_id !== row.project_id || old.archived !== row.archived;
        if (membership || old.title !== row.title || old.name !== row.name) publishLabels();
        if (
          membership ||
          old.parent_id !== row.parent_id ||
          old.updated_at !== row.updated_at ||
          old.status !== row.status ||
          old.active_started_at !== row.active_started_at
        )
          publishDirectory();
        if (old && row) {
          if (!sameRecord(old.current_step, row.current_step)) publishActivity();
          changed?.(old, row);
        }
      }
      if (archivesChanged) bumpArchives((n) => n + 1);
      if (botsChanged) bumpBots((n) => n + 1);
      if (scheduleIds.size)
        setScheduleVersions((previous) => {
          const next = new Map(previous);
          for (const id of scheduleIds) next.set(id, frame.seq);
          return next;
        });
    });
  });
  function open() {
    const identity = rpc.identity();
    if (identity === undefined) throw new RpcError('连接尚未就绪');
    if (generation === identity) return opening!;
    generation = identity;
    fail(undefined);
    return (opening = rpc
      .call<CatalogSnapshot>('watch/open', { kind: 'catalog' }, (next) => {
        if (rpc.identity() !== identity) return;
        if (!Array.isArray(next.bots)) {
          void rpc.call('watch/close', { watch_id: next.watch_id }).catch(() => {});
          throw new RpcError('目录协议版本不匹配，请同步更新 Web 与后端', 'ProtocolMismatch');
        }
        batch(() => {
          install(next);
          bumpArchives((n) => n + 1);
          bumpOpening((n) => n + 1);
          bumpBots((n) => n + 1);
          setScheduleVersions(new Map());
          setEpoch(identity);
        });
      })
      .catch((error: Error) => {
        if (rpc.identity() === identity) {
          generation = undefined;
          fail(error);
        }
        throw error;
      }));
  }
  return {
    snapshot,
    sessions,
    session,
    sessionLabels: (): readonly Pick<
      SessionSummary,
      'id' | 'project_id' | 'archived' | 'name' | 'title' | 'worktree'
    >[] => {
      labels();
      return available() ? rows() : [];
    },
    boardSessions: (): readonly BoardSession[] => {
      order();
      labels();
      activity();
      return available() ? rows() : [];
    },
    directory: () => {
      order();
      const list = available() ? rows() : [];
      const roots = list.filter((row) => !row.archived && !row.parent_id).sort(catalogSessionOrder);
      return {
        roots: roots as readonly Pick<SessionSummary, 'id' | 'project_id' | 'status' | 'active_started_at'>[],
        children: catalogChildren(list),
      };
    },
    open,
    ready,
    failure,
    dispose: stop,
    archiveVersion: () => (ready() ? archiveVersion() : undefined),
    botVersion: () => (ready() ? botVersion() : undefined),
    scheduleVersion: (id: string) =>
      ready() ? `${openingVersion()}:${scheduleVersions().get(id) ?? '0'}` : undefined,
  };
}
