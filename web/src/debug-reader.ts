import { createEffect, createMemo, createSignal, onCleanup, untrack } from 'solid-js';
import type { DebugState } from './debug-state';
import type { DebugPage } from './protocol';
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
  let disposed = false;
  onCleanup(() => {
    disposed = true;
  });
  let observe: (() => void) | undefined;
  createEffect(() => {
    const id = props.sessionId;
    if (!props.active || !id || !exists()) return;
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    let released = false;
    const ensure = () => {
      setRequest({ kind: 'loading', position: 'latest' });
      void observation.ready.catch((error) => {
        if (!released) setRequest({ kind: 'failed', position: 'latest', error: String(error) });
      });
    };
    observe = ensure;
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
      const page = await rpc.call<DebugPage>('session/debugMessages', {
        session_id: current.sessionId,
        branch_id: current.branchId,
        before: position === 'older' ? previous!.before : null,
      });
      if (!valid()) return;
      const entries = new Map(position === 'older' ? previous!.entries : []);
      for (const entry of page.messages) entries.set(entry.id, entry);
      setIndex({
        ...current,
        observation: position === 'older' ? previous!.observation : current.observation,
        revision: position === 'older' ? previous!.revision : version,
        entries,
        before: page.before,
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
