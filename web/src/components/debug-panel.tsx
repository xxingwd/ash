import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { ChevronRight, Copy, RefreshCw } from 'lucide-solid';
import { createEffect, createMemo, createSignal, For, onCleanup, Show, untrack } from 'solid-js';
import { actions } from '../actions';
import type { DebugState } from '../debug-state';
import { createDebugReader } from '../debug-reader';
import { processGaps } from '../process-ranges';
import type { DebugMessage, Message, MessageState, Part, ProcessPosition } from '../protocol';
import { conversation, facts } from '../store';
import { subscriptions } from '../subscriptions';
import { toolDetails } from '../tool-details';
import { IconButton } from './icon-button';
import { ResourceHeader } from './resource-header';
import { ScrollArea } from './scroll-area';
import { SelectField } from './select-field';
import './debug-panel.css';

const scopeOptions = [
  { value: 'all', label: '所有分支' },
  { value: 'branch', label: '当前分支' },
];
const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

function messageState(entry: DebugMessage, message?: Message): MessageState {
  if (!message) return entry.state;
  if (message.role === 'user' && message.queue && message.mode && message.origin && message.queue_order)
    return {
      role: 'user',
      mode: message.mode,
      origin: message.origin,
      queue_order: message.queue_order,
      queue: message.queue,
    };
  if (message.role !== 'user' && message.execution)
    return { role: message.role, execution: message.execution };
  return entry.state;
}

function status(state: MessageState) {
  if (state.role === 'user') return state.queue.kind;
  return state.execution.kind === 'running' ? 'running' : state.execution.result.kind;
}

function JsonView(props: { value: unknown; label: string }) {
  const text = createMemo(() => JSON.stringify(props.value, null, 2));
  return (
    <div class="debug-json">
      <IconButton
        class="icon-button debug-copy"
        aria-label={`复制${props.label}`}
        onClick={() => void actions.copyText(text())}
      >
        <Copy />
      </IconButton>
      <pre tabIndex="0" aria-label={props.label}>
        {text()}
      </pre>
    </div>
  );
}

export function DebugPanel(props: { sessionId: string | null; active: boolean; state: DebugState }) {
  const state = props.state;
  const reader = createDebugReader(props);
  const busy = () => reader.request().kind === 'loading';
  const error = () => {
    const request = reader.request();
    return request.kind === 'failed' ? request.error : undefined;
  };
  const entries = () => reader.index()?.entries;
  return (
    <section class="debug-panel" aria-label="会话调试" data-session={props.sessionId ?? ''}>
      <ResourceHeader
        actions={
          <IconButton
            class="icon-button"
            aria-label="刷新调试消息"
            disabled={busy() || !props.sessionId}
            onClick={() => void reader.load('latest')}
          >
            <RefreshCw />
          </IconButton>
        }
      >
        <span class="resource-title">消息调试</span>
        <span class="debug-count">{entries()?.size ?? 0} 条已加载</span>
      </ResourceHeader>
      <Show when={props.sessionId} fallback={<p class="resource-empty">创建会话后可查看调试消息</p>}>
        <div class="debug-filter">
          <SelectField
            label="调试分支范围"
            options={scopeOptions}
            value={state.scope[0]()}
            onChange={(value) => state.scope[1](value as 'all' | 'branch')}
          />
        </div>
        <Show when={reader.changed()}>
          <Button
            class="text-button debug-update"
            onClick={() => void reader.load('latest')}
            disabled={busy()}
          >
            消息有更新 · 查看最新
          </Button>
        </Show>
        <Show when={error()}>
          <p class="debug-error" role="alert">
            {error()}{' '}
            <Button class="text-button" onClick={reader.retry}>
              重试
            </Button>
          </p>
        </Show>
        <ScrollArea class="debug-messages" position={state.position}>
          <For each={[...(entries()?.keys() ?? [])]}>
            {(id) => <DebugMessageRow entry={entries()!.get(id)!} active={props.active} state={state} />}
          </For>
          <Show when={reader.index() && !(entries()?.size ?? 0)}>
            <p class="resource-empty">暂无消息</p>
          </Show>
          <Show when={busy()}>
            <p class="resource-empty" role="status">
              正在读取消息…
            </p>
          </Show>
          <Show when={reader.index()?.before}>
            <Button
              class="text-button debug-load"
              disabled={busy()}
              onClick={() => void reader.load('older')}
            >
              加载更早的消息
            </Button>
          </Show>
        </ScrollArea>
      </Show>
    </section>
  );
}

