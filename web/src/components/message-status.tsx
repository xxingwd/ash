import { Button } from '@kobalte/core/button';
import { createMemo, Show } from 'solid-js';
import { shortNumber, formatTokensPerSecond } from '../format';
import type { Message } from '../protocol';
import { Tooltip, TooltipTrigger } from './tooltip';
import styles from './message-status.module.css';

export function MessageStatus(props: {
  label: string;
  running: boolean;
  failed: boolean;
  elapsed: string;
  execution: NonNullable<Message['execution']>;
  tools: number;
  toggle: boolean;
  open: boolean;
  onToggle: (node: HTMLElement) => void;
}) {
  // Historical results mount without motion; only a locally observed execution can reveal its result.
  const seenRunning = createMemo((seen) => seen || props.running, false);
  return (
    <Tooltip content={props.open ? '收起过程' : '展开过程'} disabled={!props.toggle}>
      <TooltipTrigger
        as={Button}
        class={`message-status ${styles.status}`}
        classList={{ 'message-status-toggle': props.toggle, [styles.toggle]: props.toggle }}
        disabled={!props.toggle}
        aria-expanded={props.toggle ? props.open : undefined}
        aria-label={props.toggle ? (props.open ? '收起过程' : '展开过程') : undefined}
        onClick={(event) => props.toggle && props.onToggle(event.currentTarget)}
      >
        <span
          class={`message-result ${styles.result}`}
          classList={{
            'text-shimmer': props.running,
            'message-complete': props.label === 'Worked',
            'message-error': props.failed,
            [styles.complete]: props.label === 'Worked',
            [styles.error]: props.failed,
            [styles.reveal]: seenRunning() && !props.running,
          }}
          role={props.failed ? 'alert' : 'status'}
        >
          {props.label}
        </span>
        <span class={`message-stats ${styles.stats}`} aria-label="执行统计">
          <Show when={props.elapsed}>
            <span role="timer">{props.elapsed}</span>
          </Show>
          <Show when={props.execution.usage.input_tokens > 0}>
            <span>{shortNumber(props.execution.usage.input_tokens)} in</span>
          </Show>
          <Show when={props.execution.usage.output_tokens > 0}>
            <span>{shortNumber(props.execution.usage.output_tokens)} out</span>
          </Show>
          <Show when={props.tools > 0}>
            <span>{shortNumber(props.tools)} tools</span>
          </Show>
          <Show when={props.execution.usage.output_tokens > 0 && props.execution.usage.generation_ms > 0}>
            <span>
              {formatTokensPerSecond(
                props.execution.usage.output_tokens,
                props.execution.usage.generation_ms,
              )}{' '}
              tok/s
            </span>
          </Show>
        </span>
      </TooltipTrigger>
    </Tooltip>
  );
}
