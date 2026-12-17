import { Button } from '@kobalte/core/button';
import {
  For,
  Show,
  createComputed,
  createEffect,
  createMemo,
  createSignal,
  onCleanup,
  untrack,
  type Accessor,
  type JSX,
} from 'solid-js';
import type { bindSession } from '../session-client';
import type { HistoryCoverage, TranscriptRow } from '../session-state';
import { processGroups } from '../process-groups';
import { IconButton } from './icon-button';
import { Icon } from './icon';
import { StepCopyButton } from './copy-button';
import { ToolCall } from './session-tools';
import { ExecutionProcess } from './execution-process';
import { agentSourceSessionId, CollaborationMessage, InputBody, UserMessageBubble } from './input-detail';
import { Markdown } from './markdown';
import { SummaryDisclosure } from './session-summary';
import { ReasoningDisclosure } from './session-reasoning';
import { ProcessLabel } from './process-disclosure';
import { ReadError, Step } from './step';
import { createDetail } from '../session-detail';
import styles from './session-transcript.module.css';

type HistoryActions = {
  edit: (item: string, regenerate?: boolean) => void;
  copy: (item: string) => void;
  canEdit: boolean;
  busy: boolean;
};

type SessionBinding = ReturnType<typeof bindSession>;

/** Body for an existing SessionPane and workspace, not a route or a watch owner. */
export function SessionTranscript(props: {
  rows: Accessor<readonly TranscriptRow[]>;
  actions?: HistoryActions;
  copy?: Pick<SessionBinding, 'copyAssistant' | 'ready'>;
  message: SessionBinding['message'];
  input?: SessionBinding['input'];
  reasoning: SessionBinding['reasoning'];
  summary: SessionBinding['summary'];
  coverage: Accessor<HistoryCoverage>;
  running: Accessor<boolean>;
  loadOlder?: () => void;
  executionStatus?: JSX.Element;
  tool: SessionBinding['tool'];
  sessionId: string;
  directory?: string;
  hostResources?: boolean;
  inputReading: Map<string, { top: number }>;
  agentName?: (id: string) => string | undefined;
  isDirectChild?: (id: string) => boolean;
}) {
  // A prepend must be visible during anchor restoration. Only defer tail additions.
  const running = createMemo(props.running);
  const snapshot = () => ({ rows: props.rows(), coverage: props.coverage(), running: running() });
  const [view, setView] = createSignal(snapshot());
  createComputed(() => {
    const next = snapshot();
    const current = untrack(view);
    if (next.rows === current.rows && next.coverage === current.coverage && next.running === current.running)
      return;
    if (
      current.running === next.running &&
      current.rows.length &&
      next.rows.length > current.rows.length &&
      next.rows[current.rows.length - 1] === current.rows.at(-1)
    ) {
      const frame = requestAnimationFrame(() => setView(next));
      onCleanup(() => cancelAnimationFrame(frame));
    } else setView(next);
  });
  const copy = createMemo(() => {
    const { closedTails: cuts, ranges } = view().coverage;
    const actions = new Map<string, 'local' | 'resolve'>();
    if (!props.copy?.ready()) return actions;
    let i = 0;
    let candidate: { id: string; position: bigint; text: string; truncated: boolean } | undefined;
    const close = (cut: bigint, observed: boolean) => {
      const last = candidate;
      candidate = undefined;
      if (
        last &&
        (last.truncated || last.text.trim()) &&
        ranges.some(([from, to]) => from <= last.position && cut <= to)
      ) {
        actions.set(last.id, observed && last.position === cut ? 'local' : 'resolve');
      }
    };
    for (const row of view().rows) {
      while (i < cuts.length && cuts[i] < row.position) close(cuts[i++], true);
      const { kind, item } = row.value();
      if (kind !== 'recovering' && item.break_before) close(row.position, false);
      if (kind === 'committed' && item.kind === 'message' && item.submission === null && !item.incomplete)
        candidate = { id: row.id, position: row.position, ...item.content[0] };
    }
    while (i < cuts.length) close(cuts[i++], true);
    return actions;
  });
  const latestInput = createMemo(() => {
    const { rows, coverage } = view();
    const tail = rows.at(-1);
    if (!tail || !copy().has(tail.id)) return;
    for (let i = rows.length - 1; i >= 0; i--) {
      const row = rows[i];
      const { item } = row.value();
      if (item.kind === 'message' && item.submission) {
        if (
          item.source.kind === 'user' &&
          (row.position === 1n || item.break_before) &&
          coverage.ranges.some(([a, b]) => a <= row.position && tail.position <= b)
        )
          return row.id;
        return;
      }
      if (item.break_before) return;
    }
  });
  const layout = createMemo((previous?: ReturnType<typeof processGroups>) =>
    processGroups(view().rows, view().coverage, view().running, previous?.groups),
  );
  const byKey = createMemo(() => new Map(layout().entries.map((entry) => [entry.key, entry])));
  const executionStatus = props.executionStatus;
  const keys = createMemo(() => {
    const entries = layout().entries;
    const keys = entries.map(({ key }) => key);
    if (executionStatus) {
      const reply = entries.findLastIndex(
        (entry) => entry.kind === 'item' && entry.row.kind === 'message' && entry.row.value().kind === 'live',
      );
      keys.splice(reply < 0 ? keys.length : reply, 0, 'execution-status');
    }
    return keys;
  });
  const render = (
    row: TranscriptRow,
    expanded?: Set<string>,
    afterContent?: Accessor<boolean>,
    continuation?: Accessor<boolean>,
  ) => (
    <TextRow
      row={row}
      actions={props.actions}
      regenerate={row === view().rows.at(-1) ? latestInput() : undefined}
      afterContent={afterContent}
      continuation={continuation}
      copy={copy().get(row.id)}
      copyAssistant={props.copy?.copyAssistant}
      message={props.message}
      input={props.input}
      reasoning={props.reasoning}
      summary={props.summary}
      tool={props.tool}
      expanded={expanded}
      sessionId={props.sessionId}
      directory={props.directory}
      hostResources={props.hostResources}
      inputReading={props.inputReading}
      agentName={props.agentName}
      isDirectChild={props.isDirectChild}
    />
  );
  return (
    <For each={keys()}>
      {(key) => {
        if (key === 'execution-status') return executionStatus;
        const initial = byKey().get(key)!;
        if (initial.kind === 'item')
          return render(
            initial.row,
            undefined,
            () => layout().entries[0]?.key !== key,
            () => {
              const entry = byKey().get(key);
              return entry?.kind === 'item' && entry.continuation;
            },
          );
        return (
          <ExecutionProcess
            group={() => layout().groups.get(key.slice('process:'.length))!}
            renderItem={render}
            onNearStart={() => {
              const first = layout().entries[0];
              if (first?.key === key && first.kind === 'process' && first.group.partial) props.loadOlder?.();
            }}
          />
        );
      }}
    </For>
  );
}

