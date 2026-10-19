import { ResourceHeader } from './resource-header';
import { createMemo, createSignal, For, Show } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { ScrollArea } from './scroll-area';
import { AshLogo } from './brand';
import { Icon, Spinner } from './icon';
import { facts, agents, messages, ui, phaseLabel } from '../store';
import { actions } from '../actions';
import { rpc } from '../rpc';
import { openPanel } from '../panels';
import type { Entry } from '../protocol';
import { inputText } from '../state';
import { Markdown } from './markdown';
import { shortNumber } from '../format';
import { setNotice } from '../overlays';

export function AgentPanel(props: { sessionId?: string }) {
  const session = createMemo(() => {
    agents.version();
    return facts.sessions.get(props.sessionId ?? ui.session ?? '');
  });
  const list = createMemo(() => {
    agents.version();
    const root = session()?.root_id;
    return [...facts.sessions.values()].filter((s) => s.root_id === root).map((s) => s.id);
  });
  const entries = createMemo(() => {
    messages.version();
    agents.version();
    return [...facts.entries.values()]
      .filter(
        (e) =>
          e.body.kind === 'input' &&
          e.body.source.kind === 'agent' &&
          (e.session_id === session()?.id ||
            facts.turns.get(e.body.source.turn_id)?.session_id === session()?.id),
      )
      .map((entry) => entry.id);
  });
  const [resuming, setResuming] = createSignal(false);
  const resume = async () => {
    if (resuming() || !session()) return;
    setResuming(true);
    try {
      await rpc.call('session/resume', { root_id: session()!.root_id });
    } catch (e) {
      setNotice(String(e));
    } finally {
      setResuming(false);
    }
  };
  return (
    <div class="agent-info-panel resource-pane">
      <ResourceHeader
        actions={
          <Button
            class="icon-button"
            aria-label="刷新状态"
            title="刷新状态"
            onClick={() => actions.refreshStatus()}
          >
            <Icon name="refresh" />
          </Button>
        }
      >
        <span class="resource-path">会话概览</span>
      </ResourceHeader>
      <ScrollArea class="agent-info-body resource-scroll" tabIndex={0} aria-label="会话信息">
        <Show
          when={session()}
          fallback={
            <div class="resource-blank">
              <Icon name="workflow" />
              <span>开始会话后，在这里查看执行状态</span>
            </div>
          }
        >
          {(view) => (
            <>
              <div class="agent-overview">
                <span class="agent-identity">
                  <AshLogo />
                  {view().name || 'Ash'}
                </span>
                <span class="agent-phase">
                  <Show when={view().active_turn}>
                    <Spinner />
                  </Show>
                  {phaseLabel(view())}
                </span>
              </div>
              <dl class="agent-metrics">
                <div>
                  <dt>输入 tokens</dt>
                  <dd>{shortNumber(view().usage.input_tokens)}</dd>
                </div>
                <div>
                  <dt>输出 tokens</dt>
                  <dd>{shortNumber(view().usage.output_tokens)}</dd>
                </div>
              </dl>
              <Show when={view().queued > 0}>
                <div class="agent-overview">
                  <span class="empty-copy">{view().queued} 条待执行</span>
                  <Show when={!view().active_turn}>
                    <Button
                      class="icon-button"
                      onClick={resume}
                      disabled={resuming()}
                      aria-label="继续待执行输入"
                      title="继续待执行输入"
                    >
                      <Show when={resuming()} fallback={<Icon name="right" />}>
                        <Spinner />
                      </Show>
                    </Button>
                  </Show>
                </div>
              </Show>
              <Show when={view().last_turn?.result?.kind === 'failed'}>
                <p class="resource-error">上轮执行失败。重试正文会创建新输入。</p>
              </Show>
            </>
          )}
        </Show>
        <Show when={list().length}>
          <section aria-label="Agent 状态">
            <h2 class="agent-section-title">
              协作成员 <span>{list().length}</span>
            </h2>
            <For each={list()}>
              {(id) => {
                const initial = facts.sessions.get(id)!;
                const agent = createMemo(() => {
                  agents.version();
                  return facts.sessions.get(id) ?? initial;
                });
                return (
                  <div class="agent-member">
                    <Button
                      class="agent-row"
                      classList={{ selected: id === session()?.id }}
                      onClick={() => {
                        const project = ui.projects.find((p) => p.id === agent().project_id);
                        if (project) void actions.navigate(project, id);
                      }}
                    >
                      <span>{agent().name}</span>
                      <small>{phaseLabel(agent())}</small>
                    </Button>
                    <Button
                      class="icon-button"
                      title={`固定 ${agent().name} 面板`}
                      aria-label={`固定 ${agent().name} 面板`}
                      onClick={() =>
                        openPanel({
                          kind: 'agent',
                          source: {
                            mode: 'bound',
                            sessionId: agent().root_id,
                            agentId: id,
                            name: agent().name,
                          },
                        })
                      }
                    >
                      <Icon name="panel" />
                    </Button>
                  </div>
                );
              }}
            </For>
          </section>
        </Show>
        <Show when={entries().length}>
          <section aria-label="Agent 消息">
            <h2 class="agent-section-title">协作消息</h2>
            <For each={entries()}>
              {(id) => {
                const initial = facts.entries.get(id)!;
                const entry = createMemo(() => {
                  messages.version();
                  return facts.entries.get(id) ?? initial;
                });
                const body = () => entry().body as Extract<Entry['body'], { kind: 'input' }>;
                const processing = () => body().processing;
                const turnId = () => {
                  const source = body().source;
                  return source.kind === 'agent' ? source.turn_id : undefined;
                };
                const sender = () => {
                  agents.version();
                  return facts.turns.get(turnId() ?? '')?.session_id;
                };
                const name = (id: string | undefined) => {
                  agents.version();
                  return id ? facts.sessions.get(id)?.name || id : turnId() || 'Agent';
                };
                const open = (id: string | undefined) => {
                  const target = id ? facts.sessions.get(id) : undefined;
                  const project = ui.projects.find((p) => p.id === target?.project_id);
                  if (target && project) void actions.navigate(project, target.id);
                };
                return (
                  <div class="agent-message" data-communication={entry().id}>
                    <div>
                      <Button class="step-action" onClick={() => open(sender())}>
                        {name(sender())}
                      </Button>{' '}
                      →{' '}
                      <Button class="step-action" onClick={() => open(entry().session_id)}>
                        {name(entry().session_id)}
                      </Button>
                    </div>
                    <small>
                      {entry().discarded_at
                        ? '已撤回'
                        : body().processing.kind === 'pending'
                          ? '待处理'
                          : body().processing.kind === 'turn'
                            ? '已发起执行'
                            : '已消费'}{' '}
                      · {new Date(entry().created_at).toLocaleString()}
                    </small>
                    <Show when={body().in_reply_to}>
                      <div>
                        <small>回复 {body().in_reply_to}</small>
                      </div>
                    </Show>
                    <Show
                      when={(() => {
                        const value = processing();
                        return value.kind === 'consumed_by' ? value : undefined;
                      })()}
                    >
                      {(value) => (
                        <div>
                          <small>消费于 {value().entry_id}</small>
                        </div>
                      )}
                    </Show>
                    <Markdown text={inputText(body().input)} />
                  </div>
                );
              }}
            </For>
          </section>
        </Show>
      </ScrollArea>
    </div>
  );
}
