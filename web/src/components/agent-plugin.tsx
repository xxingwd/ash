import { createMemo, createEffect, onCleanup } from 'solid-js';
import { AgentPanel } from './agent-panel';
import { agents, facts, sessionWatched } from '../store';
import { subscriptions } from '../subscriptions';
import { setNotice } from '../overlays';

export function AgentPlugin(props: {
  sessionId: string | null;
  active: boolean;
  showBotInfo?: boolean;
  select?: (id: string) => void;
}) {
  const exists = createMemo(() => {
    agents.version();
    return props.sessionId !== null && facts.sessions.has(props.sessionId);
  });
  createEffect(() => {
    const id = props.sessionId;
    if (!props.active || !exists() || id === null) return;
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    let disposed = false;
    void observation.ready.catch((error) => {
      if (!disposed && !sessionWatched(id) && subscriptions.sessionFailure(id) === error)
        setNotice(String(error));
    });
    onCleanup(() => {
      disposed = true;
      observation.release();
    });
  });
  return <AgentPanel sessionId={props.sessionId} select={props.select} showBotInfo={props.showBotInfo} />;
}
