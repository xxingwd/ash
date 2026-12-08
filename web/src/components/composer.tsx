import { createDelayedLoading } from '../delayed-loading';
import * as AlertDialog from '@kobalte/core/alert-dialog';
import { discardLegacyCreation } from '../session-view';
import { Collapsible } from '@kobalte/core/collapsible';
import { Button } from '@kobalte/core/button';
import { subscriptions } from '../subscriptions';
import { rpc } from '../rpc';
import { queueReader } from '../queue-reader';
import { InputLead } from './input-detail';
import { IconButton } from './icon-button';
import { TextField } from '@kobalte/core/text-field';
import { FileField } from '@kobalte/core/file-field';
import { ModelSelect } from './model-select';
import { SelectField } from './select-field';
import styles from './composer.module.css';
import { actions } from '../actions';
import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show, useContext } from 'solid-js';
import { facts, header, projectName, queue } from '../store';
import { usePane } from '../session-context';
import {
  cancellableTurn,
  projectOf,
  sessionIdOf,
  sessionOf,
  sendReady,
  branchReady,
  viewOf,
} from '../pane-target';
import { readingFor } from '../pane-state';
import { mutateSession } from '../controller';
import { Icon, Spinner } from './icon';
import { ComposerAttachments } from './composer-attachments';
import { bindPrimaryInput, setNotice } from '../overlays';
import { SidebarToggle } from './sidebar-toggle';
import { ScrollArea } from './scroll-area';
import { createListMotion } from '../list-motion';
import { motionOptions } from '../motion';

function paneOrigin(pane: ReturnType<typeof usePane>) {
  const view = viewOf(pane.target());
  return view ? { paneId: pane.paneId, view } : null;
}