function DebugMessageRow(props: { entry: DebugMessage; active: boolean; state: DebugState }) {
  const id = props.entry.id;
  const entry = () => props.entry;
  const live = createMemo(() => {
    conversation.version();
    return facts.messages.get(id);
  });
  const [validated, setValidated] = createSignal<{ entry: DebugMessage; observation: string }>();
  const current = createMemo(() => {
    const ready = validated();
    const fresh =
      props.active &&
      ready?.entry === props.entry &&
      ready.observation === subscriptions.identity(props.entry.session_id);
    return messageState(props.entry, fresh ? live() : undefined);
  });
  return (
    <Collapsible
      class="debug-message"
      open={props.state.isExpanded(`message:${id}`)}
      onOpenChange={(open) => props.state.expand(`message:${id}`, open)}
      data-message-id={id}
    >
      <Collapsible.Trigger class="debug-message-heading">
        <ChevronRight class="debug-chevron" />
        <span class="debug-message-label">
          <span>
            {current().role === 'system' ? 'system · compaction' : current().role} · {status(current())}
          </span>
          <code title={id}>{id.slice(0, 8)}</code>
          <span class="debug-preview">{entry().preview || '（无文本预览）'}</span>
          <span class="debug-meta" title={entry().branch_id}>
            分支 {entry().branch_id.slice(0, 8)} · {new Date(entry().created_at).toLocaleString()}
          </span>
        </span>
      </Collapsible.Trigger>
      <Collapsible.Content class="debug-message-body debug-disclosure">
        <JsonView value={{ ...entry(), state: current() }} label="消息元数据" />
        <DebugMessageDetails
          entry={props.entry}
          onReady={(entry, observation) => setValidated({ entry, observation })}
          active={props.active}
          state={props.state}
        />
      </Collapsible.Content>
    </Collapsible>
  );
}

function DebugMessageDetails(props: {
  entry: DebugMessage;
  onReady: (entry: DebugMessage, observation: string) => void;
  active: boolean;
  state: DebugState;
}) {
  const sessionId = props.entry.session_id,
    messageId = props.entry.id;
  const demand = facts.reader();
  type Target = 'detail' | ProcessPosition;
  type Request = { kind: 'idle' } | { kind: 'loading' } | { kind: 'failed'; target: Target; error: string };
  const [request, setRequest] = createSignal<Request>({ kind: 'idle' });
  const busy = () => request().kind === 'loading';
  const error = () => {
    const failed = request();
    return failed.kind === 'failed' ? failed.error : undefined;
  };
  let generation = 0;
  const message = createMemo(() => {
    conversation.version();
    return facts.messages.get(messageId);
  });
  const parts = createMemo(() => new Map(message()?.parts.map((part) => [part.id, part])));
  const pages = createMemo(() => {
    conversation.version();
    return facts.processPages(messageId);
  });
  const load = async (target: Target) => {
    const observation = subscriptions.identity(sessionId);
    if (!props.active || !observation) return;
    const entry = props.entry,
      ticket = ++generation;
    const valid = () => ticket === generation;
    setRequest({ kind: 'loading' });
    let step = target;
    try {
      if (step === 'detail') {
        await subscriptions.detail(sessionId, sessionId, messageId);
        if (!valid()) return;
        props.onReady(entry, observation);
        step = { kind: 'latest' };
      }
      await subscriptions.process(sessionId, sessionId, messageId, step);
      if (valid()) setRequest({ kind: 'idle' });
    } catch (error) {
      if (valid()) setRequest({ kind: 'failed', target: step, error: errorText(error) });
    }
  };
  createEffect(() => {
    props.entry;
    const identity = subscriptions.identity(sessionId);
    if (!props.active || !identity) return;
    demand.process(sessionId, messageId);
    void untrack(() => load('detail'));
    onCleanup(() => {
      generation++;
      demand.release();
    });
  });
  const gaps = createMemo<ProcessPosition[]>(() => {
    const before = pages()[0]?.range.before;
    return [
      ...(before ? [{ kind: 'before' as const, cursor: before }] : []),
      ...processGaps(pages()).map(({ cursor }) => ({ kind: 'after' as const, cursor })),
    ];
  });
  return (
    <div class="debug-parts">
      <div class="debug-meta">Parts · 按执行顺序 · {message()?.parts.length ?? 0} 条已加载</div>
      <Show when={error()}>
        <p class="debug-error" role="alert">
          {error()}{' '}
          <Button
            class="text-button"
            onClick={() => {
              const failed = request();
              if (failed.kind === 'failed') void load(failed.target);
            }}
          >
            重试
          </Button>
        </p>
      </Show>
      <For each={gaps()}>
        {(position) => (
          <Button class="text-button debug-load" disabled={busy()} onClick={() => void load(position)}>
            {position.kind === 'before' ? '加载更早的过程' : '补齐后续过程'}
          </Button>
        )}
      </For>
      <For each={[...parts().keys()]}>
        {(id) => {
          const part = () => parts().get(id)!;
          return (
            <Collapsible
              class="debug-part"
              open={props.state.isExpanded(`part:${id}`)}
              onOpenChange={(open) => props.state.expand(`part:${id}`, open)}
            >
              <Collapsible.Trigger class="debug-part-heading">
                <ChevronRight class="debug-chevron" />
                <span>
                  #{part().position} {part().body.kind} · {part().durability}
                </span>
                <code>{id.slice(0, 8)}</code>
              </Collapsible.Trigger>
              <Collapsible.Content class="debug-disclosure">
                <JsonView value={part()} label="Part JSON" />
                <Show when={part().body.kind === 'tool'}>
                  <DebugTool
                    sessionId={sessionId}
                    messageId={messageId}
                    part={part()}
                    active={props.active}
                    state={props.state}
                  />
                </Show>
              </Collapsible.Content>
            </Collapsible>
          );
        }}
      </For>
      <Show when={busy()}>
        <p class="debug-meta" role="status">
          正在读取过程…
        </p>
      </Show>
    </div>
  );
}

