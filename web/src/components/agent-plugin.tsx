import { createMemo, createEffect, onCleanup } from 'solid-js';
import { AgentPanel } from './agent-panel';
import { agents, facts } from '../store';
import { subscriptions } from '../subscriptions';
import { setNotice } from '../overlays';

export function AgentPlugin(props: { sessionId: string; active: boolean }) {
  const exists = createMemo(() => {
    agents.version();
    return facts.sessions.has(props.sessionId);
  });
  createEffect(() => {
    if (!props.active || !exists()) return;
    const observation = subscriptions.retain({ kind: 'session', session_id: props.sessionId });
    let disposed = false;
    void observation.ready.catch((error) => {
      if (!disposed) setNotice(String(error));
    });
    onCleanup(() => {
      disposed = true;
      observation.release();
    });
  });
  return <AgentPanel sessionId={props.sessionId} />;
}
