import {
  createEffect,
  createMemo,
  createSignal,
  For,
  onCleanup,
  onMount,
  Show,
  Switch,
  Match,
  type JSX,
} from 'solid-js';
import { Collapsible } from '@kobalte/core/collapsible';
import { Button } from '@kobalte/core/button';
import type { ItemOverview, MessageContentView } from '../protocol';
import { agents, facts } from '../store';
import { createItemDetail } from '../item-detail';
import { createDelayedLoading } from '../delayed-loading';
import { usePane } from '../session-context';
import { prepareDisclosure, revealProcessExpansion } from '../reading';
import { formatDuration } from '../format';
import { motionOptions } from '../motion';
import { Markdown } from './markdown';
import { ToolDetail } from './tool-call';
import {
  agentSourceSessionId,
  CollaborationMessage,
  InputBody,
  InputPart,
  UserMessageBubble,
} from './input-detail';
import { DetailContent } from './detail-content';
import { Icon, Spinner } from './icon';
import styles from './step.module.css';

export function Step(props: {
  kind: string;
  children: JSX.Element;
  actions?: JSX.Element;
  user?: boolean;
  sent?: () => boolean;
}) {
  let content!: HTMLDivElement;
  onMount(() => {
    if (!props.sent?.()) return;
    let animation: Animation | undefined;
    let disposed = false;
    queueMicrotask(() => {
      if (disposed || !content.isConnected) return;
      const timing = motionOptions(content);
      if (!timing.duration) return;
      animation = content.animate([{ translate: '0 var(--space-2)' }, { translate: 'none' }], {
        ...timing,
        id: 'sent-message',
      });
    });
    onCleanup(() => {
      disposed = true;
      animation?.cancel();
    });
  });
  return (
    <div
      class="conversation-step"
      classList={{ 'user-step': props.user, [styles.text]: props.kind === 'text' }}
      data-step={props.kind}
    >
      <div class="step-content" ref={content}>
        {props.children}
      </div>
      <Show when={props.actions}>
        <div class="step-actions">{props.actions}</div>
      </Show>
    </div>
  );
}

/** Each stable Item ID owns one Step; the current overview is read through the prop. */
export function ItemStep(props: {
  observed: string;
  sessionId: string;
  item: ItemOverview;
  running: boolean;
  directory?: string;
  expanded: Set<string>;
  actions?: JSX.Element;
  process?: boolean;
}) {
  const pane = usePane();
  const item = () => props.item;
  const body = () => item().body;
  let host!: HTMLDivElement;
  const [near, setNear] = createSignal(false);
  const [protectedItem, setProtectedItem] = createSignal(false);
  const demand = facts.reader();
  createEffect(() => demand.use(props.observed, visible() ? [item().id] : []));
  onCleanup(demand.release);
  onMount(() => {
    const observer = new IntersectionObserver(
      (entries) => setNear(entries.some((entry) => entry.isIntersecting)),
      { rootMargin: '400px' },
    );
    observer.observe(host);
    const protect = () => {
      if (pane.active?.() === false) return;
      const selection = window.getSelection();
      setProtectedItem(
        host.contains(document.activeElement) ||
          !!(selection?.rangeCount && !selection.isCollapsed && selection.getRangeAt(0).intersectsNode(host)),
      );
    };
    document.addEventListener('selectionchange', protect);
    host.addEventListener('focusin', protect);
    host.addEventListener('focusout', protect);
    onCleanup(() => {
      observer.disconnect();
      document.removeEventListener('selectionchange', protect);
      host.removeEventListener('focusin', protect);
      host.removeEventListener('focusout', protect);
    });
  });
  const visible = () => pane.active?.() !== false && (near() || protectedItem());
  const childSender = createMemo(() => {
    const value = body();
    // Position zero opens the Turn; later inputs were delivered into an existing Turn.
    if (item().position === 0 || value.kind !== 'message') return null;
    const sender = agentSourceSessionId(value.source);
    if (!sender) return null;
    agents.version();
    return facts.sessions.get(sender)?.parent_id === props.sessionId ? sender : null;
  });
  const inputBubble = () => {
    const value = body();
    return value.kind === 'message' && value.source.kind !== 'assistant' && !childSender();
  };
  const kind = () => {
    const value = body();
    switch (value.kind) {
      case 'message':
        return value.source.kind === 'assistant' ? 'text' : 'input';
      case 'reasoning':
        return 'thought';
      default:
        return value.kind;
    }
  };
  const takeSent = () => {
    const value = body();
    const reading = pane.reading();
    if (value.kind !== 'message' || value.source.kind !== 'user' || reading.sentInput !== item().id)
      return false;
    reading.sentInput = undefined;
    return pane.active?.() !== false;
  };
  return (
    <Step kind={kind()} user={inputBubble()} actions={props.actions} sent={takeSent}>
      <div data-item={item().id} id={pane.itemDomId(item().id)} ref={host}>
        <Switch>
          <Match when={body().kind === 'message'}>
            <MessageItem {...props} visible={visible()} childSender={childSender()} />
          </Match>
          <Match when={body().kind === 'tool'}>
            <ToolDetail
              observed={props.observed}
              sessionId={props.sessionId}
              item={item()}
              directory={props.directory}
              expanded={props.expanded}
              visible={visible()}
            />
          </Match>
          <Match when={body().kind === 'reasoning' || body().kind === 'summary' || body().kind === 'context'}>
            <ProcessItem {...props} visible={visible()} />
          </Match>
        </Switch>
      </div>
    </Step>
  );
}