export function ConversationHeader(props: { shell?: boolean }) {
  const pane = usePane();
  const shell = () => props.shell !== false;
  const state = createMemo(() => {
    header.version();
    const target = pane.target();
    const session = sessionIdOf(target);
    const view = viewOf(target);
    return {
      project: projectOf(target),
      title: sessionOf(target)?.title || '新会话',
      active: !!view,
      session,
      selected: sessionOf(target)?.selected_branch_id,
      busy: !!view?.pendingBranch || !branchReady(view, sessionOf(target)),
      branches: session ? [...facts.content(session).branches.values()] : [],
      origin: view ? { paneId: pane.paneId, view } : null,
    };
  });
  return (
    <header class="conversation-header">
      <Show when={shell()}>
        <SidebarToggle side="left" />
      </Show>
      <div class="conversation-heading">
        <span
          id={pane.domId('session-project')}
          class="header-project"
          title={state().project?.directory || ''}
        >
          {state().active && state().project ? projectName(state().project!) : ''}
        </span>
        <span class="header-separator" aria-hidden="true">
          /
        </span>
        <h1 id={pane.domId('session-title')} class="conversation-title" title={state().title}>
          <Show when={state().active} fallback={<>工作区</>}>
            {state().title}
          </Show>
        </h1>
      </div>
      <Show when={!pane.readOnly() && state().branches.length > 1}>
        <SelectField
          class={styles.branchSelect}
          variant="outlined"
          label="会话分支"
          value={state().selected ?? ''}
          disabled={state().busy}
          options={state().branches.map((branch, index) => ({
            value: branch.id,
            label: `分支 ${index + 1}`,
          }))}
          onChange={(value) => {
            const origin = state().origin;
            if (origin) void actions.branch('select', value, origin);
          }}
        />
      </Show>
      <Show when={shell()}>
        <SidebarToggle side="right" disabled={!state().project} />
      </Show>
    </header>
  );
}
function PendingInputs() {
  const pane = usePane();
  let list: HTMLOListElement | undefined;
  const motion = createListMotion(
    () => list,
    (node) => node.dataset.pendingEntry!,
  );
  onCleanup(() => motion.dispose());
  const entries = createMemo(() => {
    queue.version();
    const target = pane.target();
    const session = sessionIdOf(target);
    const ids = session
      ? facts
          .content(session)
          .queued()
          .flatMap((turn) => (turn.state.kind === 'pending' ? [turn.state.first_item] : []))
      : [];
    const observation = session ? subscriptions.identity(session) : undefined;
    const branch = sessionOf(target)?.selected_branch_id;
    // An unloaded queue is not an empty baseline. Its first page must not animate as live input.
    const scope =
      observation && session && branch && facts.content(session).hasFirstQueuePage(branch)
        ? `${session}/${observation}/${branch}/${facts.content(session).queueNext()}`
        : undefined;
    motion.beforeUpdate(scope, ids);
    return ids;
  });
  const [loading, setLoading] = createSignal(false);
  const visibleLoading = createDelayedLoading(loading);
  const next = () => {
    queue.version();
    const session = sessionIdOf(pane.target());
    return session ? facts.content(session).queueNext() : null;
  };
  const more = async () => {
    const session = sessionIdOf(pane.target()),
      branch = session && facts.sessions.get(session)?.selected_branch_id;
    if (!session || !branch || !next() || loading()) return;
    setLoading(true);
    try {
      await queueReader.load(session, branch);
    } catch (error) {
      setNotice(error instanceof Error ? error.message : String(error));
    } finally {
      setLoading(false);
    }
  };
  const [expanded, setExpanded] = createSignal(true);
  createEffect(() => {
    if (!expanded()) motion.cancel();
  });
  return (
    <Show when={entries().length}>
      <section class="pending-inputs" aria-label="待执行消息">
        <Collapsible class="pending-collapse" open={expanded()} onOpenChange={setExpanded} forceMount>
          <Collapsible.Trigger
            class="pending-heading"
            aria-label={`${expanded() ? '收起' : '展开'}待执行消息`}
          >
            <Icon name="queue" />
            <span>待执行</span>
            <span class="pending-count">{sessionOf(pane.target())?.queued ?? entries().length}</span>
            <Icon name="chevron" class="pending-chevron" />
          </Collapsible.Trigger>
          <Collapsible.Content class="pending-list-container" hidden={!expanded()}>
            <ScrollArea class="pending-list" aria-label="待执行消息列表">
              <ol
                ref={(node) => {
                  list = node;
                  onCleanup(motion.bind(node));
                }}
                class="pending-list-items"
              >
                <For each={entries()}>
                  {(id, index) => {
                    const [cancelling, setCancelling] = createSignal(false);
                    const [promoting, setPromoting] = createSignal(false);
                    const visibleCancelling = createDelayedLoading(cancelling);
                    const visiblePromoting = createDelayedLoading(promoting);
                    const item = () => {
                      queue.version();
                      return viewOf(pane.target())?.content?.items.get(id);
                    };
                    const message = () => {
                      const body = item()?.body;
                      return body?.kind === 'message' ? body : undefined;
                    };
                    const text = () =>
                      message()
                        ?.content.map((content) => (content.kind === 'text' ? content.text : '[图片]'))
                        .join('\n') ?? '';
                    const canPromote = () => {
                      header.version();
                      const value = item();
                      const turn = value && viewOf(pane.target())?.content?.turns.get(value.turn_id);
                      const session = sessionOf(pane.target());
                      return (
                        !promoting() &&
                        !cancelling() &&
                        rpc.connected &&
                        message()?.source.kind === 'user' &&
                        message()?.submission?.original_mode === 'followup' &&
                        turn?.state.kind === 'pending' &&
                        turn.branch_id === session?.selected_branch_id &&
                        !!session?.active_turn_id &&
                        !session.stopping
                      );
                    };
                    const promote = async () => {
                      if (!canPromote()) return;
                      const value = item();
                      const turn = value && viewOf(pane.target())?.content?.turns.get(value.turn_id);
                      const execution = sessionOf(pane.target())?.active_turn_id;
                      const origin = paneOrigin(pane);
                      if (!turn || !execution || !origin) return;
                      setPromoting(true);
                      try {
                        await mutateSession(
                          'session/promote',
                          { branch_id: turn.branch_id, input_item_id: id, turn_id: execution },
                          origin,
                        );
                      } finally {
                        setPromoting(false);
                      }
                    };
                    const disabled = () => {
                      header.version();
                      return (
                        cancelling() ||
                        promoting() ||
                        !rpc.connected ||
                        !sessionIdOf(pane.target()) ||
                        message()?.source.kind !== 'user'
                      );
                    };
                    const cancel = async () => {
                      if (disabled()) return;
                      const session = sessionIdOf(pane.target());
                      const origin = paneOrigin(pane);
                      if (!session || !origin) return;
                      setCancelling(true);
                      try {
                        await mutateSession(
                          'session/withdraw',
                          { session_id: session, input_item_id: id },
                          origin,
                        );
                      } finally {
                        setCancelling(false);
                      }
                    };
                    return (
                      <li
                        class="pending-input"
                        data-pending-entry={id}
                        aria-busy={cancelling() || promoting()}
                      >
                        <span class="pending-order" aria-hidden="true">
                          {index() + 1}
                        </span>
                        <span class="pending-mode">
                          <InputLead
                            source={message()?.source ?? null}
                            mode={message()?.submission?.original_mode ?? null}
                            inline
                          />
                        </span>
                        <div class="pending-text" title={text()}>
                          {text()}
                        </div>
                        <Show when={canPromote() || promoting()}>
                          <Button
                            class="secondary-button pending-promote"
                            disabled={promoting()}
                            onClick={promote}
                            title="在下一次接收输入时补充，不会中断当前生成或工具"
                          >
                            {visiblePromoting() ? '提交中…' : '补充当前任务'}
                          </Button>
                        </Show>
                        <IconButton
                          type="button"
                          class="icon-button"
                          aria-label="取消待执行消息"
                          tooltip={
                            message()?.source.kind === 'channel'
                              ? '频道输入不能在这里取消'
                              : message()?.source.kind !== 'user'
                                ? 'Agent 投递不能在这里取消'
                                : '取消待执行消息'
                          }
                          disabled={disabled()}
                          onClick={cancel}
                        >
                          <Show when={visibleCancelling()} fallback={<Icon name="close" />}>
                            <Spinner />
                          </Show>
                        </IconButton>
                      </li>
                    );
                  }}
                </For>
              </ol>
            </ScrollArea>
          </Collapsible.Content>
        </Collapsible>
        <Show when={next() && expanded()}>
          <Button class="text-button" disabled={loading()} onClick={more}>
            {visibleLoading() ? '读取中…' : '更多待执行消息'}
          </Button>
        </Show>
      </section>
    </Show>
  );
}
function readFile(file: File, mode: 'data' | 'text') {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = reader.result;
      if (typeof result !== 'string') {
        reject(new Error(`无法读取“${file.name}”。`));
        return;
      }
      resolve(mode === 'data' ? result.split(',')[1] : result);
    };
    reader.onerror = () => reject(new Error(`无法读取“${file.name}”。`));
    if (mode === 'data') reader.readAsDataURL(file);
    else reader.readAsText(file);
  });
}
function FilePickerControls() {
  const context = useContext(FileField.Context);
  return (
    <>
      <FileField.HiddenInput
        tabIndex={-1}
        onChange={(event) => {
          const input = event.currentTarget;
          // Kobalte processes the change after this handler; release its File cache afterwards.
          queueMicrotask(() => {
            input.value = '';
            for (const file of Array.from(context?.acceptedFiles ?? [])) context?.removeFile(file);
          });
        }}
      />
      <FileField.Trigger
        as={IconButton}
        class="icon-button"
        type="button"
        aria-label="添加文件"
        tooltip="添加文件"
      >
        <Icon name="attach" />
      </FileField.Trigger>
    </>
  );
}
function LegacyCreationNotice() {
  const pane = usePane();
  const [open, setOpen] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const view = () => viewOf(pane.target());
  let reviewed: ReturnType<NonNullable<ReturnType<typeof view>>['legacyCreation']> = null;
  let owner: NonNullable<ReturnType<typeof view>> | null = null;
  return (
    <Show when={view()?.legacyCreation()}>
      {(legacy) => (
        <div class="read-error" role="alert">
          旧版创建操作结果未知。请先核对会话 {legacy().value.session_id}；草稿已保留，确认前不能发送。{' '}
          <Button
            class="text-button"
            onClick={() => {
              owner = view();
              reviewed = legacy();
              setError('');
              setOpen(true);
            }}
          >
            核对并清除记录
          </Button>
          <AlertDialog.Root
            open={open()}
            onOpenChange={(value) => {
              if (!busy()) setOpen(value);
            }}
            translations={{ dismiss: '取消' }}
          >
            <AlertDialog.Portal>
              <AlertDialog.Overlay class="dialog-overlay" />
              <AlertDialog.Content class="dialog-content">
                <form
                  onSubmit={(event) => {
                    event.preventDefault();
                    const target = owner;
                    const record = reviewed;
                    if (!target || !record || busy()) return;
                    setBusy(true);
                    setError('');
                    void discardLegacyCreation(target, record)
                      .then(() => setOpen(false))
                      .catch((cause: unknown) => {
                        setError(cause instanceof Error ? cause.message : String(cause));
                      })
                      .finally(() => setBusy(false));
                  }}
                  aria-busy={busy()}
                >
                  <AlertDialog.Title>清除旧版创建记录</AlertDialog.Title>
                  <AlertDialog.Description class="empty-copy">
                    请先核对会话 {reviewed?.value.session_id}{' '}
                    的结果。清除只移除本地待确认记录，不会发送消息或删除草稿、会话。
                  </AlertDialog.Description>
                  <p class="form-error" role="alert" hidden={!error()}>
                    {error()}
                  </p>
                  <div class="dialog-actions">
                    <AlertDialog.CloseButton class="secondary-button" disabled={busy()}>
                      取消
                    </AlertDialog.CloseButton>
                    <Button class="secondary-button danger-text" type="submit" disabled={busy()}>
                      确认清除
                    </Button>
                  </div>
                </form>
              </AlertDialog.Content>
            </AlertDialog.Portal>
          </AlertDialog.Root>
        </div>
      )}
    </Show>
  );
}

