import { Button } from '@kobalte/core/button';
import { For, Show } from 'solid-js';
import { Icon } from './icon';
import styles from './message-status.module.css';

export function MessageStatusLine(props: {
  label: string;
  running: boolean;
  failed?: boolean;
  elapsed: string;
  labels: readonly string[];
  open?: boolean;
  onToggle?: (node: HTMLElement) => void;
}) {
  const lastLabel = () => props.labels.at(-1);
  return (
    <Button
      class={`message-status ${styles.status}`}
      classList={{ 'message-status-toggle': !!props.onToggle, [styles.toggle]: !!props.onToggle }}
      disabled={!props.onToggle}
      aria-expanded={props.onToggle ? props.open : undefined}
      aria-label={props.onToggle ? (props.open ? '收起执行过程' : '展开执行过程') : undefined}
      aria-description={props.onToggle ? props.labels.join(' · ') || undefined : undefined}
      onClick={(event) => props.onToggle?.(event.currentTarget)}
    >
      <span
        class={`message-result ${styles.result}`}
        classList={{
          'text-shimmer': props.running,
          [styles.error]: props.failed,
          [styles.complete]: !props.running && !props.failed,
        }}
        role={props.failed ? 'alert' : 'status'}
      >
        {props.label}
      </span>
      <Show when={props.elapsed}>
        <span class={styles.meta} role="timer">
          {props.elapsed}
        </span>
      </Show>
      <For each={props.labels.slice(0, -1)}>{(label) => <span class={styles.meta}>{label}</span>}</For>
      <Show when={lastLabel() || props.onToggle}>
        <span class={styles.tail}>
          <Show when={lastLabel()}>{(label) => <span class={styles.meta}>{label()}</span>}</Show>
          <Show when={props.onToggle}>
            <Icon name="chevron" class={styles.chevron} />
          </Show>
        </span>
      </Show>
    </Button>
  );
}
