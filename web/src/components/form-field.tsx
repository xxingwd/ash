import { TextField, type TextFieldRootOptions } from '@kobalte/core/text-field';
import { splitProps, type JSX } from 'solid-js';

export function FormField(
  props: Pick<TextFieldRootOptions, 'value' | 'disabled' | 'onChange'> & {
    label: string;
    accessibleLabel?: string;
    children: JSX.Element;
  },
) {
  const [local, field] = splitProps(props, ['label', 'accessibleLabel', 'children']);
  return (
    <TextField {...field} class="form-field">
      <TextField.Label aria-label={local.accessibleLabel}>{local.label}</TextField.Label>
      {local.children}
    </TextField>
  );
}
