import { Switch } from '@kobalte/core/switch';
import styles from './switch-field.module.css';

export function SwitchField(props: {
  label: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <Switch class={styles.root} checked={props.checked} disabled={props.disabled} onChange={props.onChange}>
      <Switch.Input aria-label={props.label} />
      <Switch.Control class={styles.control} aria-hidden="true">
        <span class={styles.track}>
          <Switch.Thumb as="span" class={styles.thumb} />
        </span>
      </Switch.Control>
    </Switch>
  );
}