function ReadError(props: { text: string; retry: () => void }) {
  return (
    <Show when={props.text}>
      <div class="read-error" role="alert">
        {props.text}{' '}
        <Button class="text-button" onClick={props.retry}>
          重试
        </Button>
      </div>
    </Show>
  );
}
function MessageItem(props: {
  observed: string;
  sessionId: string;
  item: ItemOverview;
  running: boolean;
  visible: boolean;
  childSender: string | null;
  expanded: Set<string>;
  process?: boolean;
  directory?: string;
}) {
  const preview = () => {
    const body = props.item.body;
    return body.kind === 'message' ? body : undefined;
  };
  const [open, setOpen] = createSignal(props.expanded.has(props.item.id));
  const detail = createItemDetail({
    observed: props.observed,
    sessionId: props.sessionId,
    itemId: props.item.id,
    needed: () => props.visible && !!preview()?.has_detail && (!props.childSender || open()),
  });
  const showLoading = createDelayedLoading(detail.loading);
  const body = createMemo(() => {
    const full = detail.body();
    return full?.kind === 'message' ? full : preview();
  });
  const feedback = () => (
    <>
      <Show when={showLoading() && !body()?.content.length}>
        <Spinner />
      </Show>
      <ReadError text={detail.error()} retry={detail.retry} />
    </>
  );
  const ordinary = () => (
    <Show when={body()}>
      {(message) => (
        <Show
          when={message().source.kind === 'assistant'}
          fallback={
            <UserMessageBubble
              sessionId={props.sessionId}
              itemId={props.item.id}
              source={message().source}
              mode={message().submission?.original_mode ?? null}
              content={message().content}
              scroll={props.process ? 'parent' : 'self'}
              feedback={feedback()}
            />
          }
        >
          <For each={message().content.map((_, index) => index)}>
            {(index) => (
              <MessageContent
                content={message().content[index]}
                sessionId={props.sessionId}
                itemId={props.item.id}
                running={props.running}
                directory={props.directory}
              />
            )}
          </For>
          {feedback()}
        </Show>
      )}
    </Show>
  );
  return (
    <Show when={props.childSender} fallback={ordinary()}>
      {(id) => (
        <CollaborationMessage
          sender={id()}
          preview={preview()!.content}
          hasDetail={preview()!.has_detail}
          open={open()}
          setOpen={(value) => {
            setOpen(value);
            if (value) props.expanded.add(props.item.id);
            else props.expanded.delete(props.item.id);
          }}
        >
          <InputBody sessionId={props.sessionId} itemId={props.item.id} content={body()?.content ?? []} />
          <Show when={showLoading()}>
            <Spinner />
          </Show>
          <ReadError text={detail.error()} retry={detail.retry} />
        </CollaborationMessage>
      )}
    </Show>
  );
}
function MessageContent(props: {
  content: MessageContentView;
  sessionId: string;
  itemId: string;
  running: boolean;
  directory?: string;
}) {
  const text = () => (props.content.kind === 'text' ? props.content.text : '');
  return (
    <Show
      when={props.content.kind === 'text'}
      fallback={<InputPart sessionId={props.sessionId} itemId={props.itemId} content={props.content} />}
    >
      <Markdown text={text()} streaming={props.running} directory={props.directory} />
    </Show>
  );
}
// ItemOverview summary text is bounded to 512 Unicode scalars by the read model.
// A full-length blank preview may still have nonblank detail beyond that boundary.
const summaryPreviewLimit = 512;

