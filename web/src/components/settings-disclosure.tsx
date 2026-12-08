import { Collapsible } from '@kobalte/core/collapsible';
import { Show, type JSX } from 'solid-js';
import { Icon } from './icon';
import styles from './settings-disclosure.module.css';

/** The caller owns disclosure state and content; actions remain outside the trigger. */
export function SettingsDisclosureRow(props: {
  variant?: 'standard' | 'preview';
  triggerClass?: string;
  label?: string;
  summary?: string;
  children: JSX.Element;
  action?: JSX.Element;
}) {
  const preview = () => props.variant === 'preview';
  return (
    <div class={styles.row} classList={{ [styles.previewRow]: preview() }}>
      <Collapsible.Trigger
        class={`${styles.trigger} ${props.triggerClass ?? ''}`}
        classList={{ [styles.preview]: preview(), [styles.withSummary]: preview() && !!props.summary }}
        type="button"
        aria-label={props.label}
      >
        <Show when={!preview()}>
          <Icon name="chevron" class={styles.chevron} />
        </Show>
        {props.children}
        <Show when={props.summary}>
          <span class={`skill-summary ${styles.summary}`} aria-hidden="true">
            {props.summary}
          </span>
        </Show>
        <Show when={preview()}>
          <Icon name="chevron" class={styles.chevron} />
        </Show>
      </Collapsible.Trigger>
      {props.action}
    </div>
  );
}
