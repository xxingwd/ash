import { TextField } from '@kobalte/core/text-field';
import { drawer } from '../overlays';
import { collapsed, toggleSide } from '../layout';
import { ModelSelect } from './model-select';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { conversation, facts, header, interactionLocked, projectName } from '../store';
import { usePane } from '../session-context';
import { projectOf, sessionIdOf, sessionOf, targetReady, viewOf, viewReady } from '../pane-target';
import { readingFor } from '../pane-state';
import { inputText, inputOf } from '../state';
import { mutateSession } from '../controller';
import { Icon, Spinner } from './icon';
import { bindPrimaryInput, setNotice } from '../overlays';
import { createMediaQuery } from '../media';

export function ConversationHeader(props: { shell?: boolean }) {
  const pane = usePane();
  const mobile = createMediaQuery('(max-width: 700px)');
  const narrow = createMediaQuery('(max-width: 1050px)');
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
      busy: interactionLocked(view) || !!view?.pendingBranch || !targetReady(target),
      branches: [...facts.branches.values()].filter((branch) => branch.session_id === session),
      origin: view ? { paneId: pane.paneId, view } : null,
    };
  });
  return (
    <header class="conversation-header">
      <Show when={shell()}>
        <Button
          id="toggle-projects"
          onClick={() => toggleSide('left')}
          class="icon-button mobile-toggle"
          classList={{ 'collapsed-toggle': collapsed().left }}
          aria-label="项目与会话"
          aria-expanded={drawer() === 'projects' || (!mobile() && !collapsed().left)}
          title="项目与会话"
          type="button"
        >
          <Icon name="menu" />
        </Button>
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
      <Show when={state().branches.length > 1}>
        <select
          class="branch-select"
          aria-label="会话分支"
          value={state().selected}
          disabled={state().busy}
          onChange={(event) => {
            const origin = state().origin;
            if (origin) actions.branch('select', event.currentTarget.value, origin);
          }}
        >
          <For each={state().branches}>
            {(branch, index) => <option value={branch.id}>分支 {index() + 1}</option>}
          </For>
        </select>
      </Show>
      <Show when={shell()}>
        <Button
          id="toggle-agents"
          onClick={() => toggleSide('right')}
          class="icon-button workspace-toggle"
          aria-label="工作区侧栏"
          aria-expanded={drawer() === 'agents' || (!narrow() && !collapsed().right)}
          title="工作区侧栏"
          type="button"
          disabled={!state().project}
        >
          <Icon name="panel" />
        </Button>
      </Show>
    </header>
  );
}
function PendingInputs() {
  const pane = usePane();
  const entries = createMemo(() => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    return session ? facts.queued(session).map((m) => m.id) : [];
  });
  return (
    <Show when={entries().length}>
      <section class="pending-inputs" aria-label="待执行消息">
        <div class="pending-heading" role="status">
          <Icon name="queue" />
          <span>待执行</span>
          <span class="pending-count">{entries().length}</span>
        </div>
        <ol class="pending-list">
          <For each={entries()}>
            {(id, index) => {
              const [cancelling, setCancelling] = createSignal(false);
              const text = () => {
                const message = facts.messages.get(id);
                return message ? inputText(inputOf(message)) : '';
              };
              const disabled = () => {
                header.version();
                return cancelling() || !targetReady(pane.target()) || !!facts.messages.get(id)?.source;
              };
              const cancel = async () => {
                if (disabled()) return;
                const session = sessionIdOf(pane.target());
                if (!session) return;
                setCancelling(true);
                try {
                  await mutateSession('session/withdraw', session, { message_id: id });
                } finally {
                  setCancelling(false);
                }
              };
              return (
                <li class="pending-input" data-pending-entry={id} aria-busy={cancelling()}>
                  <span class="pending-order" aria-hidden="true">
                    {index() + 1}
                  </span>
                  <div class="pending-text">{text()}</div>
                  <Button
                    type="button"
                    class="icon-button"
                    aria-label="取消待执行消息"
                    title="取消待执行消息"
                    disabled={disabled()}
                    onClick={cancel}
                  >
                    <Show when={cancelling()} fallback={<Icon name="close" />}>
                      <Spinner />
                    </Show>
                  </Button>
                </li>
              );
            }}
          </For>
        </ol>
      </section>
    </Show>
  );
}
function readFile(file: File, mode: 'data' | 'text') {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = String(reader.result);
      resolve(mode === 'data' ? result.split(',')[1] : result);
    };
    reader.onerror = () => reject(new Error(`无法读取“${file.name}”。`));
    if (mode === 'data') reader.readAsDataURL(file);
    else reader.readAsText(file);
  });
}
export function Composer() {
  const pane = usePane();
  const origin = () => {
    const view = viewOf(pane.target());
    return view ? { paneId: pane.paneId, view } : null;
  };
  let fileInput: HTMLInputElement | undefined;
  let fileReads = Promise.resolve();
  const imageType = (file: File) => {
    if (['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(file.type)) return file.type;
    const extension = file.name.split('.').pop()?.toLowerCase();
    return { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp' }[
      extension ?? ''
    ];
  };
  const addFiles = (files: File[]) => {
    const started = pane.target();
    const owner = viewOf(started);
    const session = sessionIdOf(started);
    const project = projectOf(started)?.id;
    fileReads = fileReads.then(async () => {
      const current = viewOf(pane.target());
      if (!owner || !state().visible || state().uncertain || owner.inflight.send || current !== owner) return;
      try {
        for (const file of files) {
          const used =
            new TextEncoder().encode(owner.message).length +
            owner.attachments.reduce(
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
          const next = pane.target();
          if (
            sessionIdOf(next) !== session ||
            projectOf(next)?.id !== project ||
            viewOf(next) !== owner ||
            !state().writable ||
            state().uncertain ||
            owner.inflight.send
          )
            return;
          owner.attachments = [...owner.attachments, attachment];
          actions.inputChanged(owner);
        }
      } catch (error) {
        if (viewOf(pane.target()) === owner)
          setNotice(error instanceof Error ? error.message : String(error));
      }
    });
  };

  const hidden = {
    phase: 'idle' as const,
    stop: false,
    label: '发送消息',
    writable: false,
    working: false,
    disabled: true,
    visible: false,
    uncertain: false,
    message: '',
    attachments: [],
    sending: false,
  };
  const state = createMemo(() => {
    header.version();
    const target = pane.target();
    const local = viewOf(target);
    if (!local) return hidden;
    const factsView = sessionOf(target);
    const phase = factsView?.stopping ? 'cancelling' : factsView?.active_message_id ? 'running' : 'idle';
    const hasInput = !!local.message.trim() || !!local.uncertain || !!local.attachments.length;
    const cancelling = local.inflight.action?.kind === 'cancel';
    const stopping = phase === 'cancelling' || cancelling;
    const stop = stopping || (phase === 'running' && !hasInput && !local.inflight.send);
    const writable =
      !local.inflight.model &&
      viewReady(local) &&
      (target.kind === 'draft' || (!!factsView && !factsView.stopping));
    const label = stopping
      ? '正在停止'
      : local.inflight.send
        ? '正在发送消息'
        : local.uncertain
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
      writable,
      working: stopping || !!local.inflight.send,
      disabled: !writable || !!local.inflight.send || stopping || (stop ? cancelling : !hasInput),
      visible: true,
      uncertain: !!local.uncertain,
      message: local.message,
      attachments: local.attachments,
      sending: !!local.inflight.send,
    };
  });
  createEffect(() => {
    state().message;
    state().attachments.length;
    const field = pane.refs.input;
    if (!field) return;
    requestAnimationFrame(() => {
      if (pane.refs.input !== field) return;
      field.style.height = 'auto';
      field.style.height = `${field.scrollHeight}px`;
    });
  });
  createEffect(() => {
    const view = viewOf(pane.target());
    if (!view) return;
    const reading = readingFor(pane.paneId, view.id);
    const focus = reading.focus;
    if (!focus) return;
    reading.focus = undefined;
    const field = pane.refs.input;
    field?.focus();
    if (focus === 'end') field?.setSelectionRange(field.value.length, field.value.length);
  });
  onMount(() => {
    if (pane.paneId !== 'primary' || !pane.refs.input) return;
    onCleanup(bindPrimaryInput(pane.refs.input));
  });
  return (
    <>
      <PendingInputs />
      <form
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
          actions.submit(event, current);
        }}
        class="composer"
        classList={{ hidden: !state().visible }}
        id={pane.domId('composer')}
        data-phase={state().phase}
        aria-busy={state().sending}
      >
        <TextField
          value={state().message}
          disabled={!state().visible || state().uncertain}
          onChange={(value) => {
            const view = viewOf(pane.target());
            if (!view) return;
            view.message = value;
            actions.inputChanged(view);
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
              if (event.key === 'Enter' && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
                event.preventDefault();
                event.currentTarget.form?.requestSubmit();
              }
            }}
            id={pane.domId('message-input')}
            placeholder="向 Ash 发送消息…"
            rows="2"
          />
          <TextField.Description class="sr-only">Enter 发送，Shift + Enter 换行。</TextField.Description>
        </TextField>
        <Show when={state().attachments.length}>
          <div class="composer-attachments">
            <For each={state().attachments}>
              {(attachment) => (
                <div class={attachment.kind === 'image' ? 'composer-image' : 'composer-file'}>
                  {attachment.kind === 'image' ? (
                    <img src={`data:${attachment.media_type};base64,${attachment.data}`} alt="待发送图片" />
                  ) : (
                    <>
                      <Icon name="file" />
                      <span title={attachment.name}>{attachment.name}</span>
                    </>
                  )}
                  <Button
                    type="button"
                    class="icon-button"
                    aria-label={attachment.kind === 'image' ? '移除图片' : `移除 ${attachment.name}`}
                    disabled={state().uncertain || state().sending}
                    onClick={() => {
                      const view = viewOf(pane.target());
                      if (!view) return;
                      view.attachments = view.attachments.filter((item) => item !== attachment);
                      actions.inputChanged(view);
                    }}
                  >
                    <Icon name="close" />
                  </Button>
                </div>
              )}
            </For>
          </div>
        </Show>
        <div class="composer-footer">
          <div class="composer-controls">
            <input
              ref={fileInput}
              type="file"
              multiple
              hidden
              onChange={(event) => {
                addFiles(Array.from(event.currentTarget.files ?? []));
                event.currentTarget.value = '';
              }}
            />
            <Button
              class="icon-button"
              type="button"
              aria-label="添加文件"
              title="添加文件"
              disabled={!state().visible || state().uncertain || state().sending}
              onClick={() => fileInput?.click()}
            >
              <Icon name="attach" />
            </Button>
            <ModelSelect />
          </div>
          <div class="composer-actions">
            <Show when={state().phase === 'running' && !state().stop}>
              <Button
                type="button"
                class="icon-button composer-stop"
                aria-label="停止执行"
                title="停止执行"
                disabled={!state().writable || state().working}
                onClick={() => {
                  const current = origin();
                  if (current) actions.sessionAction('cancel', current);
                }}
              >
                <Icon name="stop" />
              </Button>
            </Show>
            <Button
              id={pane.domId('send')}
              onClick={(event) => {
                if (state().stop) {
                  event.preventDefault();
                  const current = origin();
                  if (current) actions.sessionAction('cancel', current);
                }
              }}
              class="send-button"
              classList={{ 'is-stop': state().stop }}
              type={state().stop ? 'button' : 'submit'}
              data-action={state().stop ? 'stop' : 'send'}
              title={state().stop ? state().label : `${state().label} · Enter`}
              aria-label={state().label}
              disabled={state().disabled}
            >
              <Show when={state().working || state().stop} fallback={<Icon name="send" />}>
                <Spinner />
              </Show>
            </Button>
          </div>
        </div>
      </form>
    </>
  );
}
