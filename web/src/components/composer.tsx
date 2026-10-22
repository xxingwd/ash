import { TextField } from '@kobalte/core/text-field';
import { drawer } from '../overlays';
import { collapsed, toggleSide } from '../layout';
import { ModelSelect } from './model-select';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { createMemo, createSignal, For, Show } from 'solid-js';
import { conversation, facts, header, ui, projectName } from '../store';
import { inputText, inputOf } from '../state';
import { mutateSession } from '../controller';
import { Icon, Spinner } from './icon';
import { setNotice } from '../overlays';
import { createMediaQuery } from '../media';

export function ConversationHeader() {
  const mobile = createMediaQuery('(max-width: 700px)');
  const narrow = createMediaQuery('(max-width: 1050px)');
  const state = createMemo(() => {
    header.version();
    return {
      project: ui.project,
      title: ui.view?.title || '新会话',
      active: !!ui.current,
      session: ui.session,
      selected: ui.view?.selected_branch_id,
      busy: !!ui.local.actionBusy || !!ui.local.pendingBranch || !ui.ready,
      branches: [...facts.branches.values()].filter((b) => b.session_id === ui.session),
    };
  });
  return (
    <header class="conversation-header">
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
      <div class="conversation-heading">
        <span id="session-project" class="header-project" title={state().project?.directory || ''}>
          {state().active && state().project ? projectName(state().project!) : ''}
        </span>
        <span class="header-separator" aria-hidden="true">
          /
        </span>
        <h1 id="session-title" class="conversation-title" title={state().title}>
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
          onChange={(event) => actions.branch('select', event.currentTarget.value)}
        >
          <For each={state().branches}>
            {(branch, index) => <option value={branch.id}>分支 {index() + 1}</option>}
          </For>
        </select>
      </Show>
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
    </header>
  );
}
function PendingInputs() {
  const entries = createMemo(() => {
    conversation.version();
    return ui.session ? facts.queued(ui.session).map((m) => m.id) : [];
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
                return cancelling() || !ui.ready || !!facts.messages.get(id)?.source;
              };
              const cancel = async () => {
                if (disabled()) return;
                setCancelling(true);
                try {
                  await mutateSession('session/withdraw', { message_id: id });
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
    const owner = ui.current,
      session = ui.session,
      project = ui.project?.id;
    fileReads = fileReads.then(async () => {
      if (!state().visible || state().uncertain || ui.local.sending || ui.current !== owner) return;
      try {
        for (const file of files) {
          const used =
            new TextEncoder().encode(ui.local.message).length +
            ui.local.attachments.reduce(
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
          if (
            ui.session !== session ||
            ui.project?.id !== project ||
            ui.current !== owner ||
            !state().writable ||
            state().uncertain ||
            ui.local.sending
          )
            return;
          ui.local.attachments = [...ui.local.attachments, attachment];
          actions.inputChanged();
        }
      } catch (error) {
        setNotice(error instanceof Error ? error.message : String(error));
      }
    });
  };

  const state = createMemo(() => {
    header.version();
    const phase = ui.view?.stopping ? 'cancelling' : ui.view?.active_message_id ? 'running' : 'idle',
      hasInput = !!ui.local.message.trim() || !!ui.local.uncertain || !!ui.local.attachments.length;
    const stopping = phase === 'cancelling' || ui.local.actionBusy === 'cancel';
    const stop = stopping || (phase === 'running' && !hasInput && !ui.local.sending);
    const writable = !ui.local.modelBusy && ui.ready && (ui.draft || (!!ui.view && !ui.view.stopping));
    const label = stopping
      ? '正在停止'
      : ui.local.sending
        ? '正在发送消息'
        : ui.local.uncertain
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
      working: stopping || ui.local.sending,
      disabled:
        !writable || ui.local.sending || stopping || (stop ? ui.local.actionBusy === 'cancel' : !hasInput),
      visible: !!ui.current,
      uncertain: !!ui.local.uncertain,
      message: ui.local.message,
      attachments: ui.local.attachments,
      sending: ui.local.sending,
    };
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
        onSubmit={(event) => actions.submit(event)}
        class="composer"
        classList={{ hidden: !state().visible }}
        id="composer"
        data-phase={state().phase}
        aria-busy={state().sending}
      >
        <TextField
          value={state().message}
          disabled={!state().visible || state().uncertain}
          onChange={(value) => {
            ui.local.message = value;
            actions.inputChanged();
          }}
        >
          <TextField.Label class="sr-only" for="message-input">
            向 Ash 发送消息
          </TextField.Label>
          <TextField.TextArea
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
                event.preventDefault();
                event.currentTarget.form?.requestSubmit();
              }
            }}
            id="message-input"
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
                      ui.local.attachments = ui.local.attachments.filter((item) => item !== attachment);
                      actions.inputChanged();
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
                onClick={() => actions.sessionAction('cancel')}
              >
                <Icon name="stop" />
              </Button>
            </Show>
            <Button
              id="send"
              onClick={(event) => {
                if (state().stop) {
                  event.preventDefault();
                  actions.sessionAction('cancel');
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
