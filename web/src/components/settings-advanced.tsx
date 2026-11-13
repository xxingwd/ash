import { Collapsible } from '@kobalte/core/collapsible';
import { createSignal, type JSX } from 'solid-js';
import { Icon } from './icon';
import styles from './settings-advanced.module.css';

export function SettingsAdvanced(props: { label: string; children: JSX.Element }) {
  const [expanded, setExpanded] = createSignal(false);
  return (
    <Collapsible class="settings-advanced" open={expanded()} onOpenChange={setExpanded} forceMount>
      <Collapsible.Trigger class={`settings-advanced-trigger ${styles.trigger}`} type="button">
        <Icon name="chevron" class={`disclosure-chevron ${styles.chevron}`} />
        {props.label}
      </Collapsible.Trigger>
      <Collapsible.Content class="settings-advanced-content" hidden={!expanded()}>
        {props.children}
      </Collapsible.Content>
    </Collapsible>
  );
}
