import { createEffect, createMemo, createSignal, onCleanup, onMount } from 'solid-js';
import { bindSession } from '../session-client';
import type { SessionWorkspace } from '../session-workspace';
import type { SessionSummary, SessionState } from '../session-wire';
import { memberTree } from '../members';
import { RpcError } from '../rpc-client';
import { ObservedAgentOverview } from './observed-agent-overview';

/** The pinned tab owns exactly one visible observation, unless the route already owns it. */
export function PinnedAgentOverview(props: {
  source: SessionWorkspace;
  id: string;
  active: boolean;
  select: (id: string) => void;
  pin: (id: string, name: string) => void;
}) {
  const source = props.source;
  const rpc = source.rpc;
  const [pageVisible, setPageVisible] = createSignal(!document.hidden);
  onMount(() => {
    const update = () => setPageVisible(!document.hidden);
    document.addEventListener('visibilitychange', update);
    onCleanup(() => document.removeEventListener('visibilitychange', update));
  });
  const active = () => props.active && pageVisible();
  const shared = () => source.sessionId() === props.id;
  const [retry, setRetry] = createSignal(0);
  const [binding, setBinding] = createSignal<ReturnType<typeof bindSession>>();
  const [cached, setCached] = createSignal<SessionState>();
  const [error, setError] = createSignal('');
  const [loading, setLoading] = createSignal(false);
  const [resuming, setResuming] = createSignal(false);
  let instance: string | undefined;
  createEffect(() => {
    const epoch = rpc.identity();
    const show = active();
    const reuse = shared();
    retry();
    if (epoch !== undefined && instance !== rpc.instanceId) {
      instance = rpc.instanceId;
      setCached(undefined);
    }
    if (!show || reuse || epoch === undefined) return;
    setError('');
    setLoading(true);
    let current = true;
    let owned: ReturnType<typeof bindSession> | undefined;
    const valid = () => current && rpc.identity() === epoch;
    onCleanup(() => {
      current = false;
      owned?.dispose();
      setBinding(undefined);
      setLoading(false);
    });
    void (async () => {
      try {
        const summary = await rpc.call<SessionSummary>('session/read', { session_id: props.id });
        if (!valid()) return;
        if (summary.id !== props.id) throw new RpcError('固定面板会话不匹配', 'Conflict');
        owned = bindSession(
          rpc,
          { session_id: props.id, branch_id: summary.selected_branch_id },
          { history: false },
        );
        setBinding(owned);
        await owned.open();
      } catch (issue) {
        if (valid()) fail(issue);
      } finally {
        if (valid()) setLoading(false);
      }
    })();
  });
  function fail(issue: unknown) {
    if (issue instanceof RpcError && (issue.kind === 'NotFound' || issue.kind === 'Forbidden'))
      setCached(undefined);
    setError(issue instanceof Error ? issue.message : String(issue));
  }
  const detail = () => (shared() ? source.detail() : binding()?.state());
  createEffect(() => {
    const issue = binding()?.fault();
    if (issue) {
      fail(issue);
      return;
    }
    const state = detail();
    if (state?.session.id === props.id) setCached(state);
  });
  createEffect(() => {
    if (shared()) setError('');
  });
  const state = () => {
    if (error() && !cached()) return;
    const current = detail();
    return current?.session.id === props.id ? current : cached();
  };
  const tree = createMemo(() => {
    const current = state();
    if (!current) return;
    const tree = memberTree(current.session, current.members);
    return tree.byId.size > 1 ? tree : undefined;
  });
  const ready = () =>
    active() && (shared() ? source.detailReady() : !!binding()?.ready()) && !loading() && !error();
  async function resume() {
    const current = state();
    if (!ready() || resuming() || !current || current.session.status !== 'idle' || !current.session.queued)
      return;
    setResuming(true);
    try {
      await rpc.call<null>('session/resume', { root_id: current.session.root_id });
    } catch (issue) {
      fail(issue);
    } finally {
      setResuming(false);
    }
  }
  const refresh = async () => {
    if (shared()) await source.connect();
    else setRetry((n) => n + 1);
  };
  return (
    <ObservedAgentOverview
      session={() => state()?.session}
      sessionId={() => props.id}
      tree={tree}
      tasks={() => state()?.tasks}
      select={props.select}
      pin={props.pin}
      refresh={refresh}
      refreshing={() => (shared() ? source.connecting() : loading())}
      resume={() =>
        shared()
          ? source.resumeQueue()
          : source
                .projects()
                .some((project) => project.id === state()?.session.project_id && !project.archived)
            ? { disabled: !ready() || resuming(), run: () => void resume() }
            : undefined
      }
      error={error}
    />
  );
}
