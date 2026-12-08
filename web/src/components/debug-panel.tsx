import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { ChevronRight, Copy, RefreshCw } from 'lucide-solid';
import { createEffect, createMemo, createSignal, For, onCleanup, Show, untrack } from 'solid-js';
import { actions } from '../actions';
import { debugTurnMetadata, type DebugState } from '../debug-state';
import { createDebugReader } from '../debug-reader';
import { createDelayedLoading } from '../delayed-loading';
import type { DebugTurn, ItemCursor, ItemPosition } from '../protocol';
import { conversation, facts } from '../store';
import { subscriptions } from '../subscriptions';
import { rpc } from '../rpc';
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
  const reader = createDebugReader(props);
  const busy = () => reader.request().kind === 'loading';
  const showLoading = createDelayedLoading(busy);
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
        <span class="resource-title">会话调试</span>
        <span class="debug-count">{entries()?.size ?? 0} 条已加载</span>
      </ResourceHeader>
      <Show when={props.sessionId} fallback={<p class="resource-empty">创建会话后可查看调试消息</p>}>
        <div class="debug-filter">
          <SelectField
            variant="filter"
            label="调试分支范围"
            options={scopeOptions}
            value={props.state.scope[0]()}
            onChange={(value) => props.state.scope[1](value as 'all' | 'branch')}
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
        <ScrollArea class="debug-messages" position={props.state.position}>
          <For each={[...(entries()?.keys() ?? [])]}>
            {(id) => (
              <DebugTurnRow
                entry={entries()!.get(id)!}
                active={props.active}
                sessionId={props.sessionId!}
                branchId={reader.index()?.branchId ?? null}
                state={props.state}
              />
            )}
          </For>
          <Show when={reader.index() && !(entries()?.size ?? 0)}>
            <p class="resource-empty">暂无记录</p>
          </Show>
          <Show when={showLoading()}>
            <p class="resource-empty" role="status">
              正在读取记录…
            </p>
          </Show>
          <Show when={reader.index()?.before}>
            <Button
              class="text-button debug-load"
              disabled={busy()}
              onClick={() => void reader.load('older')}
            >
              加载更早的记录
            </Button>
          </Show>
        </ScrollArea>
      </Show>
    </section>
  );
}
function DebugTurnRow(props: {
  entry: DebugTurn;
  active: boolean;
  sessionId: string;
  branchId: string | null;
  state: DebugState;
}) {
  const id = () => props.entry.turn.id;
  const open = () => props.state.isExpanded(`turn:${id()}`);
  const metadata = createMemo(() => {
    conversation.version();
    return debugTurnMetadata(facts.content(props.sessionId).turns.get(id()), props.entry);
  });
  const turn = () => metadata().turn;
  const preview = () => {
    const input = props.entry.input;
    return input?.durability === 'confirmed' && input.body.kind === 'message'
      ? input.body.content.map((part) => (part.kind === 'text' ? part.text : '[图片]')).join(' ')
      : '';
  };
  return (
    <Collapsible
      class="debug-message"
      open={open()}
      onOpenChange={(value) => props.state.expand(`turn:${id()}`, value)}
      data-turn-id={id()}
    >
      <Collapsible.Trigger class="debug-message-heading">
        <ChevronRight class="debug-chevron" />
        <span class="debug-message-label">
          <span>Turn · {turn().state.kind}</span>
          <code title={id()}>{id().slice(0, 8)}</code>
          <span class="debug-preview">{preview() || '（无文本预览）'}</span>
          <span class="debug-meta" title={turn().branch_id}>
            分支 {turn().branch_id.slice(0, 8)} · {turn().created_at}
          </span>
        </span>
      </Collapsible.Trigger>
      <Collapsible.Content class="debug-message-body debug-disclosure">
        <Show when={open() && props.active}>
          <JsonView value={metadata()} label="Turn 元数据" />
          <DebugItems
            sessionId={props.sessionId}
            branchId={props.branchId}
            turnId={id()}
            state={props.state}
          />
        </Show>
      </Collapsible.Content>
    </Collapsible>
  );
}
function DebugItems(props: {
  sessionId: string;
  branchId: string | null;
  turnId: string;
  state: DebugState;
}) {
  const demand = facts.reader();
  const [ids, setIds] = createSignal<string[]>([]);
  const [before, setBefore] = createSignal<ItemCursor | null>(null);
  const [after, setAfter] = createSignal<ItemCursor | null>(null);
  const [busy, setBusy] = createSignal(false);
  const showLoading = createDelayedLoading(busy);
  const [error, setError] = createSignal('');
  let disposed = false;
  let generation = 0;
  let retry: ItemPosition = { kind: 'latest' };
  createEffect(() => demand.use(props.sessionId, [props.turnId, ...ids()]));
  onCleanup(() => {
    disposed = true;
    generation++;
    demand.release();
  });
  const load = async (position: ItemPosition) => {
    if (busy()) return;
    const ticket = generation;
    retry = position;
    setBusy(true);
    setError('');
    try {
      const page = await subscriptions.debugItems(props.sessionId, props.branchId, props.turnId, position);
      if (disposed || ticket !== generation) return;
      facts.content(props.sessionId).debugItems(page);
      conversation.publish();
      requestAnimationFrame(() => facts.existingContent(props.sessionId)?.trim());
      const confirmed = page.items.filter((item) => item.durability === 'confirmed').map((item) => item.id);
      setIds((old) => [
        ...new Set(position.kind === 'before' ? [...confirmed, ...old] : [...old, ...confirmed]),
      ]);
      if (position.kind === 'latest' || position.kind === 'before') setBefore(page.range.before);
      if (position.kind === 'latest' || position.kind === 'after') setAfter(page.range.after);
    } catch (failure) {
      if (!disposed && ticket === generation) setError(errorText(failure));
    } finally {
      if (!disposed && ticket === generation) setBusy(false);
    }
  };
  createEffect(() => {
    void props.sessionId;
    void props.branchId;
    void props.turnId;
    generation++;
    setIds([]);
    setBefore(null);
    setAfter(null);
    setBusy(false);
    void untrack(() => load({ kind: 'latest' }));
  });
  return (
    <div class="debug-parts">
      <div class="debug-meta">Items · 按执行顺序 · {ids().length} 条已加载</div>
      <Show when={error()}>
        <p class="debug-error" role="alert">
          {error()}{' '}
          <Button class="text-button" onClick={() => void load(retry)}>
            重试
          </Button>
        </p>
      </Show>
      <Show when={before()}>
        {(cursor) => (
          <Button
            class="text-button debug-load"
            disabled={busy()}
            onClick={() => void load({ kind: 'before', cursor: cursor() })}
          >
            加载更早的过程
          </Button>
        )}
      </Show>
      <For each={ids()}>
        {(id) => (
          <DebugItem sessionId={props.sessionId} branchId={props.branchId} itemId={id} state={props.state} />
        )}
      </For>
      <Show when={after()}>
        {(cursor) => (
          <Button
            class="text-button debug-load"
            disabled={busy()}
            onClick={() => void load({ kind: 'after', cursor: cursor() })}
          >
            加载后续过程
          </Button>
        )}
      </Show>
      <Show when={showLoading()}>
        <p class="debug-meta" role="status">
          正在读取过程…
        </p>
      </Show>
    </div>
  );
}
function DebugItem(props: { sessionId: string; branchId: string | null; itemId: string; state: DebugState }) {
  const open = () => props.state.isExpanded(`item:${props.itemId}`);
  const item = createMemo(() => {
    conversation.version();
    const value = facts.content(props.sessionId).readItem(props.itemId);
    return value?.durability === 'confirmed' ? value : undefined;
  });
  return (
    <Show when={item()}>
      <Collapsible
        class="debug-part"
        open={open()}
        onOpenChange={(value) => props.state.expand(`item:${props.itemId}`, value)}
      >
        <Collapsible.Trigger class="debug-part-heading">
          <ChevronRight class="debug-chevron" />
          <span>
            #{item()?.position} {item()?.body.kind} · {item()?.durability}
          </span>
          <code>{props.itemId.slice(0, 8)}</code>
        </Collapsible.Trigger>
        <Collapsible.Content class="debug-disclosure">
          <Show when={open()}>
            <JsonView value={item()} label="Item 概览" />
            <DebugDetail sessionId={props.sessionId} branchId={props.branchId} itemId={props.itemId} />
          </Show>
        </Collapsible.Content>
      </Collapsible>
    </Show>
  );
}
function DebugDetail(props: { sessionId: string; branchId: string | null; itemId: string }) {
  const [busy, setBusy] = createSignal(false);
  const showLoading = createDelayedLoading(busy);
  const [error, setError] = createSignal('');
  const target = createMemo(() => ({ session: props.sessionId, branch: props.branchId, item: props.itemId }));
  const detail = () => {
    const { session, branch, item } = target();
    return facts.content(session).details.get(branch, item, true);
  };
  const [attempt, setAttempt] = createSignal(0);
  createEffect(() => {
    attempt();
    const { session, branch, item } = target();
    const details = facts.content(session).details;
    const unpin = details.retain(branch, item, true);
    let current = true;
    onCleanup(() => {
      current = false;
      unpin();
    });
    setError('');
    const cached = details.fresh(branch, item, true);
    setBusy(!cached);
    if (cached) return;
    const instance = rpc.instanceId;
    void subscriptions
      .debugItemDetail(session, branch, item)
      .then((detail) => {
        if (!current || instance !== rpc.instanceId || target().item !== item) return;
        if (detail.id !== item || detail.durability !== 'confirmed') throw new Error('调试详情响应类型错误');
        details.put(branch, detail, true);
      })
      .catch((error: unknown) => {
        if (current) setError(errorText(error));
      })
      .finally(() => {
        if (current) setBusy(false);
      });
  });
  return (
    <>
      <Show when={error()}>
        <p class="debug-error" role="alert">
          {error()}{' '}
          <Button class="text-button" onClick={() => setAttempt((value) => value + 1)}>
            重试
          </Button>
        </p>
      </Show>
      <Show when={showLoading() && !detail()}>
        <p class="debug-meta">正在读取详情…</p>
      </Show>
      <Show when={detail()}>{(value) => <JsonView value={value()} label="Item 详情" />}</Show>
    </>
  );
}
