import { createEffect, onCleanup } from 'solid-js';
import { AgentPanel } from './agent-panel';
import { subscriptions } from '../subscriptions';
import { setNotice } from '../overlays';
import type { PanelSpec } from '../panels';
export function AgentPlugin(props: {
  source: Extract<PanelSpec, { kind: 'agent' }>['source'];
  active: boolean;
}) {
  createEffect(() => {
    const source = props.source;
    if (!props.active || source.mode !== 'bound') return;
    const observation = subscriptions.retain({ kind: 'session', session_id: source.agentId });
    void observation.ready.catch((error) => setNotice(String(error)));
    onCleanup(observation.release);
  });
  return <AgentPanel sessionId={props.source.mode === 'bound' ? props.source.agentId : undefined} />;
}