function DebugTool(props: {
  sessionId: string;
  messageId: string;
  part: Part;
  active: boolean;
  state: DebugState;
}) {
  return (
    <For each={['input', 'result'] as const}>
      {(kind) => {
        const key = `${props.part.id}/${kind}`;
        const open = () => props.state.isExpanded(key);
        const [lease, setLease] = createSignal<
          ReturnType<typeof toolDetails.retainInput> | ReturnType<typeof toolDetails.retainResult>
        >();
        const detailReadable = createMemo(
          () =>
            props.part.body.kind === 'tool' &&
            (kind === 'input'
              ? props.part.body.progress.kind !== 'preparing'
              : props.part.body.progress.kind === 'finished'),
        );
        createEffect(() => {
          toolDetails.version();
          if (!open() || !props.active || !detailReadable()) return;
          const identity = {
            session_id: props.sessionId,
            message_id: props.messageId,
            part_id: props.part.id,
          };
          const retained = untrack(() =>
            kind === 'input' ? toolDetails.retainInput(identity) : toolDetails.retainResult(identity),
          );
          setLease(retained);
          onCleanup(retained.release);
        });
        const state = () => lease()?.state();
        const label = kind === 'input' ? '工具参数' : '工具结果';
        return (
          <Collapsible
            class="debug-tool"
            open={open()}
            onOpenChange={(value) => {
              props.state.expand(key, value);
            }}
          >
            <Collapsible.Trigger class="debug-part-heading">
              <ChevronRight class="debug-chevron" />
              {label}
            </Collapsible.Trigger>
            <Collapsible.Content class="debug-disclosure">
              <Show
                when={state()?.kind === 'loaded'}
                fallback={
                  <p class="debug-meta">
                    {!detailReadable()
                      ? kind === 'input'
                        ? '等待执行…'
                        : '等待结果…'
                      : (() => {
                          const current = state();
                          return current?.kind === 'failed' ? current.error : '正在读取…';
                        })()}{' '}
                    <Show when={state()?.kind === 'failed'}>
                      <Button class="text-button" onClick={() => lease()?.retry()}>
                        重试
                      </Button>
                    </Show>
                  </p>
                }
              >
                <JsonView
                  value={(() => {
                    const current = state();
                    return current?.kind === 'loaded' ? current.content : null;
                  })()}
                  label={label}
                />
              </Show>
            </Collapsible.Content>
          </Collapsible>
        );
      }}
    </For>
  );
}
