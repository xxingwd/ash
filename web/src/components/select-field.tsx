import { Select } from '@kobalte/core/select';
import { createMemo, createSignal, onMount } from 'solid-js';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';

export type SelectOption = { value: string; label: string };

export function SelectField(props: {
  label: string;
  options: SelectOption[];
  value: string;
  disabled?: boolean;
  class?: string;
  onChange: (value: string) => void;
}) {
  let field!: HTMLDivElement;
  const [dialogMount, setDialogMount] = createSignal<HTMLElement>();
  // Unrelated store updates must not reset Kobalte's collection and close an open menu.
  const options = createMemo(() => props.options, undefined, {
    equals: (previous, next) =>
      previous?.length === next.length &&
      previous.every(
        (option, index) => option.value === next[index].value && option.label === next[index].label,
      ),
  });
  onMount(() => setDialogMount(field.closest<HTMLElement>('[role="dialog"]') ?? undefined));
  return (
    <Select<SelectOption>
      ref={field}
      class={`select-field${props.class ? ` ${props.class}` : ''}`}
      disabled={props.disabled}
      options={options()}
      value={options().find((option) => option.value === props.value)}
      // Kobalte reserves the empty key for placeholders; empty domain values are valid options here.
      optionValue={(option) => `option:${option.value}`}
      optionTextValue="label"
      onChange={(option) => {
        if (option && option.value !== props.value) props.onChange(option.value);
      }}
      gutter={4}
      sameWidth={false}
      itemComponent={(props) => (
        <Select.Item item={props.item} class="select-option">
          <Select.ItemLabel>{props.item.rawValue.label}</Select.ItemLabel>
          <Select.ItemIndicator class="select-option-indicator">
            <Icon name="check" />
          </Select.ItemIndicator>
        </Select.Item>
      )}
    >
      <Select.Trigger class="select-trigger" aria-label={props.label}>
        <Select.Value<SelectOption>>{(state) => state.selectedOption()?.label}</Select.Value>
        <Select.Icon class="select-icon">
          <Icon name="chevron" />
        </Select.Icon>
      </Select.Trigger>
      <Select.Portal mount={dialogMount()}>
        <Select.Content class="select-menu">
          <Select.Listbox as={ScrollArea} class="select-listbox" aria-label={props.label} />
        </Select.Content>
      </Select.Portal>
    </Select>
  );
}
