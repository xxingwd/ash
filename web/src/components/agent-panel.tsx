import { ScrollArea } from './scroll-area';
import { Separator } from '@kobalte/core/separator';
import { Meter } from '@kobalte/core/meter';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { createMemo, createEffect, createSignal, For, Show, type Accessor } from 'solid-js';
import { phaseLabel, statusLabel } from '../store';
import type { Agent, SessionView, Transcript, Pending, MessageFact } from '../types';
import { inputText, senderName, messageFacts } from '../state';
import { shortNumber } from '../format';
import { Icon } from './icon';

export type AgentPanelProps = {
  view: SessionView | null;
  agent?: Agent;
  transcript?: Transcript;
  pending?: Pending[];
  revision?: number;
  fixed?: boolean;
  refresh: () => void;
  openAgent?: (agent: Agent) => void;
  jumpToTurn?: (id: string) => void;
};
export function AgentPanel(props: AgentPanelProps) {
  const [selectedId, setSelectedId] = createSignal('');
  const [filter, setFilter] = createSignal('all');
  const domId = (name: string) => (props.fixed ? name : undefined);
  const list = createMemo(() => {
    props.revision;
    return props.agent
      ? [props.agent]
      : props.view
        ? [{ ...props.view, name: 'root', profile: '当前会话' }, ...(props.view.collaboration?.agents ?? [])]
        : [];
  });
  createEffect(() => {
    if (!list().some((agent) => agent.id === selectedId())) setSelectedId(list()[0]?.id ?? '');
  });
  const selected = () => list().find((agent) => agent.id === selectedId());
  const view = () => props.view;
  const facts = createMemo(() => {
    props.revision;
    return [
      ...(props.transcript ? messageFacts(props.transcript) : []),
      ...(props.pending ?? []).map((pending) => ({
        id: pending.id,
        message: pending.input,
        status:
          pending.status === 'accepted' ? '已接受' : pending.status === 'uncertain' ? '待确认' : '发送中',
        tool: undefined,
      })),
    ];
  });
  const count = () => facts().length;
  return (
    <div class="agent-info-panel resource-pane">
      <div class="resource-toolbar">
        <span class="resource-path">
          Agent{' '}
          <span class="tab-count" id={domId('agent-count')}>
            {list().length}
          </span>
        </span>
        <Button
          onClick={props.refresh}
          id={domId('refresh-status')}
          class="icon-button"
          type="button"
          aria-label="刷新状态"
          title="刷新状态"
        >
          <Icon name="refresh" />
        </Button>
      </div>
      <ScrollArea class="agent-info-body resource-scroll" tabIndex={0} aria-label="会话信息">
        <section id={domId('agents-panel')} class="agent-view" aria-label="Agent 状态">
          <div class="side-section-heading">
            <span>执行状态</span>
          </div>
          <Activity
            view={props.view}
            transcript={props.transcript}
            revision={props.revision}
            fixed={props.fixed}
          />
          <div id={domId('agent-tree')} class="agent-tree">
            <For
              each={list().map((agent) => agent.id)}
              fallback={<p class="empty-copy">选择会话后查看 Agent 状态。</p>}
            >
              {(id) => {
                const agent = () => list().find((agent) => agent.id === id)!;
                const root = () => id === view()?.id;
                const isSelected = () => id === selectedId();
                return (
                  <Button
                    class="agent-row"
                    classList={{ selected: isSelected() }}
                    type="button"
                    onClick={() => {
                      setSelectedId(id);
                    }}
                    data-agent={id}
                    aria-pressed={isSelected()}
                  >
                    <span class={`agent-avatar ${root() ? 'root' : 'violet'}`}>
                      <Show when={root()} fallback={agent().name.slice(0, 1)}>
                        <Icon name="spark" />
                      </Show>
                    </span>
                    <span class="agent-info">
                      <strong>{agent().name}</strong>
                      <small>
                        {agent().profile}
                        {agent().queued_turns ? ` · ${agent().queued_turns} 条排队` : ''}
                      </small>
                    </span>
                    <span class={`state-badge ${agent().phase ?? ''}`}>{phaseLabel(agent().phase)}</span>
                  </Button>
                );
              }}
            </For>
          </div>
          <div class="agent-detail" id={domId('agent-detail')}>
            <Show when={selected()}>
              {(agent) => (
                <>
                  <dl class="detail-stats">
                    <Show when={agent().id !== view()?.id && agent().queued_turns}>
                      <div>
                        <dt>待执行消息</dt>
                        <dd>{agent().queued_turns}</dd>
                      </div>
                    </Show>
                    <div>
                      <dt>最近结果</dt>
                      <dd>{statusLabel(agent().last_result)}</dd>
                    </div>
                  </dl>
                  <Show when={agent().current_input}>
                    {(input) => (
                      <div class="current-task">
                        <span class="eyebrow">当前输入 · {senderName(input().input)}</span>
                        <div class="prose" data-scroll-key={agent().id}>
                          {inputText(input().input)}
                        </div>
                      </div>
                    )}
                  </Show>
                  <div class="agent-id">
                    <Show when={props.openAgent}>
                      <Button
                        class="copy-button"
                        aria-label="独立查看 Agent 信息"
                        title="独立查看 Agent 信息"
                        onClick={() => props.openAgent?.(agent())}
                      >
                        <Icon name="right" />
                      </Button>
                    </Show>
                    <span title={agent().id}>ID · {agent().id.slice(0, 8)}</span>
                    <Button
                      class="copy-button"
                      type="button"
                      onClick={() => actions.copyText(agent().id)}
                      data-copy-id={agent().id}
                      aria-label="复制 Agent ID"
                    >
                      <Icon name="copy" />
                    </Button>
                  </div>
                </>
              )}
            </Show>
          </div>
          <Show when={!props.agent}>
            <Separator class="side-divider" />
            <div class="side-section-heading">
              <span>会话统计</span>
            </div>
            <dl id={domId('flow-summary')} class="flow-summary">
              <Show
                when={view()}
                fallback={<p class="empty-copy">Agent 执行时，这里会显示进度、队列与工具统计。</p>}
              >
                <div>
                  <dt>已完成轮次</dt>
                  <dd>{view()?.stats.turns ?? 0}</dd>
                </div>
                <div>
                  <dt>已完成工具</dt>
                  <dd>{view()?.stats.completed_tool_calls ?? 0}</dd>
                </div>
                <Show when={view()?.queued_turns}>
                  <div>
                    <dt>待执行消息</dt>
                    <dd>{view()?.queued_turns}</dd>
                  </div>
                </Show>
              </Show>
            </dl>
            <ContextMeter view={props.view} fixed={props.fixed} />
          </Show>
        </section>
        <Show when={props.transcript}>
          <Separator class="side-divider" />
          <section id={domId('messages-panel')} class="agent-view" aria-label="消息流">
            <div class="side-section-heading">
              <span>
                消息流{' '}
                <span class="tab-count" id={domId('message-count')}>
                  {count()}
                </span>
              </span>
              <span id={domId('inbox-count')} class="inbox-count">
                {view()?.queued_turns ? `${view()!.queued_turns} 条排队` : ''}
              </span>
            </div>
            <div class="message-filter" role="group" aria-label="消息来源筛选">
              <For
                each={[
                  ['all', '全部'],
                  ['user', '用户'],
                  ['agent', 'Agent'],
                  ['system', '系统'],
                ]}
              >
                {([value, label]) => (
                  <ToggleButton
                    pressed={filter() === value}
                    onChange={(pressed) => {
                      if (pressed) {
                        setFilter(value);
                      }
                    }}
                    class="filter-chip"
                    classList={{
                      active: filter() === value,
                    }}
                    type="button"
                    aria-pressed={filter() === value}
                    data-filter={value}
                  >
                    {label}
                  </ToggleButton>
                )}
              </For>
            </div>
            <MessageList facts={facts} filter={filter()} jump={props.jumpToTurn} fixed={props.fixed} />
          </section>
        </Show>
      </ScrollArea>
    </div>
  );
}
function Activity(props: Pick<AgentPanelProps, 'view' | 'transcript' | 'revision' | 'fixed'>) {
  const state = () => {
    props.revision;
    const active = props.transcript?.active,
      view = props.view;
    const tool = active?.tools.find((tool) => !tool.result);
    const label = tool
      ? `正在执行 ${tool.name}`
      : active?.preview === 'thought'
        ? '正在思考'
        : active?.text
          ? '正在生成回复'
          : '等待模型响应';
    return {
      running: view?.phase === 'running',
      label,
      steps: active?.steps.length ?? 0,
      output: view?.activity?.stats.output_tokens,
    };
  };
  return (
    <div
      id={props.fixed ? 'live-activity' : undefined}
      class="live-activity"
      classList={{ hidden: !state().running }}
    >
      <Show when={state().running}>
        <span class="working-dot" />
        <div>
          <strong>{state().label}</strong>
          <small>
            {state().steps} 个步骤已保存
            {state().output ? ` · ${shortNumber(state().output)} 输出 tokens` : ''}
          </small>
        </div>
      </Show>
    </div>
  );
}
function ContextMeter(props: Pick<AgentPanelProps, 'view' | 'fixed'>) {
  const context = () => props.view?.context;
  const ratio = () => (context() ? (context()!.tokens / Math.max(context()!.limit, 1)) * 100 : 0);
  return (
    <div
      id={props.fixed ? 'context-meter' : undefined}
      class="context-meter"
      classList={{ hidden: !context() }}
    >
      <Show when={context()}>
        {(value) => (
          <>
            <div class="context-label">
              <span>上下文用量</span>
              <strong>{ratio() > 0 && ratio() < 1 ? '<1%' : `${Math.round(ratio())}%`}</strong>
            </div>
            <Meter
              class="usage-meter"
              maxValue={Math.max(value().limit, 1)}
              value={value().tokens}
              aria-label="上下文用量"
            >
              <Meter.Track class="usage-track">
                <Meter.Fill class="usage-fill" />
              </Meter.Track>
            </Meter>
            <div class="context-caption">
              <span>
                {shortNumber(value().tokens)} / {shortNumber(value().limit)} tokens
              </span>
              <Show when={ratio() >= 80}>
                <span>建议压缩历史</span>
              </Show>
            </div>
          </>
        )}
      </Show>
    </div>
  );
}
function MessageList(props: {
  facts: Accessor<MessageFact[]>;
  filter: string;
  jump?: (id: string) => void;
  fixed?: boolean;
}) {
  const visible = createMemo(() =>
    props
      .facts()
      .filter((fact) => props.filter === 'all' || fact.message.source === props.filter)
      .slice(-80)
      .reverse(),
  );
  return (
    <div id={props.fixed ? 'inbox-list' : undefined} class="inbox-list">
      <For each={visible().map((fact) => fact.id)} fallback={<p class="empty-copy">暂无匹配的消息记录。</p>}>
        {(id) => {
          const fact = () => visible().find((fact) => fact.id === id)!;
          return (
            <article class="inbox-card">
              <div class="inbox-card-head">
                <div>
                  <strong>{senderName(fact().message)}</strong>
                  <small>
                    {fact().tool
                      ? `由 ${fact().tool} 接收`
                      : fact().message.source === 'user'
                        ? '用户消息'
                        : fact().message.source === 'system'
                          ? '系统通知'
                          : 'Agent 消息'}
                  </small>
                </div>
                <span class={`inbox-state ${fact().status === '已消费' ? 'consumed' : 'queued'}`}>
                  {fact().status}
                </span>
                <Button
                  class="message-jump"
                  type="button"
                  onClick={() => props.jump?.(id.split(':')[0])}
                  data-jump-turn={id.split(':')[0]}
                  aria-label="定位到对话"
                  title="定位到对话"
                >
                  <Icon name="right" />
                </Button>
              </div>
              <p>{inputText(fact().message)}</p>
            </article>
          );
        }}
      </For>
    </div>
  );
}
