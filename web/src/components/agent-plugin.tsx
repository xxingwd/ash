import { createEffect, createMemo, createSignal, onCleanup, Show } from 'solid-js';
import { api } from '../api';
import { actions } from '../actions';
import { agents, messages, ui, cachedViews } from '../store';
import { openPanel, type PanelSpec } from '../panels';
import type { Agent, SessionView } from '../types';
import { AgentPanel } from './agent-panel';
import { Spinner } from './icon';

type Source = Extract<PanelSpec, { kind: 'agent' }>['source'];
export function AgentPlugin(props: { source: Source; active: boolean }) {
  return (
    <Show
      when={props.source.mode === 'bound' ? props.source : undefined}
      keyed
      fallback={<CurrentAgentPanel />}
    >
      {(source) => <BoundAgentPanel source={source} active={props.active} />}
    </Show>
  );
}
function openAgent(sessionId: string, agent: Agent) {
  openPanel({ kind: 'agent', source: { mode: 'bound', sessionId, agentId: agent.id, name: agent.name } });
}
function CurrentAgentPanel() {
  const revision = () => agents.version() + messages.version();
  const view = () => {
    agents.version();
    return ui.view;
  };
  return (
    <AgentPanel
      fixed
      view={view()}
      transcript={(() => {
        messages.version();
        return ui.transcript;
      })()}
      pending={(() => {
        messages.version();
        return ui.pending;
      })()}
      revision={revision()}
      refresh={() => actions.refreshStatus()}
      jumpToTurn={(id) => actions.jumpToTurn(id)}
      openAgent={(agent) => {
        const parent = view();
        if (parent) openAgent(parent.id, agent);
      }}
    />
  );
}
function BoundAgentPanel(props: { source: Extract<Source, { mode: 'bound' }>; active: boolean }) {
  const [view, setView] = createSignal<SessionView | null>(cachedViews.get(props.source.sessionId) ?? null);
  const [error, setError] = createSignal('');
  let controller: AbortController | undefined;
  const refresh = async () => {
    controller?.abort();
    const request = new AbortController();
    controller = request;
    try {
      const data = await api<SessionView>(
        `/api/sessions/${encodeURIComponent(props.source.sessionId)}/view`,
        { signal: request.signal },
      );
      if (!request.signal.aborted) {
        setView(data);
        setError('');
      }
    } catch (cause) {
      if (!request.signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  createEffect(() => {
    if (!props.active) return;
    void refresh();
    const interval = setInterval(() => void refresh(), 2000);
    onCleanup(() => {
      clearInterval(interval);
      controller?.abort();
    });
  });
  onCleanup(() => controller?.abort());
  const child = createMemo(() =>
    view()?.collaboration?.agents.find((agent) => agent.id === props.source.agentId),
  );
  const root = () => props.source.agentId === props.source.sessionId;
  return (
    <>
      <Show when={error()}>
        <p class="resource-error" role="alert">
          {error()}
        </p>
      </Show>
      <Show
        when={view()}
        fallback={
          <Show when={!error()}>
            <p class="resource-empty">
              <Spinner /> 正在读取 Agent…
            </p>
          </Show>
        }
      >
        <Show when={root() || child()} fallback={<p class="resource-empty">此 Agent 已不在会话中。</p>}>
          <AgentPanel
            view={root() ? view() : null}
            agent={root() ? undefined : child()}
            refresh={() => void refresh()}
            openAgent={root() ? (agent) => openAgent(props.source.sessionId, agent) : undefined}
          />
        </Show>
      </Show>
    </>
  );
}
