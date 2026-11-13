import { Checkbox } from '@kobalte/core/checkbox';
import { Show, type JSX } from 'solid-js';
import { Icon } from './icon';
import styles from './check-field.module.css';

export function CheckField(props: {
  label: string;
  children?: JSX.Element;
  checked: boolean;
  disabled?: boolean;
  /** Root layout hook for width, flex and placement; control appearance is owned here. */
  class?: string;
  onChange: (checked: boolean) => void;
}) {
  return (
    <Checkbox
      class={`${styles.root}${props.class ? ` ${props.class}` : ''}`}
      checked={props.checked}
      disabled={props.disabled}
      onChange={props.onChange}
    >
      <Checkbox.Input />
      <Checkbox.Label class={styles.label}>
        <span class={styles.control} aria-hidden="true">
          <Checkbox.Indicator forceMount class={styles.indicator}>
            <Icon name="check" />
          </Checkbox.Indicator>
        </span>
        <Show when={props.children} fallback={<span class="sr-only">{props.label}</span>}>
          {props.children}
        </Show>
      </Checkbox.Label>
    </Checkbox>
  );
}
