import { TextField } from '@kobalte/core/text-field';
import { drawer } from '../overlays';
import { collapsed, toggleSide } from '../layout';
import { ModelSelect } from './model-select';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { createMemo, createSignal, For, Show } from 'solid-js';
import { conversation, facts, header, ui, projectName } from '../store';
import { inputText, isPendingUserInput, orderedEntries } from '../state';
import { mutateSession } from '../controller';
import { shortNumber } from '../format';
import { Icon, Spinner } from './icon';
import { createMediaQuery } from '../media';

export function ConversationHeader() {
  const mobile = createMediaQuery('(max-width: 700px)');
  const narrow = createMediaQuery('(max-width: 1050px)');
  const state = createMemo(() => {
    header.version();
    return {
      project: ui.project,
      title: ui.view?.title || '新会话',
      active: !!(ui.session || ui.draft),
      session: ui.session,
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
    return ui.session
      ? orderedEntries(facts.entries.values(), ui.session)
          .filter(isPendingUserInput)
          .map((e) => e.id)
      : [];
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
                const body = facts.entries.get(id)?.body;
                return body?.kind === 'input' ? inputText(body.input) : '';
              };
              const disabled = () => {
                header.version();
                return cancelling() || !ui.ready || ui.navigationBusy;
              };
              const cancel = async () => {
                if (disabled()) return;
                setCancelling(true);
                try {
                  await mutateSession('session/withdraw', { entry_id: id });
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
export function Composer() {
  const state = createMemo(() => {
    header.version();
    const phase = ui.view?.stopping ? 'cancelling' : ui.view?.active_turn ? 'running' : 'idle',
      hasInput = !!ui.message.trim() || !!ui.uncertain;
    const stopping = phase === 'cancelling' || ui.actionBusy === 'cancel';
    const stop = stopping || (phase === 'running' && !hasInput && !ui.sending);
    const writable =
      !ui.navigationBusy && !ui.modelBusy && ui.ready && (ui.draft || (!!ui.view && !ui.view.stopping));
    const label = stopping
      ? '正在停止'
      : ui.sending
        ? '正在发送消息'
        : ui.uncertain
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
      working: stopping || ui.sending,
      disabled: !writable || ui.sending || stopping || (stop ? ui.actionBusy === 'cancel' : !hasInput),
      visible: !!(ui.session || ui.draft),
      uncertain: !!ui.uncertain,
      message: ui.message,
      sending: ui.sending,
      ready: ui.ready || ui.draft,
    };
  });
  return (
    <>
      <PendingInputs />
      <form
        onSubmit={(event) => actions.submit(event)}
        class="composer"
        classList={{ hidden: !state().visible }}
        id="composer"
        data-phase={state().phase}
        aria-busy={state().sending}
      >
        <TextField
          value={state().message}
          disabled={!state().writable || state().uncertain}
          onChange={(value) => {
            ui.message = value;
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
            placeholder={
              !state().visible ? '选择会话后发送消息…' : state().ready ? '向 Ash 发送消息…' : '等待会话连接…'
            }
            rows="2"
          />
          <TextField.Description class="sr-only">Enter 发送，Shift + Enter 换行。</TextField.Description>
        </TextField>
        <div class="composer-footer">
          <div class="composer-controls">
            <ModelSelect />
            <div class="composer-hints">
              <span id="draft-count">
                {state().message.length ? `${shortNumber(state().message.length)} 字符` : ''}
              </span>
            </div>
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
