import { Button } from '@kobalte/core/button';
import {
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  onMount,
  Show,
  type Accessor,
} from 'solid-js';
import { composerImageType, readComposerFile, type ComposerAttachment } from '../composer-input';
import {
  canRestoreInput,
  draftPayload,
  inputError,
  maxInputBytes,
  maxInputParts,
  restoreInput,
  type createDraft,
} from '../session-draft';
import type { bindSession } from '../session-client';
import type { SessionSummary, InputWithdrawal } from '../session-wire';
import { copySession, editHistory, sharedWorktreeNotice } from '../session-actions';
import type { Models, Project } from '../protocol';
import {
  assignScroll,
  bindTailPause,
  isPlacedScroll,
  atScrollTail,
  preserveSelection,
  restoreReadingAnchor,
  visibleReadingAnchor,
  scrollEnd,
  tailFollowBlocked,
} from '../reading';
import { RpcClient, RpcError } from '../rpc-client';
import { paneDomId } from '../pane-state';
import type { PaneId } from '../pane-state';
import { bindPrimaryInput } from '../overlays';
import { ComposerForm } from './composer-form';
import type { Command } from './command-palette';
import { SessionTranscript } from './session-transcript';
import { PendingInputs } from './pending-inputs';
import { ScrollArea } from './scroll-area';
import { ModelPicker, type ModelSelection } from './model-select';
import { ConfirmDialog } from './confirm-dialog';
import { ReturnToBottom } from './return-to-bottom';
import { BranchPicker } from './branch-picker';
import { MessageStatusLine } from './message-status';
import { createClock } from '../clock';
import { motionOptions } from '../motion';
import { formatDuration } from '../format';
import { DraftWelcome } from './workspace-welcome';

type Binding = ReturnType<typeof bindSession>;

type Props = {
  paneId: PaneId;
  bot?: boolean;
  rpc: RpcClient;
  binding?: Binding;
  project: Accessor<Project | undefined>;
  models: Accessor<Models | undefined>;
  session: Accessor<SessionSummary | undefined>;
  draft: ReturnType<typeof createDraft>;
  onStart: (id: string) => void;
  registerCommands?: (commands: () => Command[]) => () => void;
};

