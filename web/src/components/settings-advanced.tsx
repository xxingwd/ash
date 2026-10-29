import { Collapsible } from '@kobalte/core/collapsible';
import { createSignal, type JSX } from 'solid-js';
import { Icon } from './icon';

export function SettingsAdvanced(props: { label: string; children: JSX.Element }) {
  const [expanded, setExpanded] = createSignal(false);
  return (
    <Collapsible class="settings-advanced" open={expanded()} onOpenChange={setExpanded} forceMount>
      <Collapsible.Trigger class="settings-advanced-trigger" type="button">
        <Icon name="chevron" class="disclosure-chevron" />
        {props.label}
      </Collapsible.Trigger>
      <Collapsible.Content hidden={!expanded()}>{props.children}</Collapsible.Content>
    </Collapsible>
  );
}
