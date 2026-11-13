import { TextField, type TextFieldRootOptions } from '@kobalte/core/text-field';
import { splitProps, Show, type JSX } from 'solid-js';
import styles from './form-field.module.css';

export function FormField(
  props: Pick<TextFieldRootOptions, 'value' | 'disabled' | 'readOnly' | 'onChange'> & {
    label: string;
    accessibleLabel?: string;
    description?: string;
    children: JSX.Element;
  },
) {
  const [local, field] = splitProps(props, ['label', 'accessibleLabel', 'description', 'children']);
  return (
    <TextField {...field} class="form-field">
      <TextField.Label class="field-label" aria-label={local.accessibleLabel}>
        {local.label}
      </TextField.Label>
      {local.children}
      <Show when={local.description}>
        <TextField.Description class={styles.description}>{local.description}</TextField.Description>
      </Show>
    </TextField>
  );
}
