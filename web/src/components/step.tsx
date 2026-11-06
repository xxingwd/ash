import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show, type JSX } from 'solid-js';
import { Collapsible } from '@kobalte/core/collapsible';
import { Button } from '@kobalte/core/button';
import type { Part, PartBody } from '../protocol';
import { facts, messages } from '../store';
import { readUserInputs } from '../user-inputs';
import { formatDuration } from '../format';
import { readGroups, toolOf } from '../tool-display';
import { visiblePart } from '../message-parts';
import { assignScroll, placedScroll, revealExpansion } from '../reading';
import { thoughtChoice, thoughtVisible, type ThoughtReading } from '../thought';
import { createClock } from '../clock';
import { contextLabel, contextPreview, contextTag, contextText } from '../context';
import { Markdown } from './markdown';
import { ToolDetail } from './tool-call';
import { InputPart, UserMessageBody } from './input-detail';
export { InputPart } from './input-detail';
import { ScrollArea } from './scroll-area';
import { Spinner } from './icon';

type StepKind = 'input' | 'text' | 'thought' | 'tool' | 'summary' | 'context' | 'received';

export function Step(props: {
  kind: StepKind;
  children: JSX.Element;
  actions?: JSX.Element;
  user?: boolean;
}) {
  return (
    <div class="conversation-step" classList={{ 'user-step': props.user }} data-step={props.kind}>
      <div class="step-content">{props.children}</div>
      <Show when={props.actions}>
        <div class="step-actions">{props.actions}</div>
      </Show>
    </div>
  );
}
function stepKind(part: Part): StepKind {
  switch (part.body.kind) {
    case 'reasoning':
      return 'thought';
    case 'tool':
      return 'tool';
    case 'summary':
      return 'summary';
    case 'context':
      return 'context';
    case 'received':
      return 'received';
    default:
      return 'text';
  }
}
export function PartStep(props: {
  sessionId: string;
  messageId: string;
  part?: Part;
  userInputIds?: readonly string[];
  live: boolean;
  directory?: string;
  expanded?: Set<string>;
  thoughts?: Map<string, ThoughtReading>;
  reads?: ReturnType<typeof readGroups>;
}) {
  const expanded = props.expanded ?? new Set<string>();
  const thoughts = props.thoughts ?? new Map<string, ThoughtReading>();
  const live = createMemo(() => props.live);
  const visible = () => {
    const part = props.part;
    return part && visiblePart(part, props.reads) ? part : undefined;
  };
  return (
    <Show when={visible()?.id} keyed>
      {(_id) => (
        <Step kind={stepKind(visible()!)}>
          <PartContent
            sessionId={props.sessionId}
            messageId={props.messageId}
            part={visible()!}
            userInputIds={props.userInputIds}
            live={live()}
            reads={props.reads}
            directory={props.directory}
            expanded={expanded}
            thoughts={thoughts}
          />
        </Step>
      )}
    </Show>
  );
}
function PartContent(props: {
  sessionId: string;
  messageId: string;
  part: Part;
  userInputIds?: readonly string[];
  live: boolean;
  directory?: string;
  expanded: Set<string>;
  thoughts: Map<string, ThoughtReading>;
  reads?: ReturnType<typeof readGroups>;
}) {
  switch (props.part.body.kind) {
    case 'text': {
      const text = createMemo(() => (props.part.body.kind === 'text' ? props.part.body.text : ''));
      return (
        <Show when={text()}>
          <div data-part={props.part.id}>
            <Markdown text={text()} streaming={props.live} directory={props.directory} />
          </div>
        </Show>
      );
    }
    case 'reasoning': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'reasoning' }>;
      return (
        <Show when={body().text}>
          <ThoughtBlock
            part={props.part}
            text={body().text}
            elapsed={body().elapsed_seconds}
            live={props.live && !body().finished}
            thoughts={props.thoughts}
          />
        </Show>
      );
    }
    case 'tool': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'tool' }>;
      const tool = createMemo(() => toolOf(props.part)!);
      const finished = () => body().progress.kind === 'finished';
      const running = createMemo(() => props.live && !finished());
      return (
        <div data-part={props.part.id}>
          <ToolDetail
            sessionId={props.sessionId}
            messageId={props.messageId}
            tool={tool()}
            calls={finished() ? (props.reads?.get(props.part.id) ?? [tool()]) : undefined}
            directory={props.directory}
            running={running()}
            open={props.expanded.has(props.part.id)}
            onOpenChange={(open) => {
              if (open) props.expanded.add(props.part.id);
              else props.expanded.delete(props.part.id);
            }}
          />
        </div>
      );
    }
    case 'received':
      return (
        <ReceivedBlock
          sessionId={props.sessionId}
          part={props.part}
          userInputIds={props.userInputIds ?? []}
        />
      );
    case 'context':
      return <ContextBlock part={props.part} expanded={props.expanded} />;
    case 'summary':
      return <SummaryBlock part={props.part} expanded={props.expanded} live={props.live} />;
    case 'image':
      return <InputPart part={props.part} />;
  }
}
function ReceivedBlock(props: { sessionId: string; part: Part; userInputIds: readonly string[] }) {
  const body = () => props.part.body as Extract<PartBody, { kind: 'received' }>;
  const demand = facts.reader();
  let disposed = false;
  onCleanup(() => {
    disposed = true;
    demand.release();
  });
  const [error, setError] = createSignal('');
  const load = () => {
    setError('');
    void readUserInputs(props.sessionId, props.userInputIds).catch((reason) => {
      if (!disposed) setError(reason instanceof Error ? reason.message : String(reason));
    });
  };
  createEffect(() => {
    demand.use(props.sessionId, props.userInputIds);
    load();
  });
  return (
    <div data-part={props.part.id}>
      <Show when={error()}>
        {(message) => (
          <div class="read-error" role="alert">
            {message()}{' '}
            <Button class="text-button" onClick={load}>
              重试
            </Button>
          </div>
        )}
      </Show>
      <For each={body().input_ids}>
        {(id) => (
          <Show
            when={props.userInputIds.includes(id)}
            fallback={<ReceivedForeign sessionId={props.sessionId} id={id} />}
          >
            <ReceivedBubble sessionId={props.sessionId} id={id} />
          </Show>
        )}
      </For>
    </div>
  );
}
function ReceivedBubble(props: { sessionId: string; id: string }) {
  const message = () => {
    messages.version();
    return facts.messages.get(props.id);
  };
  return (
    <Step kind="input" user>
      <div data-input={props.id}>
        <UserMessageBody
          origin={message()?.origin ?? null}
          mode={message()?.mode ?? null}
          parts={message()?.parts ?? []}
        />
      </div>
    </Step>
  );
}
function ReceivedForeign(props: { sessionId: string; id: string }) {
  const demand = facts.reader();
  let disposed = false;
  onCleanup(() => {
    disposed = true;
    demand.release();
  });
  const [error, setError] = createSignal('');
  const load = () => {
    setError('');
    void readUserInputs(props.sessionId, [props.id]).catch((reason) => {
      if (!disposed) setError(reason instanceof Error ? reason.message : String(reason));
    });
  };
  createEffect(() => {
    demand.use(props.sessionId, [props.id]);
    load();
  });
  const message = () => {
    messages.version();
    return facts.messages.get(props.id);
  };
  return (
    <Show
      when={message()}
      fallback={
        <Show when={error()} fallback={<Spinner />}>
          {(reason) => (
            <div class="read-error" role="alert">
              {reason()}{' '}
              <Button class="text-button" onClick={load}>
                重试
              </Button>
            </div>
          )}
        </Show>
      }
    >
      {(loaded) => <ReceivedBubble sessionId={props.sessionId} id={loaded().id} />}
    </Show>
  );
}
function ContextBlock(props: { part: Part; expanded: Set<string> }) {
  const update = () => (props.part.body as Extract<PartBody, { kind: 'context' }>).update;
  const [expanded, setExpanded] = createSignal(props.expanded.has(props.part.id));
  return (
    <Collapsible
      class="context-update"
      data-part={props.part.id}
      open={expanded()}
      onOpenChange={(open) => {
        setExpanded(open);
        if (open) props.expanded.add(props.part.id);
        else props.expanded.delete(props.part.id);
      }}
    >
      <Collapsible.Trigger class="context-update-row" aria-label={contextLabel(update())}>
        <span class="context-kind">{contextTag(update())}</span>
        <span class="context-preview">{contextPreview(update())}</span>
      </Collapsible.Trigger>
      <Collapsible.Content hidden={!expanded()}>
        <div class="disclosure-content">
          <div class="prose">{contextText(update())}</div>
        </div>
      </Collapsible.Content>
    </Collapsible>
  );
}
function SummaryBlock(props: { part: Part; expanded: Set<string>; live: boolean }) {
  const body = () => props.part.body as Extract<PartBody, { kind: 'summary' }>;
  const progress = () => body().progress;
  const running = () => props.live && progress().kind === 'running';
  const text = () => {
    const state = progress();
    return state.kind === 'finished' ? state.text : '';
  };
  const now = createClock(running);
  const seconds = () => {
    const state = progress();
    if (state.kind === 'running') return Math.max(0, (now() - Date.parse(state.started_at)) / 1000);
    return state.elapsed_seconds;
  };
  const label = () => {
    const state = progress();
    switch (state.kind) {
      case 'running':
        return running() ? '正在压缩' : '压缩已中断';
      case 'failed':
        return `压缩失败：${state.error}`;
      case 'cancelled':
        return '压缩已取消';
      case 'finished':
        return '上下文摘要';
    }
  };
  const failed = () => progress().kind === 'failed';
  const [expanded, setExpanded] = createSignal(props.expanded.has(props.part.id));
  let block!: HTMLDivElement;
  return (
    <Collapsible
      ref={block}
      class="summary-card"
      data-part={props.part.id}
      open={expanded()}
      onOpenChange={(open) => {
        if (!text()) return;
        if (open) {
          revealExpansion(block);
          props.expanded.add(props.part.id);
        } else props.expanded.delete(props.part.id);
        setExpanded(open);
      }}
    >
      <Collapsible.Trigger class="disclosure-trigger" aria-label={label()} disabled={!text()}>
        <span
          class="process-label"
          classList={{ 'text-shimmer': running(), 'tool-error': failed() }}
          role={failed() ? 'alert' : 'status'}
        >
          {label()}
        </span>
        <span class="process-meta"> · {formatDuration(seconds() * 1000)}</span>
      </Collapsible.Trigger>
      <Collapsible.Content hidden={!expanded()}>
        <div class="disclosure-content">
          <Show when={text()}>{(content) => <Markdown text={content()} />}</Show>
        </div>
      </Collapsible.Content>
    </Collapsible>
  );
}
function ThoughtBlock(props: {
  part: Part;
  text: string;
  elapsed: number;
  live: boolean;
  thoughts: Map<string, ThoughtReading>;
}) {
  const id = props.part.id;
  const reading = props.thoughts.get(id) ?? {
    choice: 'auto',
    top: 0,
    following: true,
    startedAt: Date.now() - props.elapsed * 1000,
  };
  props.thoughts.set(id, reading);
  const [choice, setChoice] = createSignal(reading.choice);
  // Memos are safe to read from native events/observers without creating reactive owners.
  const live = createMemo(() => props.live);
  const now = createClock(live);
  const shown = createMemo(() => thoughtVisible(live(), choice()));
  const liveView = createMemo(() => live() && shown());
  const seconds = () =>
    live()
      ? Math.max(props.elapsed, Math.floor(Math.max(0, now() - reading.startedAt) / 1000))
      : props.elapsed;
  let block!: HTMLDivElement;
  return (
    <Collapsible
      ref={block}
      class="thought-block"
      classList={{ 'thought-live': liveView() }}
      data-part={id}
      open={shown()}
      onOpenChange={(next) => {
        reading.choice = thoughtChoice(live(), next);
        if (next) {
          reading.following = true;
          revealExpansion(block);
        }
        setChoice(reading.choice);
      }}
    >
      <Collapsible.Trigger class="disclosure-trigger">
        <span class="process-label">Thinking</span>
        <span class="thought-time process-meta">· {formatDuration(seconds() * 1000)}</span>
      </Collapsible.Trigger>
      <Collapsible.Content hidden={!shown()}>
        <Show when={shown()}>
          <ThoughtContent text={props.text} live={live()} reading={reading} />
        </Show>
      </Collapsible.Content>
    </Collapsible>
  );
}

