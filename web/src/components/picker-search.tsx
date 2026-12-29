import { TextField } from '@kobalte/core/text-field';

export function PickerSearch(props: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  list: () => HTMLElement | undefined;
  chooseFirst: () => void;
}) {
  return (
    <TextField class="form-field" value={props.value} onChange={props.onChange}>
      <TextField.Label class="sr-only">{props.label}</TextField.Label>
      <TextField.Input
        placeholder={props.label}
        autocomplete="off"
        spellcheck={false}
        onKeyDown={(event) => {
          if (event.isComposing) return;
          if (event.key === 'Enter') {
            event.preventDefault();
            props.chooseFirst();
          } else if (event.key === 'ArrowDown') {
            event.preventDefault();
            props.list()?.querySelector<HTMLElement>('[role="option"]')?.focus();
          }
        }}
      />
    </TextField>
  );
}
