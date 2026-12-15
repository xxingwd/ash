import { Show, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';

import type { ToolResource } from '../protocol';

import { sessionPath } from '../navigation';

import { copyText } from '../clipboard';

import { IconButton } from './icon-button';
import { Icon } from './icon';

import styles from './tool-call.module.css';

/** Resource controls are siblings of the disclosure trigger, not nested in it. */
export function ToolResourceAction(props: {
  resource: ToolResource;
  directory?: string;
  label: string;
  disabled?: boolean;
  activate: (event: MouseEvent) => void;
}) {
  const href = () => {
    const value = props.resource;
    if (value.kind === 'session') return sessionPath(value.session_id);
    if (value.kind === 'url') return value.url;
    if (value.kind === 'file' && props.directory)
      return `/api/workspace/file?${new URLSearchParams({ directory: props.directory, path: value.path })}`;
  };
  return (
    <Show when={props.label}>
      <Show
        when={href()}
        fallback={
          <Button
            class={`tool-file ${styles.headerControl}`}
            disabled={props.disabled || props.resource.kind !== 'edit'}
            onClick={props.activate}
          >
            {props.label}
          </Button>
        }
      >
        {(url) => (
          <a
            class={`tool-file ${styles.headerControl}`}
            href={props.disabled ? undefined : url()}
            aria-disabled={props.disabled || undefined}
            onClick={props.activate}
            target={props.resource.kind === 'url' ? '_blank' : undefined}
            rel="noopener noreferrer"
          >
            {props.label}
          </a>
        )}
      </Show>
    </Show>
  );
}

export function ToolSection(props: { kind: 'input' | 'output'; text: string; children?: JSX.Element }) {
  const label = () => (props.kind === 'input' ? '输入' : '输出');
  return (
    <section class={`tool-section tool-${props.kind} ${styles.section}`} aria-label={label()}>
      <div class={styles.heading}>
        <span>{label()}</span>
        <IconButton
          variant="action"
          data-copy-output={props.kind === 'output' ? '' : undefined}
          aria-label={`复制${label()}`}
          tooltip={`复制${label()}`}
          onClick={() => copyText(props.text)}
        >
          <Icon name="copy" />
        </IconButton>
      </div>
      <Show when={props.children} fallback={<pre class={`tool-text ${styles.text}`}>{props.text}</pre>}>
        {props.children}
      </Show>
    </section>
  );
}
