import { createEffect, createMemo, createSignal, For, Show, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { conversation, facts, ui, header } from '../store';
import { mutateSession } from '../controller';
import { inputText, inputOf, messageText } from '../state';
import { actions } from '../actions';
import { readGroups, toolOf } from '../tool-display';
import type { Message, Part, PartBody } from '../protocol';
import { shortNumber } from '../format';
import { Markdown } from './markdown';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import { AshLogo } from './brand';
import { ToolDetail } from './tool-call';
import { openProjectDialog, openCommandPalette } from '../overlays';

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
    const saved = ui.session ? ui.historyStarts.get(ui.session) : undefined;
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
    if (ui.session && ids.length) ui.historyStarts.set(ui.session, ids[start()]);
  });
  const expandHistory = (host: HTMLElement) => {
    if (!ui.session || !start() || expanding() || scrollDragging) return;
    const session = ui.session;
    const anchor = [...host.querySelectorAll<HTMLElement>('.conversation-step')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    const offset = anchor?.getBoundingClientRect().top;
    ui.following = false;
    setExpanding(true);
    ui.historyStarts.set(session, allEntries()[Math.max(0, start() - pageSize)]);
    conversation.publish();
    requestAnimationFrame(() => {
      if (ui.session === session && anchor?.isConnected && offset !== undefined)
        host.scrollTop += anchor.getBoundingClientRect().top - offset;
      setExpanding(false);
    });
  };
  const readBoundaries = createMemo((previous?: { session: string | null; ids: Set<string> }) => {
    const ids = new Set(previous?.session === ui.session ? previous.ids : []);
    const first = entries()[0];
    if (first) ids.add(first);
    return { session: ui.session, ids };
  });
  const reads = createMemo(() => {
    conversation.version();
    return readGroups(
      entries().flatMap((id) => {
        const entry = facts.messages.get(id);
        return entry ? [entry] : [];
      }),
      readBoundaries().ids,
    );
  });
  const active = () => {
    conversation.version();
    return !!(ui.session || ui.draft);
  };
  createEffect(() => {
    conversation.version();
    requestAnimationFrame(() => {
      const host = document.getElementById('conversation');
      if (host && ui.following && performance.now() >= ui.tailHoldUntil && !window.getSelection()?.toString())
        host.scrollTop = host.scrollHeight;
    });
  });
  const updateScroll = (host: HTMLElement) => {
    const atBottom = host.scrollHeight - host.clientHeight - host.scrollTop <= 24;
    if (!atBottom || scrollDragging) ui.following = false;
    else if (performance.now() >= ui.tailHoldUntil) ui.following = true;
    document.getElementById('scroll-bottom')?.classList.toggle('hidden', atBottom);
    if (host.scrollTop <= 96 && !ui.following) expandHistory(host);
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
        if (dragging) ui.following = false;
        else updateScroll(viewport);
      }}
      onWheel={(event) => {
        if (event.deltaY < 0) {
          ui.following = false;
          if (event.currentTarget.scrollTop <= 96) expandHistory(event.currentTarget);
        }
      }}
    >
      <Show
        when={(() => {
          conversation.version();
          return ui.pendingCopy;
        })()}
      >
        <Button class="secondary-button" onClick={() => actions.confirmCopy()}>
          确认上次复制结果
        </Button>
      </Show>
      <Show
        when={(() => {
          conversation.version();
          return ui.pendingBranch;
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
              if (ui.project) void actions.navigate(ui.project, origin().session_id);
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
        <Show when={!entries().length}>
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
                      ui.message = item.text;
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
type StepKind = 'input' | 'text' | 'thought' | 'tool' | 'summary' | 'notice';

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
function MessageRow(props: { message: Message; reads: ReturnType<typeof readGroups>; latest: boolean }) {
  const busy = () => {
    header.version();
    return !!ui.actionBusy || !!ui.pendingBranch || !ui.ready;
  };
  const running = () => props.message.execution?.kind === 'running';
  const result = () => {
    const e = props.message.execution;
    return e?.kind === 'finished' ? e.result : undefined;
  };
  const text = () => messageText(props.message);
  const ids = createMemo(() => props.message.parts.map((p) => p.id));
  const recall = async () => {
    if (props.message.queue?.kind === 'queued') {
      if (await mutateSession('session/withdraw', { message_id: props.message.id }))
        actions.restoreInput(inputOf(props.message));
    } else await actions.branch('edit', props.message.id);
  };
  const resultLabel = () => {
    const r = result();
    return r?.kind === 'failed'
      ? r.error
      : r?.kind === 'cancelled'
        ? '已取消'
        : r?.kind === 'interrupted'
          ? '执行已中断'
          : r?.kind === 'truncated'
            ? '输出已截断'
            : r?.kind === 'stopped' && r.reason === 'max_tokens'
              ? '达到输出上限'
              : '';
  };
  return (
    <div
      class="conversation-entry"
      data-kind={props.message.role === 'user' ? 'input' : 'output'}
      data-message={props.message.id}
      data-entry={props.message.id}
      id={`message-${props.message.id}`}
      aria-busy={running()}
    >
      <Show
        when={props.message.role === 'user'}
        fallback={
          <div
            class="conversation-message assistant-message"
            classList={{ 'has-copy-text': !!text().trim() }}
          >
            <For each={ids()}>
              {(id) => {
                const part = () => props.message.parts.find((p) => p.id === id)!;
                return <PartView part={part()} streaming={running()} reads={props.reads} />;
              }}
            </For>
            <Show when={running() && !ids().length}>
              <Step kind="notice">
                <span role="status">
                  <Spinner />
                  正在处理
                </span>
              </Step>
            </Show>
            <Show when={resultLabel()}>
              <Step kind="notice">
                <p
                  classList={{ 'resource-error': result()?.kind === 'failed' }}
                  role={result()?.kind === 'failed' ? 'alert' : 'status'}
                >
                  {resultLabel()}
                </p>
              </Step>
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
            <Show when={props.message.execution}>
              {(execution) => (
                <div class="message-usage">
                  <span>
                    {shortNumber(execution().usage.input_tokens)} 输入 ·{' '}
                    {shortNumber(execution().usage.output_tokens)} 输出
                  </span>
                </div>
              )}
            </Show>
            <Show
              when={
                props.latest &&
                (text().trim() ||
                  props.message.parts.some((p) => p.body.kind === 'tool' || p.body.kind === 'image'))
              }
            >
              <div class="message-actions">
                <CopyStep text={text()} />
                <Show when={!running() && props.message.role === 'assistant'}>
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
                <Show when={!props.message.source}>
                  <Button
                    class="step-action"
                    aria-label="撤回输入"
                    title="撤回编辑"
                    disabled={busy()}
                    onClick={recall}
                  >
                    <Icon name="undo" />
                  </Button>
                </Show>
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
function PartView(props: { part: Part; streaming: boolean; reads: ReturnType<typeof readGroups> }) {
  switch (props.part.body.kind) {
    case 'text': {
      const text = () => (props.part.body.kind === 'text' ? props.part.body.text : '');
      return (
        <Show when={text()}>
          <Step kind="text">
            <div data-part={props.part.id}>
              <Markdown text={text()} streaming={props.streaming} directory={ui.project?.directory} />
            </div>
          </Step>
        </Show>
      );
    }
    case 'reasoning': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'reasoning' }>;
      return (
        <Show when={body().text}>
          <Step kind="thought">
            <details class="thought-block" data-part={props.part.id}>
              <summary class="disclosure-trigger">思考 · {body().elapsed_seconds}s</summary>
              <div class="disclosure-content">
                <Markdown text={body().text} streaming={props.streaming} />
              </div>
            </details>
          </Step>
        </Show>
      );
    }
    case 'tool': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'tool' }>;
      const tool = createMemo(() => toolOf(props.part)!);
      const finished = () => body().progress.kind === 'finished';
      return (
        <Show
          when={!finished() || body().name !== 'read' || (props.reads.get(props.part.id)?.length ?? 1) > 0}
        >
          <Step kind="tool">
            <div data-part={props.part.id}>
              <ToolDetail
                tool={tool()}
                calls={finished() ? (props.reads.get(props.part.id) ?? [tool()]) : undefined}
                directory={ui.project?.directory}
                running={!finished()}
              />
            </div>
          </Step>
        </Show>
      );
    }
    case 'summary': {
      const text = () => (props.part.body.kind === 'summary' ? props.part.body.text : '');
      return (
        <Step kind="summary">
          <details class="summary-card" data-part={props.part.id}>
            <summary class="disclosure-trigger">上下文摘要</summary>
            <Markdown text={text()} />
          </details>
        </Step>
      );
    }
    case 'image':
      return (
        <Step kind="text">
          <InputPart part={props.part} />
        </Step>
      );
  }
}