function ThoughtContent(props: { text: string; live: boolean; reading: ThoughtReading }) {
  let scroller!: HTMLDivElement;
  let scrollTop = props.reading.top;
  let restoreTop: number | undefined = props.reading.top;
  const follow = () => {
    if (!scroller.isConnected || !scroller.clientHeight) return;
    if (restoreTop !== undefined) {
      assignScroll(scroller, restoreTop);
      scrollTop = scroller.scrollTop;
      restoreTop = undefined;
    }
    if (!props.live || !props.reading.following) return;
    const selection = window.getSelection();
    if (selection?.rangeCount && !selection.isCollapsed && selection.getRangeAt(0).intersectsNode(scroller))
      return;
    assignScroll(scroller, scroller.scrollHeight);
  };
  createEffect(() => {
    props.text;
    props.live;
    // Follow before paint so reopening a live thought does not flash its beginning.
    follow();
  });
  onMount(() => {
    const sizes = new ResizeObserver(follow);
    sizes.observe(scroller);
    const content = scroller.querySelector(':scope > .markdown-host');
    if (content) sizes.observe(content);
    onCleanup(() => sizes.disconnect());
  });
  return (
    <ScrollArea
      class="disclosure-content thought-scroll"
      ref={scroller}
      tabIndex={props.live ? 0 : undefined}
      aria-label={props.live ? '思考内容' : undefined}
      onScrollDragChange={(dragging) => {
        if (dragging) props.reading.following = false;
      }}
      onScroll={() => {
        if (!scroller.clientHeight || restoreTop !== undefined) return;
        const top = scroller.scrollTop;
        props.reading.top = top;
        if (top !== scrollTop && !placedScroll(scroller))
          props.reading.following = scroller.scrollHeight - scroller.clientHeight - top <= 24;
        scrollTop = top;
      }}
      onWheel={(event) => {
        if (!props.live) return;
        const upward = event.deltaY < 0;
        const atTop = scroller.scrollTop <= 0;
        const atBottom = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop <= 1;
        if ((upward && !atTop) || (!upward && !atBottom)) event.stopPropagation();
      }}
    >
      <Markdown text={props.text} streaming={props.live} />
    </ScrollArea>
  );
}
