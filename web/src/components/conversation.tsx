import { createEffect, createMemo, createSignal, For, Show, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { conversation, facts, ui, header } from '../store';
import { mutateSession } from '../controller';
import { inputText, orderedEntries, historySeq, isPendingUserInput } from '../state';
import { actions } from '../actions';
import { readGroups, previewTool } from '../tool-display';
import type { Entry, Item, ToolCall } from '../protocol';
import { Markdown } from './markdown';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import { AshLogo } from './brand';
import { ToolDetail } from './tool-call';
import { openProjectDialog, openCommandPalette } from '../overlays';

export function Conversation() {
  const allEntries = createMemo(() => {
    conversation.version();
    return ui.session
      ? orderedEntries(facts.entries.values(), ui.session)
          .filter((entry) => !isPendingUserInput(entry))
          .map((e) => e.id)
      : [];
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
        const entry = facts.entries.get(id);
        return entry ? [entry] : [];
      }),
      readBoundaries().ids,
    );
  });
  const previewState = createMemo((previous?: { session: string | null; ids: string[]; latest?: string }) => {
    conversation.version();
    const ids = [...facts.previews.values()]
      .filter((p) => p.session_id === ui.session)
      .map((p) => p.entry_id);
    const prior = previous?.session === ui.session ? previous : undefined;
    // Committing the newest preview must not transfer its copy action back to an older one.
    const latest = ids.findLast((id) => !prior?.ids.includes(id)) ?? prior?.latest;
    return { session: ui.session, ids, latest };
  });
  const previews = () => previewState().ids;
  const lastOutput = createMemo(() => {
    header.version();
    // A committed model response may still be an intermediate tool step in a running turn.
    if (ui.view?.active_turn || previews().length) return undefined;
    return [...entries()].reverse().find((id) => facts.entries.get(id)?.body.kind === 'output');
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
          确认上次复制／分支结果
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
        <Show when={!entries().length && !previews().length}>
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
            const initial = facts.entries.get(id)!;
            const entry = createMemo(() => {
              conversation.version();
              return facts.entries.get(id) ?? initial;
            });
            return <EntryRow entry={entry()} reads={reads()} copyable={id === lastOutput()} />;
          }}
        </For>
        <For each={previews()}>{(id) => <PreviewRow id={id} copyable={id === previewState().latest} />}</For>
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
function PreviewRow(props: { id: string; copyable: boolean }) {
  const preview = () => {
    conversation.version();
    return facts.previews.get(props.id);
  };
  return (
    <div
      class="conversation-entry"
      data-kind="output"
      data-entry={props.id}
      id={`entry-${props.id}`}
      aria-busy="true"
    >
      <AssistantMessage text={preview()?.text ?? ''} copyable={props.copyable}>
        <Show when={preview()?.thought}>
          <Step kind="thought">
            <details class="thought-block" open>
              <summary class="disclosure-trigger">思考中</summary>
              <div class="disclosure-content">
                <Markdown text={preview()?.thought ?? ''} streaming />
              </div>
            </details>
          </Step>
        </Show>
        <Show when={preview()?.text}>
          <Step kind="text">
            <Markdown text={preview()?.text ?? ''} streaming directory={ui.project?.directory} />
          </Step>
        </Show>
        <Show when={preview()?.truncated}>
          <Step kind="notice">
            <p class="empty-copy">仅显示最近的输出；完整结果将在完成后保存。</p>
          </Step>
        </Show>
        <Show when={preview()?.tool}>
          <Step kind="tool">
            <ToolDetail
              tool={previewTool(preview()?.tool ?? null)}
              directory={ui.project?.directory}
              running
            />
          </Step>
        </Show>
      </AssistantMessage>
    </div>
  );
}
function composeDraft(withdrawn: string, draft: string) {
  return draft.trim() ? `${withdrawn}\n\n${draft}` : withdrawn;
}
function focusComposerEnd() {
  const expected = ui.message;
  const input = document.querySelector<HTMLTextAreaElement>('#message-input');
  if (input && input.value !== expected) input.value = expected;
  const place = () => {
    if (ui.message !== expected) return;
    const field = document.querySelector<HTMLTextAreaElement>('#message-input');
    if (!field || field.value !== expected) return;
    field.focus();
    if (!field.disabled) field.setSelectionRange(expected.length, expected.length);
  };
  place();
  requestAnimationFrame(place);
}
function restoreComposer(text: string) {
  ui.message = composeDraft(text, ui.message);
  actions.inputChanged();
  focusComposerEnd();
}
async function recallMessage(text: string, method: string, params: object) {
  const session = ui.session;
  if ((await mutateSession(method, params)) && session === ui.session) restoreComposer(text);
}
function EntryRow(props: { entry: Entry; reads: Map<string, ToolCall[]>; copyable: boolean }) {
  const body = () => props.entry.body;
  const pending = () => {
    const b = body();
    return b.kind === 'input' && b.processing.kind === 'pending';
  };
  const result = () => {
    conversation.version();
    const b = body();
    const id =
      b.kind === 'input' && b.processing.kind === 'turn'
        ? b.processing.turn_id
        : b.kind !== 'input'
          ? b.turn_id
          : null;
    return id ? facts.turns.get(id)?.result : null;
  };
  const busy = () => {
    header.version();
    return !!ui.actionBusy;
  };
  const canWithdraw = () => {
    header.version();
    const b = body();
    return (
      b.kind === 'input' &&
      b.source.kind === 'user' &&
      (b.processing.kind === 'pending' || (historySeq(props.entry) !== null && !ui.view?.active_turn))
    );
  };
  const withdrawInput = () => {
    const b = body();
    if (b.kind !== 'input') return;
    const text = inputText(b.input);
    if (b.processing.kind === 'pending') {
      void recallMessage(text, 'session/withdraw', { entry_id: props.entry.id });
    } else {
      void actions.duplicateSession(
        props.entry.session_id,
        { kind: 'before', entry_id: props.entry.id },
        text,
      );
    }
  };
  const error = () => {
    const value = result();
    return value?.kind === 'failed' ? value.error : undefined;
  };
  return (
    <div
      class="conversation-entry"
      data-kind={body().kind}
      aria-busy="false"
      data-entry={props.entry.id}
      id={`entry-${props.entry.id}`}
    >
      <EntryBody
        entry={props.entry}
        reads={props.reads}
        copyable={props.copyable}
        pending={pending()}
        error={error()}
        inputActions={
          <>
            <Show when={canWithdraw()}>
              <Button
                class="step-action"
                aria-label="撤回输入"
                title="撤回输入"
                disabled={busy()}
                onClick={withdrawInput}
              >
                <Icon name="undo" />
              </Button>
            </Show>
            <Show when={error() && body().kind === 'input'}>
              <Button
                class="step-action"
                aria-label="重试输入"
                title="填回编辑器"
                onClick={() => {
                  const b = body();
                  if (b.kind === 'input') restoreComposer(inputText(b.input));
                }}
              >
                <Icon name="refresh" />
              </Button>
            </Show>
          </>
        }
      />
    </div>
  );
}
function EntryBody(props: {
  entry: Entry;
  reads: Map<string, ToolCall[]>;
  copyable: boolean;
  inputActions: JSX.Element;
  pending: boolean;
  error?: string;
}) {
  const body = () => props.entry.body;
  const input = createMemo(() => {
    const value = body();
    return value.kind === 'input' ? value : undefined;
  });
  const summary = createMemo(() => {
    const value = body();
    return value.kind === 'summary' ? value : undefined;
  });
  const output = createMemo(() => {
    const value = body();
    return value.kind === 'output' ? value : undefined;
  });
  const outputText = createMemo(() => output()?.items.findLast((item) => item.kind === 'text')?.text ?? '');
  return (
    <>
      <Show when={input()}>
        {(b) => (
          <Step
            kind="input"
            user={b().source.kind === 'user'}
            actions={
              b().source.kind === 'user' && (
                <>
                  <Show when={props.pending}>
                    <span class="step-status" role="status">
                      待执行
                    </span>
                  </Show>
                  {props.inputActions}
                  <CopyStep text={inputText(b().input)} />
                </>
              )
            }
          >
            <Show
              when={b().source.kind === 'user'}
              fallback={<Markdown text={inputText(b().input)} directory={ui.project?.directory} />}
            >
              <div class="prose">{inputText(b().input)}</div>
            </Show>
            <For each={b().input.content.filter((c) => c.kind === 'image')}>
              {(image) =>
                image.kind === 'image' ? (
                  <img alt="输入图片" loading="lazy" src={`data:${image.media_type};base64,${image.data}`} />
                ) : null
              }
            </For>
            <Show when={props.error}>
              <p class="step-error resource-error" role="alert">
                {props.error}
              </p>
            </Show>
            <Show when={props.pending && b().source.kind !== 'user'}>
              <span class="step-status" role="status">
                待执行
              </span>
            </Show>
          </Step>
        )}
      </Show>
      <Show when={summary()}>
        {(b) => (
          <Step kind="summary">
            <details class="summary-card">
              <summary class="disclosure-trigger">上下文摘要</summary>
              <Markdown text={b().text} />
            </details>
          </Step>
        )}
      </Show>
      <Show when={output()}>
        {(b) => (
          <AssistantMessage text={outputText()} copyable={props.copyable}>
            <For each={b().items}>{(item) => <OutputItem item={item} reads={props.reads} />}</For>
          </AssistantMessage>
        )}
      </Show>
    </>
  );
}
function AssistantMessage(props: { text: string; copyable: boolean; children: JSX.Element }) {
  return (
    <div class="conversation-message assistant-message" classList={{ 'has-copy-text': !!props.text.trim() }}>
      {props.children}
      <Show when={props.copyable && props.text.trim()}>
        <div class="message-actions">
          <CopyStep text={props.text} />
        </div>
      </Show>
    </div>
  );
}
function OutputItem(props: { item: Item; reads: Map<string, ToolCall[]> }) {
  return (
    <>
      {(() => {
        const item = props.item;
        switch (item.kind) {
          case 'text':
            return (
              <Show when={item.text}>
                <Step kind="text">
                  <Markdown text={item.text} directory={ui.project?.directory} />
                </Step>
              </Show>
            );
          case 'thought':
            return (
              <Step kind="thought">
                <details class="thought-block">
                  <summary class="disclosure-trigger">思考 · {item.elapsed_seconds}s</summary>
                  <div class="disclosure-content">
                    <Markdown text={item.text} />
                  </div>
                </details>
              </Step>
            );
          case 'tool_call':
            return (
              <Show when={item.call.name !== 'read' || (props.reads.get(item.call.id)?.length ?? 1) > 0}>
                <Step kind="tool">
                  <ToolDetail
                    tool={item.call}
                    calls={props.reads.get(item.call.id) ?? [item.call]}
                    directory={ui.project?.directory}
                  />
                </Step>
              </Show>
            );
        }
      })()}
    </>
  );
}