function TextRow(props: {
  actions?: HistoryActions;
  regenerate?: string;
  row: TranscriptRow;
  afterContent?: Accessor<boolean>;
  continuation?: Accessor<boolean>;
  copy?: 'local' | 'resolve';
  copyAssistant?: SessionBinding['copyAssistant'];
  message: SessionBinding['message'];
  input?: SessionBinding['input'];
  reasoning: SessionBinding['reasoning'];
  summary: SessionBinding['summary'];
  tool: SessionBinding['tool'];
  expanded?: Set<string>;
  sessionId: string;
  directory?: string;
  hostResources?: boolean;
  inputReading: Map<string, { top: number }>;
  agentName?: (id: string) => string | undefined;
  isDirectChild?: (id: string) => boolean;
}) {
  const value = props.row.value;
  if (props.row.kind === 'tool')
    return (
      <ToolCall
        row={props.row}
        reader={props.tool}
        expanded={props.expanded}
        directory={props.directory}
        hostResources={props.hostResources}
      />
    );
  const message = createMemo(() => {
    const { item } = value();
    return item.kind === 'message' ? item : undefined;
  });
  const reasoning = createMemo(() => {
    const { item } = value();
    return item.kind === 'reasoning' ? item : undefined;
  });
  const summary = createMemo(() => {
    const { item } = value();
    return item.kind === 'summary' ? item : undefined;
  });
  const context = () => {
    const { item } = value();
    return item.kind === 'context' ? item : undefined;
  };
  const error = () => {
    const { item } = value();
    return item.kind === 'error' ? item.message : undefined;
  };
  const assistantText = (item: NonNullable<ReturnType<typeof message>>) => {
    if (item.submission !== null) throw new Error('Expected assistant message');
    return item.content[0];
  };
  const streaming = () => {
    const current = value();
    return current.kind === 'live' && current.item.kind === 'message' && current.item.open_text[0] === 0;
  };
  return (
    <div class="conversation-entry" data-item={props.row.id}>
      <Show
        when={message()}
        fallback={
          <Show
            when={reasoning()}
            fallback={
              <Show
                when={summary()}
                fallback={
                  <Show when={context()} fallback={<p>{error()}</p>}>
                    {(item) => <ProcessLabel>{item().text}</ProcessLabel>}
                  </Show>
                }
              >
                {(item) => (
                  <SummaryDisclosure
                    item={item}
                    row={props.row}
                    reader={props.summary}
                    expanded={props.expanded}
                    directory={props.directory}
                  />
                )}
              </Show>
            }
          >
            {(item) => (
              <ReasoningDisclosure
                item={item}
                row={props.row}
                reader={props.reasoning}
                expanded={props.expanded}
                directory={props.directory}
              />
            )}
          </Show>
        }
      >
        {(item) => (
          <Show
            when={item().submission}
            fallback={
              <AssistantMessage
                row={props.row}
                slot={assistantText(item())}
                streaming={streaming()}
                directory={props.directory}
                reader={props.message}
                copy={props.copy}
                copyAssistant={props.copyAssistant}
                actions={props.actions}
                regenerate={props.regenerate}
              />
            }
          >
            {(submission) => {
              const [expanded, setExpanded] = createSignal(false);
              const truncated = () => item().content.some((part) => part.kind === 'text' && part.truncated);
              const detail = props.input && createDetail(props.row, props.input, expanded);
              const content = () => (expanded() ? detail?.value() : undefined) ?? item().content;
              const bubble = () => (
                <UserMessageBubble
                  sessionId={props.sessionId}
                  itemId={props.row.id}
                  source={item().source}
                  agentName={props.agentName ?? (() => undefined)}
                  content={content()}
                  mode={submission().original_mode}
                  scroll="self"
                  reading={props.inputReading}
                />
              );
              const userText = () =>
                content()
                  .flatMap((part) => (part.kind === 'text' ? [part.text] : []))
                  .join('\n');
              const sender = () => {
                if (!props.continuation?.()) return;
                const id = agentSourceSessionId(item().source);
                return id && props.isDirectChild?.(id) ? id : undefined;
              };
              const [open, setOpen] = createSignal(false);
              return (
                <Show
                  when={item().source.kind === 'user'}
                  fallback={
                    <Show when={sender()} fallback={bubble()}>
                      {(id) => (
                        <CollaborationMessage
                          sender={id()}
                          senderName={() => props.agentName?.(id())}
                          preview={item().content}
                          hasDetail={false}
                          open={open()}
                          setOpen={setOpen}
                        >
                          <InputBody
                            sessionId={props.sessionId}
                            itemId={props.row.id}
                            content={content()}
                            reading={props.inputReading}
                          />
                        </CollaborationMessage>
                      )}
                    </Show>
                  }
                >
                  <div
                    class={styles.userInput}
                    classList={{ [styles.sectionStart]: props.afterContent?.() }}
                    data-user-section={props.row.id}
                  >
                    <Step
                      kind="input"
                      user
                      actions={
                        <>
                          <Show when={(!truncated() || (expanded() && detail?.value())) && userText()}>
                            <StepCopyButton text={userText()} />
                          </Show>
                          <Show
                            when={
                              props.row.value().kind === 'committed' &&
                              (props.row.position === 1n || item().break_before)
                                ? props.actions
                                : undefined
                            }
                          >
                            {(actions) => (
                              <IconButton
                                variant="action"
                                aria-label="撤回到输入框"
                                disabled={!actions().canEdit}
                                onClick={() => actions().edit(props.row.id)}
                              >
                                <Icon name="undo" />
                              </IconButton>
                            )}
                          </Show>
                        </>
                      }
                    >
                      {bubble()}
                      <Show when={truncated() && detail}>
                        <Button
                          class="text-button"
                          aria-expanded={expanded()}
                          onClick={() => setExpanded(!expanded())}
                        >
                          {expanded() ? '收起完整消息' : '查看完整消息'}
                        </Button>
                        <Show when={expanded()}>
                          <Show when={detail?.loading()}>
                            <span role="status">正在读取…</span>
                          </Show>
                          <ReadError text={detail?.error() ?? ''} retry={() => detail?.retry()} />
                        </Show>
                      </Show>
                    </Step>
                  </div>
                </Show>
              );
            }}
          </Show>
        )}
      </Show>
    </div>
  );
}

