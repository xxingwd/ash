import { createEffect, createMemo, createSignal, onCleanup, untrack } from 'solid-js';
import { conversation, facts } from './store';
import { subscriptions } from './subscriptions';

/** A mounted reader owns demand and errors, not the lifetime of confirmed detail. */
export function createItemDetail(props: {
  observed: string;
  sessionId: string;
  itemId: string;
  needed: () => boolean;
}) {
  const [error, setError] = createSignal('');
  const [pending, setPending] = createSignal(false);
  const [attempt, setAttempt] = createSignal(0);
  const demand = facts.reader();
  const branch = createMemo(() => {
    conversation.version();
    return facts.sessions.get(props.sessionId)?.selected_branch_id;
  });
  const scope = createMemo(() => {
    conversation.version();
    return facts.content(props.sessionId).branchScope;
  });
  const detail = createMemo(() => {
    const target = branch();
    return target ? facts.content(props.sessionId).details.get(target, props.itemId) : undefined;
  });
  const needed = createMemo(() => props.needed());
  const recovering = createMemo(() => {
    conversation.version();
    return facts.existingContent(props.observed)?.historyRecovering();
  });
  const identity = createMemo(() => subscriptions.identity(props.observed));
  const observedScope = createMemo(() => {
    conversation.version();
    return facts.existingContent(props.observed)?.sessionScope;
  });
  createEffect(() => {
    attempt();
    observedScope();
    scope();
    if (!needed() || !identity() || recovering()) {
      setPending(false);
      setError('');
      return;
    }
    demand.use(props.observed, [props.itemId]);
    const reader = subscriptions.retainDetail(props.observed, props.sessionId, props.itemId);
    let current = true;
    setError('');
    setPending(true);
    void untrack(reader.load)
      .catch((failure) => {
        if (current) setError(failure instanceof Error ? failure.message : String(failure));
      })
      .finally(() => {
        if (current) setPending(false);
      });
    onCleanup(() => {
      current = false;
      reader.release();
      demand.use(props.observed, []);
    });
  });
  onCleanup(demand.release);
  return {
    body: () => detail()?.body,
    error,
    loading: () => pending() && !detail(),
    retry: () => setAttempt((value) => value + 1),
  };
}
