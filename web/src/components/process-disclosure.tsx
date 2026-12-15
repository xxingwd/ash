import { Collapsible } from '@kobalte/core/collapsible';
import { Show, type JSX } from 'solid-js';
import { prepareDisclosure, revealProcessExpansion } from '../reading';
import { DetailContent } from './detail-content';
import { Icon } from './icon';
import styles from './process-disclosure.module.css';

/** Shared process Item presentation; the caller owns grouping and scroll behavior. */
export function ProcessLabel(props: {
  children: JSX.Element;
  classList?: Record<string, boolean | undefined>;
  role?: 'status' | 'alert';
}) {
  return (
    <span class={styles.processLabel} classList={props.classList} role={props.role}>
      {props.children}
    </span>
  );
}

export function ProcessDisclosure(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  label: JSX.Element;
  ariaLabel?: string;
  header?: (trigger: JSX.Element) => JSX.Element;
  chevron?: boolean;
  summary?: boolean;
  disabled?: boolean;
  children: JSX.Element;
}) {
  let root!: HTMLDivElement;
  const trigger = () => (
    <Collapsible.Trigger
      aria-label={props.ariaLabel}
      class={`disclosure-trigger ${styles.processLabel} ${styles.disclosure}`}
      classList={{ [styles.summary]: props.summary }}
    >
      {props.label}
      <Show when={props.summary || props.chevron}>
        <Icon name="chevron" class={styles.chevron} />
      </Show>
    </Collapsible.Trigger>
  );
  return (
    <Collapsible
      ref={root}
      disabled={props.disabled}
      open={props.open}
      onOpenChange={(open) => {
        prepareDisclosure(root, open);
        props.onOpenChange(open);
        if (open) revealProcessExpansion(root);
      }}
    >
      {props.header ? props.header(trigger()) : trigger()}
      <DetailContent bodyClass={styles.content}>{props.children}</DetailContent>
    </Collapsible>
  );
}