export function Conversation(props: Props) {
  const { rpc, binding, draft } = props;
  const domId = (name: string) => paneDomId(props.paneId, name);
  const { input, save, ready, sending, sendError, setSendError } = draft;
  const { withdrawing, setWithdrawing } = draft;
  const withdrawal = () => input().withdrawal;
  const [readingFiles, setReadingFiles] = createSignal(false);
  const editable = () => ready() && !input().pending && !sending() && control() !== 'session/input';
  const [controlError, setControlError] = createSignal('');
  const [control, setControl] = createSignal<string>();
  const [compacting, setCompacting] = createSignal(false);
  const [modelChange, setModelChange] = createSignal<{
    revision: string;
    epoch: number;
    phase: 'requesting' | 'acknowledged' | 'unknown';
  }>();
  const state = () => binding?.state();
  const agentName = (id: string) => state()?.members.find((member) => member.id === id)?.name;
  const observed = () => (binding?.ready() ? state() : undefined);
  const executionStatus = () => {
    const current = observed();
    if (!current) return;
    if (current.session.status === 'stopping') return '正在停止';
    if (current.execution_id)
      return current.session.current_step?.body.kind === 'summary' ? 'Compacting' : 'Working';
    if (current.session.last_result?.kind === 'cancelled') return '已停止';
  };
  const now = createClock(() => !!observed()?.execution_id);
  const executionElapsed = () => {
    const start = observed()?.session.active_started_at;
    return start && observed()?.execution_id ? formatDuration(Math.max(0, now() - Date.parse(start))) : '';
  };
  const retryLabel = () => {
    const retry = observed()?.retry;
    return retry ? `${retry.error.message} · 正在重试（第 ${retry.attempt}/${retry.max_attempts} 次）` : '';
  };
  const session = () => state()?.session ?? props.session();
  const writable = () =>
    !props.project()?.archived &&
    !session()?.archived &&
    (binding ? binding.ready() : rpc.identity() !== undefined && !!props.project());
  const model = () => {
    if (binding) return session()?.model;
    if (input().pending) return input().model;
    const models = props.models();
    const selected = input().model;
    return models?.choices.some(({ id }) => id === selected) ? selected : models?.current;
  };
  const childModels = createMemo(() => {
    if (!binding) return { model: input().child_model, members: [] };
    const root = session();
    if (!root || root.parent_id) return;
    return {
      rootName: root.title || root.name,
      model: root.child_model,
      members: state()?.members.filter((row) => row.parent_id === root.id) ?? [],
    };
  });
  const hasModelChoice = () => props.models()?.choices.some(({ id }) => id !== model() || !!childModels());
  const modelDisabledTitle = () => {
    if (!editable()) return '确认本次发送后可切换模型';
    if (!binding) return hasModelChoice() ? undefined : '没有其他可用模型';
    const current = state();
    if (modelChange()) return '正在确认模型切换';
    if (!writable() || !current) return '等待会话状态同步';
    if (draft.storageError() || withdrawing() || (withdrawal() && !withdrawal()?.receipt))
      return '确认草稿和撤回状态后可切换模型';
    if (readingFiles() || control() || compacting()) return '当前操作结束后可切换模型';
    if (current.execution_id || current.session.status !== 'idle') return '执行结束后可切换模型';
    const onlyReports =
      current.queue.total === current.queue.entries.length &&
      current.session.queued === current.queue.total &&
      current.queue.entries.every(
        (entry) => entry.mode === 'inject' && entry.source.kind === 'agent_finished',
      );
    if ((current.queue.total || current.session.queued) && !onlyReports)
      return '待执行的输入处理完毕后可切换模型';
    return hasModelChoice() ? undefined : '没有其他可用模型';
  };
  // Only the session observation supplies the selected model. Success plus a
  // newer revision (or a re-opened observation) releases the mutation guard.
  createEffect(() => {
    const pending = modelChange();
    const current = state();
    if (!pending || pending.phase === 'requesting' || !binding?.ready() || !current) return;
    if (rpc.identity() !== pending.epoch || BigInt(current.revision) > BigInt(pending.revision))
      setModelChange(undefined);
  });
  async function chooseModel(choice: ModelSelection) {
    const next = choice.model;
    if (modelDisabledTitle() || (next !== null && !props.models()?.choices.some(({ id }) => id === next)))
      return;
    if (choice.target === 'main' && next === model()) return;
    if (!binding) {
      if (choice.target === 'main') await save({ ...input(), model: choice.model });
      if (choice.target === 'child') await save({ ...input(), child_model: choice.model ?? undefined });
      return;
    }
    const current = state();
    const epoch = rpc.identity();
    if (!current || epoch === undefined) return;
    if (choice.target === 'child' && (current.session.child_model ?? null) === next) return;
    if (choice.target === 'member' && choice.member.model === next) return;
    const pending = { epoch, revision: current.revision, phase: 'requesting' as const };
    setModelChange(pending);
    setControlError('');
    try {
      if (choice.target === 'member') {
        const member = await rpc.call<SessionSummary & { revision: string }>('session/read', {
          session_id: choice.member.id,
        });
        if (!alive) return;
        if (
          rpc.identity() !== epoch ||
          member.id !== choice.member.id ||
          member.parent_id !== current.session.id ||
          member.model !== choice.member.model
        )
          throw new Error('子 Agent 状态已变化，请重新选择');
        await rpc.call<null>('session/setModel', {
          session_id: member.id,
          model: next,
          expected_revision: member.revision,
        });
        if (alive) setModelChange(undefined);
        return;
      }
      await rpc.call<null>(choice.target === 'child' ? 'session/setChildModel' : 'session/setModel', {
        session_id: current.session.id,
        model: next,
        expected_revision: pending.revision,
      });
      if (alive) setModelChange({ ...pending, phase: 'acknowledged' });
    } catch (error) {
      if (!alive) return;
      const unknown = !(error instanceof RpcError) || error.kind === 'OutcomeUnknown';
      setControlError(error instanceof Error ? error.message : String(error));
      setModelChange(unknown && choice.target !== 'member' ? { ...pending, phase: 'unknown' } : undefined);
    }
  }
  const hasInput = () =>
    !!input().pending || !!input().original || !!input().text.trim() || !!input().attachments.length;
  const canSend = () =>
    writable() &&
    ready() &&
    !sending() &&
    !modelChange() &&
    !readingFiles() &&
    !withdrawing() &&
    control() !== 'session/input' &&
    hasInput() &&
    (!!input().pending || !!binding || !!model());

  async function addFiles(files: File[]) {
    if (!files.length || !editable() || readingFiles()) return;
    setReadingFiles(true);
    setSendError('');
    try {
      const attachments = [...input().attachments];
      if (attachments.length + files.length > maxInputParts)
        throw new Error('一条消息最多包含 64 个文字或附件部分。');
      let fileBytes = 0;
      for (const file of files) {
        fileBytes += file.size;
        if (fileBytes > maxInputBytes) throw new Error('文字和附件合计不能超过 8 MiB。');
        const media_type = composerImageType(file);
        if (media_type) {
          if (!file.size) throw new Error(`图片“${file.name}”为空。`);
          attachments.push({ kind: 'image', media_type, data: await readComposerFile(file, 'data') });
        } else {
          if (/[\r\n]/.test(file.name)) throw new Error('附件名称不能包含换行。');
          const text = await readComposerFile(file, 'text');
          if (text.includes('\0')) throw new Error(`暂不支持二进制文件“${file.name}”。`);
          attachments.push({ kind: 'file', name: file.name, text });
        }
        if (!alive || !editable()) return;
      }
      const next = { ...input(), attachments, original: undefined };
      const error = inputError(draftPayload(next));
      if (error) throw new Error(error);
      await save(next);
    } catch (error) {
      if (alive) setSendError(error instanceof Error ? error.message : String(error));
    } finally {
      setReadingFiles(false);
    }
  }

  function removeAttachment(attachment: ComposerAttachment) {
    if (editable() && !readingFiles())
      void save({
        ...input(),
        attachments: input().attachments.filter((item) => item !== attachment),
        original: undefined,
      });
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!canSend()) return;
    const current = state()?.session;
    const target = current
      ? { session: current.id, branch: current.selected_branch_id }
      : { project: props.project()!.id, model: model()! };
    const started = await draft.submit(rpc, target, writable);
    if (started) props.onStart(started);
  }

  async function command(method: string, params: object) {
    const compact = method === 'session/compact';
    if (!writable() || control() || (compact && (compacting() || modelChange()))) return;
    if (compact) setCompacting(true);
    else setControl(method);
    setControlError('');
    try {
      await rpc.call<null>(method, params);
    } catch (error) {
      setControlError(error instanceof Error ? error.message : String(error));
    } finally {
      if (compact) setCompacting(false);
      else setControl(undefined);
    }
  }

  const execution = () => state()?.execution_id;
  const stopping = () => control() === 'session/cancel' || session()?.status === 'stopping';
  const stopPrimary = () => !!execution() && !hasInput() && !sending();
  const canStop = () => writable() && !control() && !!execution() && !stopping();
  const cancelExecution = () => {
    const current = state();
    if (!canStop() || !current?.execution_id) return;
    void command('session/cancel', {
      session_id: current.session.id,
      execution_id: current.execution_id,
    });
  };

  const historyBusy = () =>
    !writable() ||
    !ready() ||
    sending() ||
    !!control() ||
    withdrawing() ||
    !!modelChange() ||
    compacting() ||
    !!state()?.execution_id;
  const canEditHistory = () =>
    !historyBusy() &&
    !withdrawal() &&
    !readingFiles() &&
    !input().pending &&
    !input().edit &&
    !state()?.queue.total &&
    !!state()?.tail_closed;
  async function historyAction<T>(method: string, run: (current: () => boolean) => Promise<T>) {
    const epoch = rpc.identity();
    const current = () => alive && epoch === rpc.identity() && writable();
    setControl(method);
    setControlError('');
    try {
      const result = await run(current);
      if (current()) return result;
    } catch (error) {
      setControlError(error instanceof Error ? error.message : String(error));
    } finally {
      setControl(undefined);
    }
  }
  let draftReturn: Animation | undefined;
  onCleanup(() => draftReturn?.cancel());
  function focusDraft() {
    if (!inputField) return;
    inputField.focus({ preventScroll: true });
    const end = inputField.value.length;
    inputField.setSelectionRange(end, end);
    const form = inputField.form;
    if (!form) return;
    draftReturn?.cancel();
    const timing = motionOptions(form);
    if (timing.duration)
      draftReturn = form.animate(
        [
          { boxShadow: 'inset 0 0 0 1px color-mix(in srgb, var(--text) 35%, transparent)' },
          { boxShadow: 'inset 0 0 0 1px transparent' },
        ],
        { ...timing, id: 'draft-return' },
      );
  }
  const canRegenerate = () => canEditHistory() && canRestoreInput(input());
  const [copyAnchor, setCopyAnchor] = createSignal<string>();
  let copyTrigger: HTMLElement | undefined;
  async function copyHistory(item: string) {
    const session = state()?.session;
    if (!session || historyBusy()) return;
    const id = await historyAction('session/copy', (current) => copySession(rpc, session.id, current, item));
    if (id) props.onStart(id);
  }
  const historyActions = {
    async edit(item: string, regenerate = false) {
      if (regenerate ? !canRegenerate() : !canEditHistory()) return;
      const restored = await historyAction('session/input', (current) =>
        editHistory(rpc, draft, state, current, item, regenerate),
      );
      if (restored) focusDraft();
    },
    copy(item: string) {
      if (!state()?.session.worktree) return copyHistory(item);
      copyTrigger = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
      setControlError('');
      setCopyAnchor(item);
    },
    get canEdit() {
      return canEditHistory();
    },
    get canRegenerate() {
      return canRegenerate();
    },
    get busy() {
      return historyBusy();
    },
  };

  const mayWithdraw = () => writable() && ready() && !sending() && !control() && !withdrawing();
  const canReturnToDraft = () => editable() && !readingFiles() && canRestoreInput(input());
  async function returnToDraft(receipt: InputWithdrawal) {
    if ((await save(restoreInput(input(), receipt))) && alive) focusDraft();
  }
  async function withdraw(item: string) {
    const current = state();
    const saved = withdrawal();
    if (!current || !mayWithdraw() || (saved && (saved.item !== item || saved.receipt))) return;
    const epoch = rpc.identity();
    setWithdrawing(true);
    setControlError('');
    try {
      if (!(await save({ ...input(), withdrawal: { item } })) || rpc.identity() !== epoch) return;
      const receipt = await rpc.call<InputWithdrawal>('session/withdraw', {
        session_id: current.session.id,
        input_item_id: item,
      });
      if (canReturnToDraft()) await returnToDraft(receipt);
      else await save({ ...input(), withdrawal: { item, receipt } });
    } catch (error) {
      if (error instanceof RpcError && error.kind !== 'OutcomeUnknown')
        await save({ ...input(), withdrawal: undefined });
      setControlError(error instanceof Error ? error.message : String(error));
    } finally {
      setWithdrawing(false);
    }
  }

  // Preview the cut locally until session/fork commits the new branch.
  const editAnchor = createMemo(() => {
    const { edit, pending } = input();
    const cut = pending?.request.kind === 'fork' ? pending.request : edit;
    return cut && cut.expected_head === state()?.history_head ? cut.anchor_item_id : undefined;
  });
  const visibleRows = createMemo(() => {
    const rows = binding?.rows() ?? [];
    const anchor = editAnchor();
    if (!anchor) return rows;
    const index = rows.findIndex((row) => row.id === anchor);
    return rows.slice(0, Math.max(0, index));
  });
  const reading = draft.transcriptReading;
  const [historyLoading, setHistoryLoading] = createSignal(false);
  const [historyError, setHistoryError] = createSignal('');
  const initialHistoryLoaded = () => {
    const head = binding?.state()?.history_head;
    if (head == null) return head === null;
    const position = BigInt(head);
    return (
      binding
        ?.rows()
        .findLast((row) => row.position === position)
        ?.value().kind === 'committed'
    );
  };
  let viewport: HTMLDivElement;
  let inputField: HTMLTextAreaElement | undefined;
  let frame = 0;
  const [showBottom, setShowBottom] = createSignal(false);
  function returnToBottom() {
    reading.following = true;
    assignScroll(viewport, scrollEnd(viewport));
    reading.top = viewport.scrollTop;
    setShowBottom(false);
    viewport.focus({ preventScroll: true });
    scheduleReading();
  }
  let dragging = false;
  let placed = false;
  let alive = true;
  function prepend(apply: () => void) {
    if (!alive) return;
    const visible = visibleReadingAnchor(viewport);
    preserveSelection(viewport, apply);
    if (visible?.element.isConnected)
      assignScroll(
        viewport,
        viewport.scrollTop +
          visible.element.getBoundingClientRect().top -
          viewport.getBoundingClientRect().top -
          visible.anchor.offset,
      );
    if (placed) {
      reading.top = viewport.scrollTop;
      reading.anchor = visibleReadingAnchor(viewport)?.anchor;
    }
  }
  async function loadOlder() {
    if (!binding?.canLoadOlder() || historyLoading()) return;
    setHistoryError('');
    const pending = binding.loadOlder(prepend);
    if (!pending) return;
    setHistoryLoading(true);
    try {
      await pending;
    } catch (error) {
      if (alive) setHistoryError(String(error));
    } finally {
      if (alive) {
        setHistoryLoading(false);
        scheduleReading();
      }
    }
  }
  function scheduleReading() {
    if (frame || !alive) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      const height = viewport?.clientHeight;
      if (!height || tailFollowBlocked(dragging)) return;
      if (!reading.following && !initialHistoryLoaded()) return;
      if (reading.following) assignScroll(viewport, scrollEnd(viewport));
      else if (!placed) {
        const result = restoreReadingAnchor(viewport, reading, !!binding?.canLoadOlder());
        if (result === 'pending') {
          if (!historyError()) void loadOlder();
          return;
        }
        placed = true;
      }
      reading.top = viewport.scrollTop;
      reading.anchor = visibleReadingAnchor(viewport)?.anchor;
      setShowBottom(!reading.following && scrollEnd(viewport) - reading.top > Math.min(120, height / 3));
      const nearStart = reading.following
        ? scrollEnd(viewport) <= 1
        : viewport.scrollTop <= Math.min(480, height / 2);
      if (nearStart && !historyError()) void loadOlder();
    });
  }
  createEffect(
    on(
      () => rpc.identity(),
      () => setHistoryError(''),
    ),
  );
  createEffect(() => {
    visibleRows();
    binding?.canLoadOlder();
    initialHistoryLoaded();
    scheduleReading();
  });
  onMount(() => {
    if (props.paneId === 'primary' && inputField) onCleanup(bindPrimaryInput(inputField));
    const release = bindTailPause(viewport, () => {
      reading.following = false;
    });
    document.addEventListener('selectionchange', scheduleReading);
    onCleanup(() => {
      alive = false;
      release();
      document.removeEventListener('selectionchange', scheduleReading);
      cancelAnimationFrame(frame);
    });
  });

  if (props.registerCommands) {
    const release = props.registerCommands(() => {
      const current = state();
      if (!current) return [];
      const resume =
        current.queue.paused || (!props.bot && current.session.status === 'idle' && current.queue.total > 0);
      return [
        {
          id: resume ? 'queue-resume' : 'queue-pause',
          label: resume ? '恢复队列' : '暂停队列',
          detail: '控制当前会话队列',
          disabled: !writable() || !!control(),
          run: () =>
            void command(resume ? 'session/resume' : 'session/stop', {
              root_id: current.session.root_id,
            }),
        },
        {
          id: 'compact',
          label: '压缩会话历史',
          detail: '整理当前会话上下文',
          disabled:
            !writable() ||
            !!control() ||
            !!modelChange() ||
            compacting() ||
            current.session.status !== 'idle' ||
            !!current.execution_id ||
            !!current.queue.total ||
            !current.history_head,
          run: () =>
            void command('session/compact', {
              session_id: current.session.id,
              expected_revision: current.revision,
            }),
        },
      ];
    });
    onCleanup(release);
  }

  return (
    <>
      <ConfirmDialog
        open={!!copyAnchor()}
        title="从这里新建会话"
        confirmLabel="新建会话"
        busyLabel="正在复制…"
        busy={control() === 'session/copy'}
        disabled={historyBusy()}
        error={controlError()}
        onClose={() => setCopyAnchor(undefined)}
        onCloseAutoFocus={() => copyTrigger?.focus({ preventScroll: true })}
        onSubmit={(event) => {
          event.preventDefault();
          const item = copyAnchor();
          if (item) void copyHistory(item);
        }}
      >
        <Show when={state()?.session.worktree}>{(tree) => sharedWorktreeNotice(tree().branch)}</Show>
      </ConfirmDialog>
      <Show when={controlError()}>
        {(message) => (
          <p class="notice" role="alert">
            {message()}
          </p>
        )}
      </Show>
      <div class="transcript-frame">
        <ScrollArea
          id={domId('conversation')}
          class="conversation"
          ref={(node) => {
            viewport = node;
          }}
          onSizeChange={scheduleReading}
          onScroll={(event) => {
            if (event.target !== viewport || isPlacedScroll(viewport)) return;
            placed = true;
            reading.top = viewport.scrollTop;
            reading.following = !dragging && atScrollTail(viewport);
            if (!dragging) scheduleReading();
          }}
          onScrollDragChange={(active) => {
            dragging = active;
            reading.following = !active && atScrollTail(viewport);
            if (!active) scheduleReading();
          }}
          aria-label="会话历史"
          tabIndex={0}
        >
          <Show when={historyError()}>
            {(message) => (
              <div class="notice" role="alert">
                {message()} <Button onClick={() => void loadOlder()}>重试读取早期记录</Button>
              </div>
            )}
          </Show>
          <Show when={!binding || (writable() && initialHistoryLoaded() && !binding.rows().length)}>
            <DraftWelcome
              disabled={!editable() || readingFiles()}
              suggest={(text) => {
                void save({ ...input(), text, original: undefined });
                inputField?.focus();
              }}
            />
          </Show>
          <Show when={binding}>
            {(reader) => (
              <SessionTranscript
                rows={visibleRows}
                copy={reader()}
                actions={!props.bot && state()?.session.parent_id === null ? historyActions : undefined}
                coverage={reader().coverage}
                running={() => state()?.tail_closed === false}
                loadOlder={() => {
                  if (!historyError()) void loadOlder();
                }}
                executionStatus={
                  <Show when={executionStatus()}>
                    {(label) => (
                      <div class="conversation-message assistant-message">
                        <MessageStatusLine
                          label={label()}
                          running={!!observed()?.execution_id}
                          elapsed={executionElapsed()}
                          labels={retryLabel() ? [retryLabel()] : []}
                        />
                      </div>
                    )}
                  </Show>
                }
                message={reader().message}
                input={reader().input}
                reasoning={reader().reasoning}
                summary={reader().summary}
                tool={reader().tool}
                sessionId={props.session()!.id}
                directory={props.session()?.worktree?.directory ?? props.project()?.directory}
                inputReading={draft.inputReading}
                agentName={agentName}
              />
            )}
          </Show>
        </ScrollArea>
        <Show when={binding}>
          <ReturnToBottom id={domId('scroll-bottom')} visible={showBottom()} onClick={returnToBottom} />
        </Show>
      </div>
      <Show when={binding}>
        {(reader) => (
          <PendingInputs
            rpc={rpc}
            binding={reader()}
            agentName={agentName}
            enabled={() => writable() && !control()}
            command={command}
            withdraw={withdraw}
            withdrawalEnabled={() => mayWithdraw() && !withdrawal()}
          />
        )}
      </Show>
      <Show when={!withdrawing() && withdrawal()}>
        {(pending) => (
          <div class="notice" role="status">
            <Show
              when={pending().receipt}
              fallback={
                <Button disabled={!mayWithdraw()} onClick={() => void withdraw(pending().item)}>
                  确认上次撤回
                </Button>
              }
            >
              {(receipt) => (
                <Button
                  class="text-button"
                  disabled={!canReturnToDraft()}
                  onClick={() => void returnToDraft(receipt())}
                >
                  恢复到草稿
                </Button>
              )}
            </Show>
          </div>
        )}
      </Show>
      <Show when={draft.storageError() || sendError()}>
        {(error) => (
          <p class="notice" role="alert">
            {error()}
          </p>
        )}
      </Show>
      <ComposerForm
        ids={{ form: domId('composer'), input: domId('message-input'), send: domId('send') }}
        inputRef={(node) => {
          inputField = node;
        }}
        text={input().text}
        readOnly={!editable()}
        busy={sending() || readingFiles()}
        phase={stopping() ? 'cancelling' : execution() ? 'running' : 'idle'}
        onChange={(text) => {
          if (editable()) void save({ ...input(), text, original: undefined });
        }}
        attachments={{
          scope: draft,
          items: input().attachments,
          disabled: !editable() || readingFiles(),
          onRemove: removeAttachment,
        }}
        picker={{
          maxFiles: Number.POSITIVE_INFINITY,
          disabled: !editable() || readingFiles(),
          onFiles: (files) => void addFiles(files),
        }}
        controls={
          <>
            <Show when={!binding && props.project() && !props.bot}>
              <BranchPicker
                directory={props.project()!.directory}
                branch={input().git_branch}
                disabled={!editable() || !writable()}
                onChange={(next) => {
                  setSendError('');
                  void save({ ...input(), git_branch: next.kind === 'new' ? next : undefined });
                }}
              />
            </Show>
            <ModelPicker
              current={model()}
              childModels={childModels()}
              options={props.models()?.choices ?? []}
              onChange={chooseModel}
              disabledTitle={modelDisabledTitle()}
            />
          </>
        }
        primary={{
          label: stopPrimary()
            ? stopping()
              ? '正在停止'
              : '停止执行'
            : sending()
              ? '正在发送消息'
              : input().pending
                ? '确认上次发送'
                : execution()
                  ? '添加到执行队列'
                  : '发送消息',
          disabled: stopPrimary() ? !canStop() : !canSend(),
          working: stopPrimary() ? stopping() : sending(),
        }}
        stop={
          execution() ? { primary: stopPrimary(), disabled: !canStop(), onClick: cancelExecution } : undefined
        }
        onSubmit={(event) => void submit(event)}
      />
    </>
  );
}
