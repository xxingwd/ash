import {
  children,
  createEffect,
  createMemo,
  createSignal,
  mapArray,
  on,
  onCleanup,
  For,
  Show,
  type JSX,
} from 'solid-js';
import { Button } from '@kobalte/core/button';
import { conversation, facts, ui, header } from '../store';
import { inputText, inputOf, messageText } from '../state';
import { actions } from '../actions';
import { openCommandPalette, openProjectDialog } from '../overlays';
import { readGroups, toolOf } from '../tool-display';
import { transcriptDensity } from '../transcript-density';
import type { Message, MessageResult, Part, PartBody } from '../protocol';
import { shortNumber, formatTokensPerSecond, formatDuration } from '../format';
import { Markdown } from './markdown';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import { AshLogo } from './brand';
import { ToolDetail } from './tool-call';
import { revealExpansion } from '../reading';

export function Conversation() {
  const allEntries = createMemo(() => {
    conversation.version();
    return ui.session ? facts.history(ui.session).map((m) => m.id) : [];
  });
  const pageSize = 40;
  let viewport!: HTMLDivElement;
  let scrollDragging = false;
  const [expanding, setExpanding] = createSignal(false);
  const history = createMemo((previous?: { session: string | null; ids: string[]; start: number }) => {
    const ids = allEntries();
    const saved = ui.local.historyStart;
    const index = saved ? ids.indexOf(saved) : -1;
    const boundary = index < 0 ? Math.max(0, ids.length - pageSize) : index;
    // Keep already loaded entries visible as new history arrives.
    const loaded = new Set(previous?.session === ui.session ? previous.ids : []);
    const first = ids.findIndex((id) => loaded.has(id));
    const start = first < 0 ? boundary : Math.min(boundary, first);
    return { session: ui.session, ids: ids.slice(start), start };
  });
  const start = () => history().start;
  const entries = () => history().ids;
  createEffect(() => {
    const ids = allEntries();
    if (ui.session && ids.length) ui.local.historyStart = ids[start()];
  });
  const expandHistory = (host: HTMLElement) => {
    if (!ui.session || !start() || expanding() || scrollDragging) return;
    const session = ui.session;
    const anchor = [...host.querySelectorAll<HTMLElement>('.conversation-step')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    const offset = anchor?.getBoundingClientRect().top;
    ui.local.following = false;
    setExpanding(true);
    ui.local.historyStart = allEntries()[Math.max(0, start() - pageSize)];
    conversation.publish();
    requestAnimationFrame(() => {
      if (ui.session === session && anchor?.isConnected && offset !== undefined)
        host.scrollTop += anchor.getBoundingClientRect().top - offset;
      setExpanding(false);
    });
  };
  const reads = createMemo(() => {
    conversation.version();
    return readGroups(
      entries().flatMap((id) => {
        const entry = facts.messages.get(id);
        return entry ? [entry] : [];
      }),
    );
  });
  const active = () => {
    conversation.version();
    return !!ui.current;
  };
  let shown = ui.current;
  let restoring = false;
  createEffect(() => {
    conversation.version();
    const view = ui.current;
    const switched = view !== shown;
    shown = view;
    if (switched) restoring = true;
    requestAnimationFrame(() => {
      if (ui.current !== view) return;
      const host = document.getElementById('conversation');
      if (host && view) {
        if (switched && !view.following) host.scrollTop = view.scrollTop;
        if (view.following && performance.now() >= view.tailHoldUntil && !window.getSelection()?.toString())
          host.scrollTop = host.scrollHeight;
      }
      restoring = false;
    });
  });
  const updateScroll = (host: HTMLElement) => {
    if (restoring) return;
    const atBottom = host.scrollHeight - host.clientHeight - host.scrollTop <= 24;
    ui.local.scrollTop = host.scrollTop;
    if (!atBottom || scrollDragging) ui.local.following = false;
    else if (performance.now() >= ui.local.tailHoldUntil) ui.local.following = true;
    document.getElementById('scroll-bottom')?.classList.toggle('hidden', atBottom);
    if (host.scrollTop <= 96 && !ui.local.following) expandHistory(host);
  };
  return (
    <ScrollArea
      id="conversation"
      ref={(element) => (viewport = element)}
      class="conversation"
      tabIndex={0}
      aria-label="会话历史"
      onScroll={(event) => updateScroll(event.currentTarget)}
      onScrollDragChange={(dragging) => {
        scrollDragging = dragging;
        if (dragging) ui.local.following = false;
        else updateScroll(viewport);
      }}
      onWheel={(event) => {
        if (event.deltaY < 0) {
          ui.local.following = false;
          if (event.currentTarget.scrollTop <= 96) expandHistory(event.currentTarget);
        }
      }}
    >
      <Show
        when={(() => {
          conversation.version();
          return ui.local.pendingCopy;
        })()}
      >
        <Button class="secondary-button" onClick={() => actions.confirmCopy()}>
          确认上次复制结果
        </Button>
      </Show>
      <Show
        when={(() => {
          conversation.version();
          return ui.local.pendingBranch;
        })()}
      >
        <Button class="secondary-button" onClick={() => actions.confirmBranch()}>
          确认上次分支结果
        </Button>
      </Show>
      <Show
        when={(() => {
          conversation.version();
          return ui.view?.origin;
        })()}
      >
        {(origin) => (
          <Button
            class="secondary-button"
            onClick={() => {
              if (ui.project) actions.navigate(ui.project, origin().session_id);
            }}
          >
            打开源会话
          </Button>
        )}
      </Show>
      <Show
        when={active()}
        fallback={
          <div class="welcome">
            <AshLogo />
            <h2>从一个想法开始</h2>
            <p>打开项目，和 Ash 一起把想法变成代码。</p>
            <div class="welcome-actions">
              <Button class="primary-button" onClick={openProjectDialog}>
                <Icon name="folder" />
                打开项目
              </Button>
              <Button
                class="icon-button"
                onClick={openCommandPalette}
                aria-label="搜索会话与命令"
                title="搜索会话与命令"
              >
                <Icon name="search" />
              </Button>
            </div>
            <span class="welcome-shortcut">选择左侧项目，或打开一个新目录</span>
          </div>
        }
      >
        <Show when={start() > 0}>
          <div class="history-loader">
            <Button
              class="history-load-button"
              disabled={expanding()}
              onClick={(event) => {
                const host = event.currentTarget.closest<HTMLElement>('#conversation');
                if (host) expandHistory(host);
              }}
            >
              <Show when={expanding()} fallback={<Icon name="up" />}>
                <Spinner />
              </Show>
              更早的记录
            </Button>
          </div>
        </Show>
        <Show
          when={(() => {
            conversation.version();
            return !!ui.session && !ui.local.loaded;
          })()}
        >
          <p class="resource-empty" role="status">
            <Spinner /> 正在加载会话…
          </p>
        </Show>
        <Show
          when={
            !entries().length &&
            (() => {
              conversation.version();
              return ui.draft || ui.local.loaded;
            })()
          }
        >
          <div class="welcome draft-welcome">
            <AshLogo />
            <h2>想做点什么？</h2>
            <p>描述任务，剩下的交给 Ash。</p>
            <div class="suggestion-grid">
              <For
                each={
                  [
                    { icon: 'code', label: '了解项目', text: '帮我了解这个项目的结构和主要功能' },
                    { icon: 'search', label: '排查问题', text: '检查这个项目，找出需要修复的问题' },
                    { icon: 'pencil', label: '改进代码', text: '审查代码并提出具体的改进建议' },
                  ] as const
                }
              >
                {(item) => (
                  <Button
                    class="suggestion"
                    onClick={() => {
                      ui.local.message = item.text;
                      actions.inputChanged();
                      document.getElementById('message-input')?.focus();
                    }}
                  >
                    <Icon name={item.icon} />
                    {item.label}
                  </Button>
                )}
              </For>
            </div>
          </div>
        </Show>
        <For each={entries()}>
          {(id) => {
            const initial = facts.messages.get(id)!;
            const entry = createMemo(() => {
              conversation.version();
              return facts.messages.get(id) ?? initial;
            });
            return (
              <MessageRow
                message={entry()}
                reads={reads()}
                latest={allEntries().findLast((id) => facts.messages.get(id)?.role === 'assistant') === id}
              />
            );
          }}
        </For>
      </Show>
    </ScrollArea>
  );
}
type StepKind = 'input' | 'text' | 'thought' | 'tool' | 'summary';

function Step(props: { kind: StepKind; children: JSX.Element; actions?: JSX.Element; user?: boolean }) {
  return (
    <div class="conversation-step" classList={{ 'user-step': props.user }} data-step={props.kind}>
      <div class="step-content">{props.children}</div>
      <Show when={props.actions}>
        <div class="step-actions">{props.actions}</div>
      </Show>
    </div>
  );
}
function CopyStep(props: { text: string }) {
  return (
    <Show when={props.text}>
      <Button class="step-action" aria-label="复制" title="复制" onClick={() => actions.copyText(props.text)}>
        <Icon name="copy" />
      </Button>
    </Show>
  );
}
function resultLabel(result?: MessageResult): string {
  switch (result?.kind) {
    case 'failed':
      return `Failed: ${result.error}`;
    case 'cancelled':
      return 'Cancel';
    case 'interrupted':
      return 'Interrupted';
    case 'truncated':
      return 'Truncated';
    case 'stopped':
      return result.reason === 'max_tokens' ? 'Limit reached' : 'Worked';
    case 'yielded':
      return 'Worked';
    case undefined:
      return '';
  }
}
function phaseLabel(message: Message) {
  const last = message.parts.findLast(
    ({ body }) => (body.kind !== 'reasoning' && body.kind !== 'text') || !!body.text,
  );
  return last?.body.kind === 'reasoning' ? 'Thinking' : 'Working';
}
function MessageRow(props: { message: Message; reads: ReturnType<typeof readGroups>; latest: boolean }) {
  const busy = () => {
    header.version();
    return !!ui.local.actionBusy || !!ui.local.pendingBranch || !ui.ready;
  };
  const running = createMemo(() => props.message.execution?.kind === 'running');
  const startedAt = createMemo(() => Date.parse(props.message.execution?.started_at ?? ''));
  const [now, setNow] = createSignal(Date.now());
  createEffect(() => {
    if (!running() || !Number.isFinite(startedAt())) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    onCleanup(() => clearInterval(timer));
  });
  const elapsed = createMemo(() => {
    const execution = props.message.execution;
    const end = execution?.kind === 'finished' ? Date.parse(execution.finished_at) : now();
    return formatDuration(Math.max(0, end - startedAt()));
  });
  const result = () => {
    const e = props.message.execution;
    return e?.kind === 'finished' ? e.result : undefined;
  };
  const text = () => messageText(props.message);
  const label = () => (running() ? phaseLabel(props.message) : resultLabel(result()));
  const concise = () => transcriptDensity() === 'concise';
  const canToggle = createMemo(
    () => concise() && segments(props.message.parts, running()).some((row) => row.kind === 'process'),
  );
  const [open, setOpen] = createSignal(running() || !concise());
  createEffect(
    on(
      () => [transcriptDensity(), running()] as const,
      ([mode, live], previous) => {
        if (mode !== 'concise') setOpen(true);
        else if (!previous || previous[0] !== mode || previous[1] !== live) setOpen(live);
      },
    ),
  );
  const ids = createMemo(() => props.message.parts.map((p) => p.id));
  const toolCount = createMemo(() => props.message.parts.filter((part) => part.body.kind === 'tool').length);
  return (
    <div
      class="conversation-entry"
      data-kind={props.message.role === 'user' ? 'input' : 'output'}
      data-message={props.message.id}
      id={`message-${props.message.id}`}
      aria-busy={running()}
    >
      <Show
        when={props.message.role === 'user'}
        fallback={
          <div
            class="conversation-message assistant-message"
            classList={{
              concise: concise(),
              'has-copy-text': !running() && !!text().trim(),
            }}
          >
            <Transcript message={props.message} streaming={running()} reads={props.reads} open={open()} />
            <Show when={props.message.execution}>
              {(execution) => (
                <StatusContent
                  label={label()}
                  running={running()}
                  failed={result()?.kind === 'failed'}
                  elapsed={elapsed()}
                  execution={execution()}
                  tools={toolCount()}
                  toggle={canToggle()}
                  open={open()}
                  onToggle={() => {
                    const next = !open();
                    setOpen(next);
                    if (next) revealExpansion(document.getElementById(`message-${props.message.id}`));
                  }}
                />
              )}
            </Show>
            <Show when={result()?.kind === 'failed' && props.message.reply_to}>
              <Button
                class="secondary-button"
                disabled={busy()}
                onClick={() => actions.branch('edit', props.message.reply_to!.message_id)}
              >
                重试输入
              </Button>
            </Show>
            <Show
              when={
                props.latest &&
                !running() &&
                (text().trim() ||
                  props.message.parts.some((p) => p.body.kind === 'tool' || p.body.kind === 'image'))
              }
            >
              <div class="message-actions">
                <CopyStep text={text()} />
                <Show when={props.message.role === 'assistant'}>
                  <Button
                    class="step-action"
                    aria-label="重新生成"
                    title="重新生成"
                    disabled={busy()}
                    onClick={() => actions.branch('regenerate', props.message.id)}
                  >
                    <Icon name="refresh" />
                  </Button>
                </Show>
              </div>
            </Show>
          </div>
        }
      >
        <Step
          kind="input"
          user={!props.message.source}
          actions={
            props.message.source ? undefined : (
              <>
                <Button
                  class="step-action"
                  aria-label="撤回输入"
                  title="撤回编辑"
                  disabled={busy()}
                  onClick={() => actions.branch('edit', props.message.id)}
                >
                  <Icon name="undo" />
                </Button>
                <Button
                  class="step-action"
                  aria-label="从此消息分支"
                  title="从此消息分支"
                  disabled={busy()}
                  onClick={() => actions.branch('fork', props.message.id)}
                >
                  <Icon name="git" />
                </Button>
                <CopyStep text={inputText(inputOf(props.message))} />
              </>
            )
          }
        >
          <For each={ids()}>
            {(id) => {
              const part = () => props.message.parts.find((p) => p.id === id)!;
              return <InputPart part={part()} />;
            }}
          </For>
        </Step>
      </Show>
    </div>
  );
}
function InputPart(props: { part: Part }) {
  if (props.part.body.kind === 'image') {
    const body = () => props.part.body as Extract<PartBody, { kind: 'image' }>;
    return (
      <img
        alt={body().alt ?? '输入图片'}
        loading="lazy"
        src={`data:${body().media_type};base64,${body().data}`}
      />
    );
  }
  const text = () => (props.part.body.kind === 'text' ? props.part.body.text : '');
  return <div class="prose">{text()}</div>;
}
function visiblePart(part: Part) {
  return part.body.kind === 'text' || part.body.kind === 'reasoning' ? !!part.body.text.trim() : true;
}
type Segment = { key: string; kind: 'process'; ids: string[] } | { key: string; kind: 'part' };
/** While running, every part stays in the scroller. Only a finished reply can know its last Text. */
function segments(parts: readonly Part[], running: boolean): Segment[] {
  const visible = parts.filter(visiblePart);
  if (running)
    return visible.length
      ? [{ key: `process:${visible[0].id}`, kind: 'process', ids: visible.map((part) => part.id) }]
      : [];
  const last = visible.at(-1);
  const answer = last?.body.kind === 'text' ? last.id : undefined;
  const rows: Segment[] = [];
  let process: string[] | undefined;
  const flush = () => {
    if (!process) return;
    rows.push({ key: `process:${process[0]}`, kind: 'process', ids: process });
    process = undefined;
  };
  for (const part of visible) {
    if (part.id === answer || part.body.kind === 'summary') {
      flush();
      rows.push({ key: part.id, kind: 'part' });
    } else (process ??= []).push(part.id);
  }
  flush();
  return rows;
}
function StatusContent(props: {
  label: string;
  running: boolean;
  failed: boolean;
  elapsed: string;
  execution: NonNullable<Message['execution']>;
  tools: number;
  toggle: boolean;
  open: boolean;
  onToggle: () => void;
}) {
  return (
    <div
      class="message-status"
      classList={{ 'message-status-toggle': props.toggle }}
      role={props.toggle ? 'button' : undefined}
      tabIndex={props.toggle ? 0 : undefined}
      aria-expanded={props.toggle ? props.open : undefined}
      aria-label={props.toggle ? (props.open ? '收起过程' : '展开过程') : undefined}
      title={props.toggle ? (props.open ? '收起过程' : '展开过程') : undefined}
      onClick={() => props.toggle && props.onToggle()}
      onKeyDown={(event) => {
        if (!props.toggle || (event.key !== 'Enter' && event.key !== ' ')) return;
        event.preventDefault();
        props.onToggle();
      }}
    >
      <span
        class="message-result"
        classList={{
          'text-shimmer': props.running,
          'message-complete': props.label === 'Worked',
          'message-error': props.failed,
        }}
        role={props.failed ? 'alert' : 'status'}
      >
        {props.label}
      </span>
      <span class="message-stats" aria-label="执行统计">
        <Show when={props.elapsed}>
          <span role="timer">{props.elapsed}</span>
        </Show>
        <Show when={props.execution.usage.input_tokens > 0}>
          <span>{shortNumber(props.execution.usage.input_tokens)} in</span>
        </Show>
        <Show when={props.execution.usage.output_tokens > 0}>
          <span>{shortNumber(props.execution.usage.output_tokens)} out</span>
        </Show>
        <Show when={props.tools > 0}>
          <span>{shortNumber(props.tools)} tools</span>
        </Show>
        <Show when={props.execution.usage.output_tokens > 0 && props.execution.usage.generation_ms > 0}>
          <span>
            {formatTokensPerSecond(props.execution.usage.output_tokens, props.execution.usage.generation_ms)}{' '}
            tok/s
          </span>
        </Show>
      </span>
    </div>
  );
}
function Transcript(props: {
  message: Message;
  streaming: boolean;
  reads: ReturnType<typeof readGroups>;
  open: boolean;
}) {
  // Parts own their components; changing process groups only moves their existing nodes.
  const parts = mapArray(
    () => props.message.parts.map((part) => part.id),
    (id) => {
      const content = children(() => (
        <PartStep
          part={props.message.parts.find((part) => part.id === id)}
          streaming={props.streaming}
          reads={props.reads}
        />
      ));
      onCleanup(() => {
        for (const node of content.toArray()) if (node instanceof Element) node.remove();
      });
      return { id, content };
    },
  );
  const content = createMemo(() => new Map(parts().map((part) => [part.id, part.content])));
  const rows = createMemo(() => segments(props.message.parts, props.streaming));
  const concise = () => transcriptDensity() === 'concise';
  return (
    <div class="transcript">
      <Show
        when={concise()}
        fallback={<For each={parts()}>{(part) => <PartMount content={part.content()} />}</For>}
      >
        <For each={rows().map((item) => item.key)}>
          {(key) => {
            const current = () => rows().find((item) => item.key === key)!;
            const process = () => {
              const item = current();
              return item.kind === 'process' ? item.ids : undefined;
            };
            return (
              <Show when={process()} fallback={<PartMount content={content().get(key)?.()} />}>
                {(ids) => (
                  <ProcessWindow
                    parts={props.message.parts}
                    hidden={!props.open}
                    follow={props.open && props.streaming}
                  >
                    <For each={ids()}>{(id) => <PartMount content={content().get(id)?.()} />}</For>
                  </ProcessWindow>
                )}
              </Show>
            );
          }}
        </For>
      </Show>
    </div>
  );
}
function PartMount(props: { content: JSX.Element }) {
  return <div class="part-mount">{props.content}</div>;
}
function ProcessWindow(props: {
  parts: readonly Part[];
  children: JSX.Element;
  hidden: boolean;
  follow: boolean;
}) {
  let host!: HTMLDivElement;
  let stick = true;
  let scrollTop = 0;
  let frame = 0;
  const following = createMemo(() => props.follow);
  const follow = () => {
    frame = 0;
    if (!following() || !stick || !host) return;
    const selection = window.getSelection();
    if (selection?.toString() && selection.anchorNode && host.contains(selection.anchorNode)) return;
    host.scrollTop = host.scrollHeight;
  };
  createEffect(() => {
    props.parts;
    if (!following()) return;
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(follow);
  });
  onCleanup(() => cancelAnimationFrame(frame));
  return (
    <div
      class="process-window"
      hidden={props.hidden}
      ref={host}
      onScroll={() => {
        const top = host.scrollTop;
        if (following() && top !== scrollTop) stick = host.scrollHeight - host.clientHeight - top <= 24;
        scrollTop = top;
      }}
      onWheel={(event) => {
        if (!following() || !host) return;
        const upward = event.deltaY < 0;
        const atTop = host.scrollTop <= 0;
        const atBottom = host.scrollHeight - host.clientHeight - host.scrollTop <= 1;
        if ((upward && !atTop) || (!upward && !atBottom)) event.stopPropagation();
      }}
    >
      {props.children}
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
    default:
      return 'text';
  }
}
function PartStep(props: { part?: Part; streaming: boolean; reads: ReturnType<typeof readGroups> }) {
  const visible = () => {
    const part = props.part;
    if (!part) return;
    const absorbed =
      part.body.kind === 'tool' &&
      part.body.name === 'read' &&
      part.body.progress.kind === 'finished' &&
      !(props.reads.get(part.id)?.length ?? 1);
    return absorbed ? undefined : part;
  };
  return (
    <Show when={visible()}>
      {(part) => (
        <Step kind={stepKind(part())}>
          <PartContent part={part()} streaming={props.streaming} reads={props.reads} />
        </Step>
      )}
    </Show>
  );
}
function PartContent(props: { part: Part; streaming: boolean; reads: ReturnType<typeof readGroups> }) {
  switch (props.part.body.kind) {
    case 'text': {
      const text = () => (props.part.body.kind === 'text' ? props.part.body.text : '');
      return (
        <Show when={text()}>
          <div data-part={props.part.id}>
            <Markdown text={text()} streaming={props.streaming} directory={ui.project?.directory} />
          </div>
        </Show>
      );
    }
    case 'reasoning': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'reasoning' }>;
      return (
        <Show when={body().text}>
          <details
            class="thought-block"
            data-part={props.part.id}
            onToggle={(event) => revealExpansion(event.currentTarget)}
          >
            <summary class="disclosure-trigger">Thinking · {body().elapsed_seconds}s</summary>
            <div class="disclosure-content">
              <Markdown text={body().text} streaming={props.streaming} />
            </div>
          </details>
        </Show>
      );
    }
    case 'tool': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'tool' }>;
      const tool = createMemo(() => toolOf(props.part)!);
      const finished = () => body().progress.kind === 'finished';
      return (
        <div data-part={props.part.id}>
          <ToolDetail
            tool={tool()}
            calls={finished() ? (props.reads.get(props.part.id) ?? [tool()]) : undefined}
            directory={ui.project?.directory}
            running={!finished()}
          />
        </div>
      );
    }
    case 'summary': {
      const text = () => (props.part.body.kind === 'summary' ? props.part.body.text : '');
      return (
        <details
          class="summary-card"
          data-part={props.part.id}
          onToggle={(event) => revealExpansion(event.currentTarget)}
        >
          <summary class="disclosure-trigger">上下文摘要</summary>
          <Markdown text={text()} />
        </details>
      );
    }
    case 'image':
      return <InputPart part={props.part} />;
  }
}
