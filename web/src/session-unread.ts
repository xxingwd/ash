import { createEffect, createSignal, on, onCleanup, onMount } from 'solid-js';
import type { SessionWorkspace } from './session-workspace';
import type { SessionSummary } from './session-wire';

function visible(id: string) {
  if (document.hidden || !document.hasFocus()) return false;
  return [...document.querySelectorAll<HTMLElement>('.conversation-pane')].some(
    (node) =>
      node.dataset.session === id &&
      node.dataset.ready === 'true' &&
      !!node.getClientRects().length &&
      !node.closest('[hidden]') &&
      getComputedStyle(node).visibility === 'visible',
  );
}

/** A receipt is an observed completion, not a property of a historical result. */
function completed(previous: SessionSummary | undefined, next: SessionSummary) {
  return (
    !!previous?.active_started_at &&
    previous.status !== 'idle' &&
    next.status === 'idle' &&
    !!next.last_result &&
    previous.selected_branch_id === next.selected_branch_id &&
    previous.current_step?.body.kind !== 'summary'
  );
}

export function createUnread(workspace: SessionWorkspace) {
  const [ids, setIds] = createSignal<ReadonlySet<string>>(new Set());
  let previous: ReadonlyMap<string, SessionSummary> | undefined;
  let instance: string | undefined;
  let epoch: number | undefined;
  createEffect(
    on(
      [workspace.ready, workspace.sessions, workspace.botFacts, () => workspace.rpc.identity()],
      ([ready, sessions, bots, identity]) => {
        const rows = [...sessions, ...bots.map((row) => row.session)];
        if (!ready) {
          previous = undefined;
          return;
        }
        if (instance !== workspace.rpc.instanceId) {
          instance = workspace.rpc.instanceId;
          setIds(new Set<string>());
        }
        const next = new Map(rows.map((row) => [row.id, row]));
        const pending = new Set(ids());
        for (const id of pending) if (!next.has(id)) pending.delete(id);
        if (previous && epoch === identity)
          for (const row of rows)
            if (!row.archived && completed(previous.get(row.id), row) && !visible(row.id))
              pending.add(row.id);
        previous = next;
        epoch = identity;
        setIds(pending);
      },
    ),
  );
  let frame = 0;
  const check = () => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const id = workspace.sessionId();
      if (id && ids().has(id) && visible(id))
        setIds((prior) => {
          const next = new Set(prior);
          next.delete(id);
          return next;
        });
    });
  };
  createEffect(on([workspace.sessionId, workspace.detailReady, ids], check));
  onMount(() => {
    const observer = new MutationObserver(check);
    observer.observe(document.body, {
      subtree: true,
      attributes: true,
      attributeFilter: ['hidden', 'data-ready', 'data-state'],
    });
    window.addEventListener('focus', check);
    window.addEventListener('resize', check);
    document.addEventListener('visibilitychange', check);
    onCleanup(() => {
      observer.disconnect();
      window.removeEventListener('focus', check);
      window.removeEventListener('resize', check);
      document.removeEventListener('visibilitychange', check);
      cancelAnimationFrame(frame);
    });
  });
  return (id: string) => ids().has(id);
}
