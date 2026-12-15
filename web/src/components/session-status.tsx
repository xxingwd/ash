import { Show } from 'solid-js';
import { Spinner } from './icon';

export function SessionStatus(props: { busy?: string; unread: boolean }) {
  return (
    <>
      <Show when={props.unread}>
        <span
          class="session-state unread"
          role="img"
          aria-label="执行结束，有未读消息"
          title="执行结束，有未读消息"
        >
          <span class="unread-dot" />
        </span>
      </Show>
      <Show when={props.busy}>
        <span class="session-state loading" role="img" aria-label={props.busy} title={props.busy}>
          <Spinner />
        </span>
      </Show>
    </>
  );
}
