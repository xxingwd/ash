import { createEffect, createMemo, createSignal, onCleanup, untrack } from 'solid-js';
import type { DebugState } from './debug-state';
import { rpc } from './rpc';
import { agents, facts } from './store';
import { subscriptions } from './subscriptions';

type Position = 'latest' | 'older';
type Request =
  | { kind: 'idle' }
  | { kind: 'loading'; position: Position }
  | { kind: 'failed'; position: Position; error: string };

/** Mounted ownership and IO; completed pages remain with the owning workspace. */
export function createDebugReader(props: { sessionId: string | null; active: boolean; state: DebugState }) {
  const [index, setIndex] = props.state.index;
  const [request, setRequest] = createSignal<Request>({ kind: 'idle' });
  const session = createMemo(() => {
    agents.version();
    return props.sessionId ? facts.sessions.get(props.sessionId) : undefined;
  });
  const exists = createMemo(() => !!session());
  const revision = createMemo(() => session()?.revision);
  const branchId = createMemo(() =>
    props.state.scope[0]() === 'branch' ? (session()?.selected_branch_id ?? null) : null,
  );
  const target = createMemo(
    () => {
      const id = props.sessionId;
      const observation = id ? subscriptions.identity(id) : undefined;
      return props.active && exists() && id && observation
        ? { sessionId: id, branchId: branchId(), observation, instance: rpc.instanceId }
        : undefined;
    },
    undefined,
    {
      equals: (a, b) =>
        a?.sessionId === b?.sessionId &&
        a?.branchId === b?.branchId &&
        a?.observation === b?.observation &&
        a?.instance === b?.instance,
    },
  );
  const demand = facts.reader();
  createEffect(() => {
    const current = index();
    if (props.active && current) demand.use(current.sessionId, [...current.entries.keys()]);
  });
  let disposed = false;
  onCleanup(() => {
    disposed = true;
    demand.release();
  });
  let observe: (() => void) | undefined;
  createEffect(() => {
    const id = props.sessionId;
    if (!props.active || !id || !exists()) return;
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    let released = false;
    const ensure = (retry = false) => {
      setRequest({ kind: 'loading', position: 'latest' });
      if (retry) subscriptions.retrySession(id);
      void observation.ready.catch((error) => {
        if (!released) setRequest({ kind: 'failed', position: 'latest', error: String(error) });
      });
    };
    observe = () => ensure(true);
    ensure();
    onCleanup(() => {
      released = true;
      observe = undefined;
      observation.release();
    });
  });
  const load = async (position: Position) => {
    const current = target();
    if (request().kind === 'loading') return;
    if (!current) {
      observe?.();
      return;
    }
    const previous = index();
    if (position === 'older' && !previous?.before) return;
    const pending: Request = { kind: 'loading', position };
    const version = revision()!;
    setRequest(pending);
    const valid = () => !disposed && target() === current && request() === pending;
    try {
      const previousMatches =
        previous?.sessionId === current.sessionId &&
        previous.branchId === current.branchId &&
        previous.instance === current.instance;
      const old = previousMatches ? previous.entries : new Map();
      const entries = new Map(position === 'older' ? old : []);
      let before = position === 'older' ? previous!.before : null;
      let connected = false;
      do {
        const response = await subscriptions.debugTurns(current.sessionId, current.branchId, before);
        if (!valid()) return;
        const page = response.page;
        for (const entry of page.turns) {
          if (old.has(entry.turn.id)) connected = true;
          entries.set(entry.turn.id, entry);
        }
        before = page.before;
      } while (position === 'latest' && old.size > 0 && !connected && before);
      if (position === 'latest' && connected) {
        for (const [id, entry] of old) if (!entries.has(id)) entries.set(id, entry);
        before = previous!.before;
      }
      setIndex({
        ...current,
        observation: position === 'older' ? previous!.observation : current.observation,
        revision: position === 'older' ? previous!.revision : version,
        entries,
        before,
      });
      setRequest({ kind: 'idle' });
    } catch (error) {
      if (valid()) setRequest({ kind: 'failed', position, error: String(error) });
    }
  };
  createEffect(() => {
    const current = target();
    setRequest({ kind: 'idle' });
    if (!current) return;
    untrack(() => {
      const cached = index();
      if (
        cached?.sessionId === current.sessionId &&
        cached.branchId === current.branchId &&
        cached.instance === current.instance
      )
        return;
      setIndex(undefined);
      props.state.position.top = 0;
      void load('latest');
    });
  });
  return {
    index,
    load,
    request,
    changed: () => {
      const cached = index(),
        current = target();
      return (
        !!cached &&
        !!current &&
        (cached.revision !== revision() || cached.observation !== current.observation)
      );
    },
    retry: () => {
      const failed = request();
      if (failed.kind === 'failed') void load(failed.position);
    },
  };
}