function AssistantMessage(props: {
  actions?: HistoryActions;
  regenerate?: string;
  row: TranscriptRow;
  slot: { text: string; truncated: boolean };
  streaming: boolean;
  directory?: string;
  reader: SessionBinding['message'];
  copy?: 'local' | 'resolve';
  copyAssistant?: SessionBinding['copyAssistant'];
}) {
  let host!: HTMLDivElement;
  const [near, setNear] = createSignal(false);
  // A committed Item's full text is immutable; only pending reads belong to a connection epoch.
  const [full, setFull] = createSignal<string>();
  const truncated = () => props.slot.truncated && props.row.value().kind === 'committed';
  createEffect(() => {
    if (!truncated() || near()) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) setNear(true);
      },
      { rootMargin: '400px' },
    );
    observer.observe(host);
    onCleanup(() => observer.disconnect());
  });
  const detail = createDetail(props.row, props.reader, () => truncated() && near() && full() === undefined);
  createEffect(() => {
    const text = detail.value();
    if (text !== undefined) setFull(text);
  });
  return (
    <div class="conversation-message assistant-message" ref={host}>
      <Markdown text={full() ?? props.slot.text} streaming={props.streaming} directory={props.directory} />
      <ReadError text={detail.error()} retry={detail.retry} />
      <Show when={props.copy && props.copyAssistant}>
        {(read) => (
          <div class="message-actions">
            <StepCopyButton text={() => read()(props.row, props.copy === 'local', full())} />
            <Show when={props.actions}>
              {(actions) => (
                <>
                  <IconButton
                    variant="action"
                    aria-label="从这里新建会话"
                    disabled={actions().busy}
                    onClick={() => actions().copy(props.row.id)}
                  >
                    <Icon name="message" />
                  </IconButton>
                  <Show when={props.regenerate}>
                    {(id) => (
                      <IconButton
                        variant="action"
                        aria-label="重新生成"
                        disabled={!actions().canEdit}
                        onClick={() => actions().edit(id(), true)}
                      >
                        <Icon name="refresh" />
                      </IconButton>
                    )}
                  </Show>
                </>
              )}
            </Show>
          </div>
        )}
      </Show>
    </div>
  );
}
