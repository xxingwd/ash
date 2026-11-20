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
import { facts } from '../store';
import { createItemDetail } from '../item-detail';
import { usePane } from '../session-context';
import { revealExpansion } from '../reading';
import { formatDuration } from '../format';
import { Markdown } from './markdown';
import { ToolDetail } from './tool-call';
import { InputPart, UserMessageBody } from './input-detail';
import { DetailContent } from './detail-content';
import { Spinner } from './icon';
import styles from './step.module.css';

export function Step(props: { kind: string; children: JSX.Element; actions?: JSX.Element; user?: boolean }) {
  return (
    <div
      class="conversation-step"
      classList={{ 'user-step': props.user, [styles.text]: props.kind === 'text' }}
      data-step={props.kind}
    >
      <div class="step-content">{props.children}</div>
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
  createEffect(() => demand.use(props.sessionId, near() || protectedItem() ? [item().id] : []));
  onCleanup(demand.release);
  onMount(() => {
    const observer = new IntersectionObserver(
      (entries) => setNear(entries.some((entry) => entry.isIntersecting)),
      { rootMargin: '400px' },
    );
    observer.observe(host);
    const protect = () => {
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
  const visible = () => near() || protectedItem();
  const user = () => {
    const value = body();
    return value.kind === 'message' && value.source.kind !== 'assistant';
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
  return (
    <Step kind={kind()} user={user()} actions={props.actions}>
      <div data-item={item().id} id={pane.itemDomId(item().id)} ref={host}>
        <Switch>
          <Match when={body().kind === 'message'}>
            <MessageItem {...props} visible={visible()} />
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
  process?: boolean;
  directory?: string;
}) {
  const preview = () => {
    const body = props.item.body;
    return body.kind === 'message' ? body : undefined;
  };
  const detail = createItemDetail({
    observed: props.observed,
    sessionId: props.sessionId,
    itemId: props.item.id,
    needed: () => props.visible && !!preview()?.has_detail,
  });
  const body = createMemo(() => {
    const full = detail.body();
    return full?.kind === 'message' ? full : preview();
  });
  return (
    <Show when={body()}>
      {(message) => (
        <>
          <Show
            when={message().source.kind === 'assistant'}
            fallback={
              <UserMessageBody
                sessionId={props.sessionId}
                itemId={props.item.id}
                source={message().source}
                mode={message().submission?.original_mode ?? null}
                content={message().content}
                variant={props.process ? 'process' : 'message'}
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
          </Show>
          <Show when={detail.loading() && !message().content.length}>
            <Spinner />
          </Show>
          <ReadError text={detail.error()} retry={detail.retry} />
        </>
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
  const detail = createItemDetail({
    observed: props.observed,
    sessionId: props.sessionId,
    itemId: props.item.id,
    needed: () => props.visible && open(),
  });
  let root!: HTMLDivElement;
  const label = () => {
    const body = props.item.body;
    if (body.kind === 'reasoning')
      return `Thinking${body.elapsed_seconds ? ` · ${formatDuration(body.elapsed_seconds * 1000)}` : ''}`;
    if (body.kind === 'summary') return '摘要';
    return '上下文更新';
  };
  const text = () => {
    const body = props.item.body;
    const full = detail.body();
    if (body.kind === 'reasoning') return full?.kind === 'reasoning' ? full.text : body.text;
    if (body.kind === 'summary')
      return full?.kind === 'summary' && full.progress.kind === 'finished' ? full.progress.text : body.text;
    if (body.kind === 'context') return body.text;
    return '';
  };
  return (
    <Collapsible
      ref={root}
      open={open()}
      onOpenChange={(value) => {
        setOpen(value);
        if (value) {
          props.expanded.add(props.item.id);
          revealExpansion(root);
        } else props.expanded.delete(props.item.id);
      }}
    >
      <Collapsible.Trigger class={`disclosure-trigger ${styles.disclosure}`}>{label()}</Collapsible.Trigger>
      <DetailContent bodyClass="disclosure-content">
        <Show when={detail.loading() && !text()}>
          <Spinner />
        </Show>
        <ReadError text={detail.error()} retry={detail.retry} />
        <Markdown text={text()} streaming={props.running} directory={props.directory} variant="detail" />
      </DetailContent>
    </Collapsible>
  );
}
