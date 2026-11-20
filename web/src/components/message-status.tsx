import { Button } from '@kobalte/core/button';
import { For, Show, createMemo } from 'solid-js';
import type { TurnView } from '../protocol';
import { formatDuration } from '../format';
import { createClock } from '../clock';
import { turnStatsLabels } from '../turn-stats';
import { Icon } from './icon';
import styles from './message-status.module.css';

export function MessageStatus(props: {
  turn: TurnView;
  open: boolean;
  toggle: boolean;
  onToggle: (node: HTMLElement) => void;
}) {
  const state = () => props.turn.state;
  const running = () => state().kind === 'running';
  const result = () => {
    const value = state();
    return value.kind === 'finished' ? value.result : undefined;
  };
  const label = () => {
    const value = state();
    if (value.kind === 'running') return value.execution === 'compaction' ? 'Compacting' : 'Working';
    if (value.kind === 'pending') return '等待中';
    if (value.kind === 'withdrawn') return '已撤回';
    switch (value.result.kind) {
      case 'failed':
        return 'Failed';
      case 'cancelled':
        return 'Cancelled';
      case 'interrupted':
        return 'Interrupted';
      case 'truncated':
        return 'Truncated';
      default:
        return 'Worked';
    }
  };
  const now = createClock(running);
  const elapsed = () => {
    const value = state();
    if (value.kind !== 'finished' && value.kind !== 'running') return '';
    const end = value.kind === 'finished' ? Date.parse(value.finished_at) : now();
    return formatDuration(Math.max(0, end - Date.parse(value.started_at)));
  };
  const labels = createMemo(() => (props.turn.stats ? turnStatsLabels(props.turn.stats) : []));
  const lastLabel = () => labels().at(-1);
  return (
    <Button
      class={`message-status ${styles.status}`}
      classList={{ 'message-status-toggle': props.toggle, [styles.toggle]: props.toggle }}
      disabled={!props.toggle}
      aria-expanded={props.toggle ? props.open : undefined}
      aria-label={props.toggle ? (props.open ? '收起执行过程' : '展开执行过程') : undefined}
      aria-description={props.toggle ? labels().join(' · ') || undefined : undefined}
      onClick={(event) => props.onToggle(event.currentTarget)}
    >
      <span
        class={`message-result ${styles.result}`}
        classList={{
          'text-shimmer': running(),
          [styles.error]: result()?.kind === 'failed',
          [styles.complete]: !running() && result()?.kind !== 'failed',
        }}
        role={result()?.kind === 'failed' ? 'alert' : 'status'}
      >
        {label()}
      </span>
      <Show when={elapsed()}>
        <span class={styles.meta} role="timer">
          {elapsed()}
        </span>
      </Show>
      <For each={labels().slice(0, -1)}>{(label) => <span class={styles.meta}>{label}</span>}</For>
      <Show when={lastLabel() || props.toggle}>
        <span class={styles.tail}>
          <Show when={lastLabel()}>{(label) => <span class={styles.meta}>{label()}</span>}</Show>
          <Show when={props.toggle}>
            <Icon name="chevron" class={styles.chevron} />
          </Show>
        </span>
      </Show>
    </Button>
  );
}