function ProcessItem(props: {
  observed: string;
  sessionId: string;
  item: ItemOverview;
  running: boolean;
  directory?: string;
  expanded: Set<string>;
  visible: boolean;
}) {
  const initial = props.item.body;
  const [open, setOpen] = createSignal(
    props.expanded.has(props.item.id) || (initial.kind === 'reasoning' && !initial.finished),
  );
  const summary = () => {
    const body = props.item.body;
    return body.kind === 'summary' ? body : undefined;
  };
  const summaryStatus = () => {
    switch (summary()?.phase) {
      case 'preparing':
      case 'running':
        return '正在压缩上下文…';
      case 'cancelled':
        return '上下文压缩已取消';
    }
  };
  const detail = createItemDetail({
    observed: props.observed,
    sessionId: props.sessionId,
    itemId: props.item.id,
    needed: () => props.visible && open() && !summaryStatus(),
  });
  const showLoading = createDelayedLoading(detail.loading);
  const emptySummary = () => {
    const body = summary();
    if (!body || body.text.trim()) return false;
    const full = detail.body();
    if (full?.kind === 'summary' && full.progress.kind === 'finished') return !full.progress.text.trim();
    return Array.from(body.text).length < summaryPreviewLimit;
  };
  let root!: HTMLDivElement;
  const label = () => {
    const body = props.item.body;
    if (body.kind === 'reasoning')
      return `Thinking${body.elapsed_seconds ? ` · ${formatDuration(body.elapsed_seconds * 1000)}` : ''}`;
    if (body.kind === 'summary') return body.phase === 'failed' ? '上下文压缩失败' : '上下文摘要';
    return '上下文更新';
  };
  const text = () => {
    const body = props.item.body;
    const full = detail.body();
    if (body.kind === 'reasoning') return full?.kind === 'reasoning' ? full.text : body.text;
    if (body.kind === 'summary') {
      if (full?.kind === 'summary') {
        if (full.progress.kind === 'finished') return full.progress.text;
        if (full.progress.kind === 'failed') return full.progress.error;
      }
      return body.text;
    }
    if (body.kind === 'context') return body.text;
    return '';
  };
  return (
    <Show
      when={!summaryStatus()}
      fallback={
        <span
          class={styles.processLabel}
          classList={{ 'text-shimmer': summary()?.phase !== 'cancelled' }}
          role="status"
        >
          {summaryStatus()}
        </span>
      }
    >
      <Collapsible
        ref={root}
        disabled={emptySummary()}
        open={open()}
        onOpenChange={(value) => {
          prepareDisclosure(root, value);
          setOpen(value);
          if (value) {
            props.expanded.add(props.item.id);
            revealProcessExpansion(root);
          } else props.expanded.delete(props.item.id);
        }}
      >
        <Collapsible.Trigger
          class={`disclosure-trigger ${styles.processLabel} ${styles.disclosure}`}
          classList={{ [styles.summary]: !!summary() }}
        >
          {label()}
          <Show when={summary()}>
            <Icon name="chevron" class={styles.chevron} />
          </Show>
        </Collapsible.Trigger>
        <DetailContent bodyClass="disclosure-content">
          <Show when={showLoading() && !text()}>
            <Spinner />
          </Show>
          <ReadError text={detail.error()} retry={detail.retry} />
          <Show
            when={summary()?.phase !== 'failed'}
            fallback={<div class={styles.summaryError}>{text()}</div>}
          >
            <Markdown
              text={text()}
              streaming={props.running && !summary()}
              directory={props.directory}
              variant="detail"
            />
          </Show>
        </DetailContent>
      </Collapsible>
    </Show>
  );
}
