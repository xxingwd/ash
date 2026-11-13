import { Collapsible, useCollapsibleContext } from '@kobalte/core/collapsible';
import type { JSX } from 'solid-js';
import styles from './detail-content.module.css';

/** Conversation details share one presence effect; Kobalte still owns mounting and disclosure semantics. */
export function DetailContent(props: { bodyClass?: string; children: JSX.Element }) {
  const context = useCollapsibleContext();
  return (
    <Collapsible.Content
      class={styles.root}
      inert={!context.isOpen()}
      aria-hidden={!context.isOpen() ? true : undefined}
    >
      <div class={`${styles.body}${props.bodyClass ? ` ${props.bodyClass}` : ''}`}>{props.children}</div>
    </Collapsible.Content>
  );
}