export function Composer() {
  const pane = usePane();
  const origin = () => paneOrigin(pane);
  let fileReads = Promise.resolve();
  const imageType = (file: File) => {
    if (['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(file.type)) return file.type;
    const extension = file.name.split('.').pop()?.toLowerCase();
    return { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp' }[
      extension ?? ''
    ];
  };
  const addFiles = (files: File[]) => {
    const owner = viewOf(pane.target());
    fileReads = fileReads.then(async () => {
      const current = viewOf(pane.target());
      if (!owner || owner.uncertain || owner.inflight.send || current !== owner) return;
      try {
        for (const file of files) {
          const used =
            new TextEncoder().encode(owner.composer.message).length +
            owner.composer.attachments.reduce(
              (size, item) =>
                size +
                (item.kind === 'image'
                  ? (item.data.length * 3) / 4
                  : new TextEncoder().encode(`${item.name}\n${item.text}`).length) +
                128,
              128,
            );
          if (used + file.size + 128 > 8 * 1024 * 1024) throw new Error('消息和文件合计不能超过 8 MB。');
          const type = imageType(file);
          const attachment = type
            ? {
                kind: 'image' as const,
                media_type: type,
                data: await readFile(file, 'data'),
              }
            : { kind: 'file' as const, name: file.name, text: await readFile(file, 'text') };
          if (attachment.kind === 'file' && attachment.text.includes('\0'))
            throw new Error(`暂不支持二进制文件“${file.name}”。`);
          if (viewOf(pane.target()) !== owner || owner.uncertain || owner.inflight.send) return;
          owner.setComposer('attachments', (items) => [...items, attachment]);
          actions.draftChanged(owner);
        }
      } catch (error) {
        if (viewOf(pane.target()) === owner)
          setNotice(error instanceof Error ? error.message : String(error));
      }
    });
  };

  const composer = createMemo(() => viewOf(pane.target())?.composer);
  const hasInput = createMemo(() => {
    const draft = composer();
    return !!draft?.message.trim() || !!draft?.attachments.length;
  });
  const hidden = {
    phase: 'idle' as const,
    stop: false,
    label: '发送消息',
    canStop: false,
    working: false,
    disabled: true,
    visible: false,
    uncertain: false,
    sending: false,
  };
  const state = createMemo(() => {
    header.version();
    const target = pane.target();
    const local = viewOf(target);
    if (!local) return hidden;
    const factsView = sessionOf(target);
    const phase = factsView?.stopping ? 'cancelling' : factsView?.active_turn_id ? 'running' : 'idle';
    const canStop = cancellableTurn(local, factsView) !== null;
    const first = local.target();
    const uncertain =
      !!local.uncertain ||
      (first.kind === 'creating' && first.request.input_item_id !== undefined && !local.inflight.send);
    const input = hasInput() || uncertain;
    const cancelling = local.inflight.action?.kind === 'cancel';
    const stopping = phase === 'cancelling' || cancelling;
    const stop = stopping || (phase === 'running' && !input && !local.inflight.send);
    const writable =
      !local.legacyCreation() &&
      sendReady(local, factsView) &&
      (target.kind === 'project' || (!!factsView && !factsView.stopping));
    const label = stopping
      ? '正在停止'
      : local.inflight.send
        ? '正在发送消息'
        : uncertain
          ? '确认上次发送'
          : stop
            ? '停止执行'
            : phase === 'running'
              ? '添加到执行队列'
              : '发送消息';
    return {
      phase,
      stop,
      label,
      canStop,
      working: stopping || !!local.inflight.send,
      disabled: stop ? !canStop : !writable || !input,
      visible: true,
      uncertain,
      sending: !!local.inflight.send,
    };
  });
  const visibleWorking = createDelayedLoading(() => state().working);
  let form!: HTMLFormElement;
  let draftReturn: Animation | undefined;
  onCleanup(() => draftReturn?.cancel());
  createEffect(() => {
    const view = viewOf(pane.target());
    if (!view) return;
    const reading = readingFor(pane.paneId, view.key);
    const focus = reading.focus;
    if (!focus) return;
    reading.focus = undefined;
    const field = pane.refs.input;
    field?.focus({ preventScroll: true });
    if (focus === 'end' && field) {
      field.setSelectionRange(field.value.length, field.value.length);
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
  });
  onMount(() => {
    if (pane.paneId !== 'primary' || !pane.refs.input) return;
    onCleanup(bindPrimaryInput(pane.refs.input));
  });
  return (
    <>
      <PendingInputs />
      <LegacyCreationNotice />
      <form
        ref={form}
        onPaste={(event) => {
          const files = Array.from(event.clipboardData?.files ?? []);
          if (files.length) {
            event.preventDefault();
            addFiles(files);
          }
        }}
        onDragOver={(event) => {
          if (event.dataTransfer?.types.includes('Files')) event.preventDefault();
        }}
        onDrop={(event) => {
          event.preventDefault();
          addFiles(Array.from(event.dataTransfer?.files ?? []));
        }}
        onSubmit={(event) => {
          const current = origin();
          if (!current) {
            event.preventDefault();
            return;
          }
          void actions.submit(event, current);
        }}
        class="composer"
        classList={{ hidden: !state().visible }}
        id={pane.domId('composer')}
        data-phase={state().phase}
        aria-busy={state().sending}
      >
        <TextField
          value={composer()?.message ?? ''}
          disabled={!state().visible || state().uncertain}
          onChange={(value) => {
            const view = viewOf(pane.target());
            if (!view) return;
            view.setComposer('message', value);
            actions.draftChanged(view);
          }}
        >
          <TextField.Label class="sr-only" for={pane.domId('message-input')}>
            向 Ash 发送消息
          </TextField.Label>
          <TextField.TextArea
            ref={(element) => {
              pane.refs.input = element;
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
                event.preventDefault();
                event.currentTarget.form?.requestSubmit();
              }
            }}
            id={pane.domId('message-input')}
            placeholder="向 Ash 发送消息…"
            rows="1"
          />
          <TextField.Description class="sr-only">Enter 发送，Shift + Enter 换行。</TextField.Description>
        </TextField>
        <ComposerAttachments
          scope={viewOf(pane.target())}
          items={composer()?.attachments ?? []}
          disabled={state().uncertain || state().sending}
          onRemove={(attachment) => {
            const view = viewOf(pane.target());
            if (!view) return;
            view.setComposer(
              'attachments',
              view.composer.attachments.filter((item) => item !== attachment),
            );
            actions.draftChanged(view);
          }}
        />
        <div class="composer-footer">
          <div class="composer-controls">
            <FileField
              multiple
              maxFiles={Number.POSITIVE_INFINITY}
              disabled={!state().visible || state().uncertain || state().sending}
              onFileAccept={addFiles}
            >
              <FilePickerControls />
            </FileField>
            <ModelSelect />
          </div>
          <div class="composer-actions">
            <Show when={state().phase === 'running' && !state().stop}>
              <IconButton
                type="button"
                class="icon-button composer-stop"
                aria-label="停止执行"
                tooltip="停止执行"
                disabled={!state().canStop}
                onClick={() => {
                  const current = origin();
                  if (current) void actions.sessionAction('cancel', current);
                }}
              >
                <Icon name="stop" />
              </IconButton>
            </Show>
            <IconButton
              id={pane.domId('send')}
              onClick={(event) => {
                if (state().stop) {
                  event.preventDefault();
                  const current = origin();
                  if (current) void actions.sessionAction('cancel', current);
                }
              }}
              class="send-button"
              classList={{ 'is-stop': state().stop }}
              type={state().stop ? 'button' : 'submit'}
              data-action={state().stop ? 'stop' : 'send'}
              tooltip={state().stop ? state().label : `${state().label} · Enter`}
              aria-label={state().label}
              disabled={state().disabled}
            >
              <Show
                when={visibleWorking() || (state().stop && !state().working)}
                fallback={<Icon name={state().stop ? 'stop' : 'send'} />}
              >
                <Spinner />
              </Show>
            </IconButton>
          </div>
        </div>
      </form>
    </>
  );
}
