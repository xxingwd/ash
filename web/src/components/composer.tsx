import { TextField } from '@kobalte/core/text-field';
import { drawer } from '../overlays';
import { collapsed, toggleSide } from '../layout';
import { ModelSelect } from './model-select';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { createMemo, Show } from 'solid-js';
import { header, ui, projectName } from '../store';
import { shortNumber } from '../format';
import { Icon, Spinner } from './icon';

export function ConversationHeader() {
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
        aria-expanded={drawer() === 'projects' || (innerWidth > 700 && !collapsed().left)}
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
          {state().active ? state().title : '选择或新建会话'}
        </h1>
      </div>
      <Button
        id="toggle-agents"
        onClick={() => toggleSide('right')}
        class="icon-button workspace-toggle"
        aria-label="工作区侧栏"
        aria-expanded={drawer() === 'agents' || (innerWidth > 1050 && !collapsed().right)}
        type="button"
        disabled={!state().project}
      >
        <Icon name="panel" />
      </Button>
    </header>
  );
}
export function Composer() {
  const state = createMemo(() => {
    header.version();
    const phase = ui.view?.phase ?? 'idle',
      hasInput = !!ui.message.trim();
    const stopping = phase === 'cancelling' || ui.actionBusy === 'cancel';
    const stop = stopping || (phase === 'running' && !hasInput && !ui.sending);
    const writable =
      !ui.navigationBusy &&
      !ui.modelBusy &&
      (ui.draft || (ui.ready && !!ui.view && !['closing', 'closed'].includes(phase)));
    const label = stopping
      ? '正在停止'
      : ui.sending
        ? '正在发送消息'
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
      disabled: !writable || ui.sending || stopping || (stop ? !!ui.actionBusy : !hasInput),
      visible: !!(ui.session || ui.draft),
      message: ui.message,
      queued: ui.view?.queued_turns,
      sending: ui.sending,
      ready: ui.ready || ui.draft,
    };
  });
  return (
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
        disabled={!state().writable}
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
      </TextField>
      <div class="composer-footer">
        <div class="composer-controls">
          <ModelSelect />
          <div class="composer-hints">
            <span id="queue-hint">{state().queued ? `${state().queued} 条待执行` : ''}</span>
            <span id="draft-count">
              {state().message.length ? `${shortNumber(state().message.length)} 字符` : ''}
            </span>
          </div>
        </div>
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
          title={state().label}
          aria-label={state().label}
          disabled={state().disabled}
        >
          <Show
            when={state().working}
            fallback={
              <Show when={state().stop} fallback={<Icon name="send" />}>
                <Icon name="stop" />
              </Show>
            }
          >
            <Spinner />
          </Show>
        </Button>
      </div>
    </form>
  );
}
