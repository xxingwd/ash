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
import { conversation, facts, header, interactionLocked } from '../store';
import { usePane, type PaneBinding } from '../session-context';
import { directoryOf, projectOf, sessionIdOf, sessionOf, targetReady, viewOf } from '../pane-target';
import { inputText, inputOf, messageText } from '../state';
import { actions } from '../actions';
import { openCommandPalette, openProjectDialog } from '../overlays';
import { readGroups } from '../tool-display';
import { transcriptDensity } from '../transcript-density';
import type { Message, MessageResult, Part } from '../protocol';
import { shortNumber, formatTokensPerSecond, formatDuration } from '../format';
import { Markdown } from './markdown';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import { AshLogo } from './brand';
import { InputPart, PartStep, Step } from './step';
import { revealExpansion } from '../reading';

function originOf(pane: PaneBinding) {
  const view = viewOf(pane.target());
  return view ? { paneId: pane.paneId, view } : null;
}

export function Conversation() {
  const pane = usePane();
  const allEntries = createMemo(() => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    return session ? facts.history(session).map((m) => m.id) : [];
  });
  const pageSize = 40;
  let viewport!: HTMLDivElement;
  let scrollDragging = false;
  const [expanding, setExpanding] = createSignal(false);
  const history = createMemo((previous?: { session: string | null; ids: string[]; start: number }) => {
    const ids = allEntries();
    const session = sessionIdOf(pane.target());
    const saved = pane.reading().historyStart;
    const index = saved ? ids.indexOf(saved) : -1;
    const boundary = index < 0 ? Math.max(0, ids.length - pageSize) : index;
    // Keep already loaded entries visible as new history arrives.
    const loaded = new Set(previous?.session === session ? previous.ids : []);
    const first = ids.findIndex((id) => loaded.has(id));
    const start = first < 0 ? boundary : Math.min(boundary, first);
    return { session, ids: ids.slice(start), start };
  });
  const start = () => history().start;
  const entries = () => history().ids;
  createEffect(() => {
    const ids = allEntries();
    const session = sessionIdOf(pane.target());
    if (session && ids.length) pane.reading().historyStart = ids[start()];
  });
  const expandHistory = (host: HTMLElement) => {
    const session = sessionIdOf(pane.target());
    if (!session || !start() || expanding() || scrollDragging) return;
    const anchor = [...host.querySelectorAll<HTMLElement>('.conversation-step')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    const offset = anchor?.getBoundingClientRect().top;
    pane.reading().following = false;
    setExpanding(true);
    pane.reading().historyStart = allEntries()[Math.max(0, start() - pageSize)];
    conversation.publish();
    requestAnimationFrame(() => {
      if (sessionIdOf(pane.target()) === session && anchor?.isConnected && offset !== undefined)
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
    return !!viewOf(pane.target());
  };
  let shown = viewOf(pane.target());
  let restoring = false;
  createEffect(() => {
    conversation.version();
    const view = viewOf(pane.target());
    const reading = pane.reading();
    const switched = view !== shown;
    shown = view;
    if (switched) restoring = true;
    requestAnimationFrame(() => {
      if (viewOf(pane.target()) !== view) return;
      const host = pane.refs.host;
      if (host && view) {
        if (switched && !reading.following) host.scrollTop = reading.scrollTop;
        if (
          reading.following &&
          performance.now() >= reading.tailHoldUntil &&
          !window.getSelection()?.toString()
        )
          host.scrollTop = host.scrollHeight;
      }
      restoring = false;
    });
  });
  createEffect(() => {
    conversation.version();
    const reading = pane.reading();
    const id = reading.jumpTo;
    const host = pane.refs.host;
    if (!id || !host) return;
    const node = host.querySelector(`#${CSS.escape(pane.messageDomId(id))} .conversation-step`);
    if (!node) {
      if (reading.historyStart !== id) {
        reading.historyStart = id;
        conversation.publish();
      }
      return;
    }
    reading.jumpTo = undefined;
    node.scrollIntoView({ block: 'center' });
  });
  const updateScroll = (host: HTMLElement) => {
    if (restoring || !viewOf(pane.target())) return;
    const reading = pane.reading();
    const atBottom = host.scrollHeight - host.clientHeight - host.scrollTop <= 24;
    reading.scrollTop = host.scrollTop;
    if (!atBottom || scrollDragging) reading.following = false;
    else if (performance.now() >= reading.tailHoldUntil) reading.following = true;
    pane.refs.scrollButton?.classList.toggle('hidden', atBottom);
    if (host.scrollTop <= 96 && !reading.following) expandHistory(host);
  };
  return (
    <ScrollArea
      id={pane.domId('conversation')}
      ref={(element) => {
        viewport = element;
        pane.refs.host = element;
      }}
      class="conversation"
      tabIndex={0}
      aria-label="会话历史"
      data-pane={pane.paneId}
      data-session={sessionIdOf(pane.target()) ?? ''}
      onScroll={(event) => updateScroll(event.currentTarget)}
      onScrollDragChange={(dragging) => {
        scrollDragging = dragging;
        if (dragging && viewOf(pane.target())) pane.reading().following = false;
        else updateScroll(viewport);
      }}
      onWheel={(event) => {
        if (event.deltaY < 0 && viewOf(pane.target())) {
          pane.reading().following = false;
          if (event.currentTarget.scrollTop <= 96) expandHistory(event.currentTarget);
        }
      }}
    >
      <Show
        when={(() => {
          conversation.version();
          return viewOf(pane.target())?.pendingCopy;
        })()}
      >
        <Button
          class="secondary-button"
          onClick={() => {
            const origin = originOf(pane);
            if (origin) actions.confirmCopy(origin);
          }}
        >
          确认上次复制结果
        </Button>
      </Show>
      <Show
        when={(() => {
          conversation.version();
          return viewOf(pane.target())?.pendingBranch;
        })()}
      >
        <Button
          class="secondary-button"
          onClick={() => {
            const origin = originOf(pane);
            if (origin) actions.confirmBranch(origin);
          }}
        >
          确认上次分支结果
        </Button>
      </Show>
      <Show
        when={(() => {
          conversation.version();
          return sessionOf(pane.target())?.origin;
        })()}
      >
        {(origin) => (
          <Button
            class="secondary-button"
            onClick={() => {
              const project = projectOf(pane.target());
              if (project) actions.navigate(project, origin().session_id);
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
                const host = event.currentTarget.closest<HTMLElement>('.conversation');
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
            return !!sessionIdOf(pane.target()) && !viewOf(pane.target())?.loaded;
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
              return pane.target().kind === 'draft' || !!viewOf(pane.target())?.loaded;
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
                      const view = viewOf(pane.target());
                      if (!view) return;
                      view.message = item.text;
                      actions.inputChanged(view);
                      pane.refs.input?.focus();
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
  const pane = usePane();
  const busy = () => {
    header.version();
    return (
      interactionLocked(viewOf(pane.target())) ||
      !!viewOf(pane.target())?.pendingBranch ||
      !targetReady(pane.target())
    );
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
  const expandKey = `concise:${props.message.id}`;
  const rememberOpen = (value: boolean) => {
    if (value) pane.reading().expanded.add(expandKey);
    else pane.reading().expanded.delete(expandKey);
  };
  const canToggle = createMemo(
    () => concise() && segments(props.message.parts, running()).some((row) => row.kind === 'process'),
  );
  const [open, setOpen] = createSignal(pane.reading().expanded.has(expandKey) || running() || !concise());
  createEffect(
    on(
      () => [transcriptDensity(), running()] as const,
      ([mode, live], previous) => {
        const next =
          mode !== 'concise'
            ? true
            : !previous || previous[0] !== mode || previous[1] !== live
              ? live
              : open();
        setOpen(next);
        rememberOpen(next);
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
      id={pane.messageDomId(props.message.id)}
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
                  onToggle={(node) => {
                    const next = !open();
                    setOpen(next);
                    rememberOpen(next);
                    if (next) revealExpansion(node.closest('.conversation-entry'));
                  }}
                />
              )}
            </Show>
            <Show when={result()?.kind === 'failed' && props.message.reply_to}>
              <Button
                class="secondary-button"
                disabled={busy()}
                onClick={() => {
                  const origin = originOf(pane);
                  if (origin) actions.branch('edit', props.message.reply_to!.message_id, origin);
                }}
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
                    onClick={() => {
                      const origin = originOf(pane);
                      if (origin) actions.branch('regenerate', props.message.id, origin);
                    }}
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
                  onClick={() => {
                    const origin = originOf(pane);
                    if (origin) actions.branch('edit', props.message.id, origin);
                  }}
                >
                  <Icon name="undo" />
                </Button>
                <Button
                  class="step-action"
                  aria-label="从此消息分支"
                  title="从此消息分支"
                  disabled={busy()}
                  onClick={() => {
                    const origin = originOf(pane);
                    if (origin) actions.branch('fork', props.message.id, origin);
                  }}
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
  onToggle: (node: HTMLElement) => void;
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
      onClick={(event) => props.toggle && props.onToggle(event.currentTarget)}
      onKeyDown={(event) => {
        if (!props.toggle || (event.key !== 'Enter' && event.key !== ' ')) return;
        event.preventDefault();
        props.onToggle(event.currentTarget);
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
  const pane = usePane();
  // Parts own their components; changing process groups only moves their existing nodes.
  const parts = mapArray(
    () => props.message.parts.map((part) => part.id),
    (id) => {
      const content = children(() => (
        <PartStep
          part={props.message.parts.find((part) => part.id === id)}
          streaming={props.streaming}
          reads={props.reads}
          directory={directoryOf(pane.target())}
          expanded={pane.reading().expanded}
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
