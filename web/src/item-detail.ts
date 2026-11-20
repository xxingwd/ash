import { createEffect, createMemo, createSignal, onCleanup } from 'solid-js';
import { conversation, facts, itemContent } from './store';
import { subscriptions } from './subscriptions';

/** Visible readers share one Item detail lease, with explicit retry after read failures. */
export function createItemDetail(props: {
  observed: string;
  sessionId: string;
  itemId: string;
  needed: () => boolean;
}) {
  const [error, setError] = createSignal('');
  const [loading, setLoading] = createSignal(false);
  const [attempt, setAttempt] = createSignal(0);
  const demand = facts.reader();
  // A confirmed detail may be displayed while the new observation proves the
  // enclosing Turn. The fixed hold belongs only to this expanded reader.
  const detail = createMemo(() => {
    conversation.version();
    itemContent.version();
    return facts.details.get(props.itemId);
  });
  const displayedConfirmed = createMemo(() => props.needed() && detail()?.durability === 'confirmed');
  createEffect(() => {
    if (displayedConfirmed()) onCleanup(facts.retainFixedDetail(props.itemId));
  });
  const recovering = createMemo(() => {
    conversation.version();
    return facts.historyRecovering(props.observed);
  });
  createEffect(() => {
    attempt();
    if (!props.needed() || !subscriptions.identity(props.observed) || recovering()) return;
    demand.use(props.sessionId, [props.itemId]);
    const lease = subscriptions.retainDetail(props.observed, props.sessionId, props.itemId);
    let current = true;
    setError('');
    setLoading(true);
    void lease
      .load()
      .catch((failure) => {
        if (current) setError(failure instanceof Error ? failure.message : String(failure));
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    onCleanup(() => {
      current = false;
      lease.release();
      demand.use(props.sessionId, []);
    });
  });
  onCleanup(demand.release);
  return {
    body: () => detail()?.body,
    error,
    loading,
    retry: () => setAttempt((value) => value + 1),
  };
}
