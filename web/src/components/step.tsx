import { onCleanup, onMount, Show, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';

import { motionOptions } from '../motion';

import styles from './step.module.css';

export function Step(props: {
  kind: string;
  children: JSX.Element;
  actions?: JSX.Element;
  user?: boolean;
  sent?: () => boolean;
}) {
  let content!: HTMLDivElement;
  onMount(() => {
    if (!props.sent?.()) return;
    let animation: Animation | undefined;
    let disposed = false;
    queueMicrotask(() => {
      if (disposed || !content.isConnected) return;
      const timing = motionOptions(content);
      if (!timing.duration) return;
      animation = content.animate([{ translate: '0 var(--space-2)' }, { translate: 'none' }], {
        ...timing,
        id: 'sent-message',
      });
    });
    onCleanup(() => {
      disposed = true;
      animation?.cancel();
    });
  });
  return (
    <div
      class="conversation-step"
      classList={{ 'user-step': props.user, [styles.text]: props.kind === 'text' }}
      data-step={props.kind}
    >
      <div class="step-content" ref={content}>
        {props.children}
      </div>
      <Show when={props.actions}>
        <div class="step-actions">{props.actions}</div>
      </Show>
    </div>
  );
}

export function ReadError(props: { text: string; retry: () => void }) {
  return (
    <Show when={props.text}>
      <div class="read-error" role="alert">
        {props.text}{' '}
        <Button class="text-button" onClick={props.retry}>
          重试
        </Button>
      </div>
    </Show>
  );
}
export function SummaryError(props: { text: string }) {
  return <div class={styles.summaryError}>{props.text}</div>;
}
