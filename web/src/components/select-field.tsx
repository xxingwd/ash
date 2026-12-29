import { Select } from '@kobalte/core/select';
import { createComputed, createMemo, createSignal, on, onMount, Show } from 'solid-js';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';
import styles from './select-field.module.css';

export type SelectOption = { value: string; label: string };

export function SelectField(props: {
  label: string;
  fieldLabel?: string;
  placeholder?: string;
  variant?: 'default' | 'filter' | 'outlined';
  options: SelectOption[];
  value: string;
  disabled?: boolean;
  /** Root layout hook only; trigger appearance belongs to this control. */
  class?: string;
  onChange: (value: string) => void;
  onOpenChange?: (open: boolean) => void;
}) {
  let field!: HTMLDivElement;
  let listbox: HTMLDivElement | undefined;
  let open = false;
  const [dialogMount, setDialogMount] = createSignal<HTMLElement>();
  // Kobalte 0.13 rebuilds option nodes on catalog changes. Capture focus before its collection updates,
  // then restore only a lost menu focus through the public listbox ref, retaining its keyboard delegate.
  createComputed(
    on(
      () => props.options,
      () => {
        const focused = listbox?.contains(document.activeElement);
        queueMicrotask(() => {
          if (focused && open && listbox?.isConnected && document.activeElement === document.body)
            listbox.focus({ preventScroll: true });
        });
      },
    ),
  );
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
      placeholder={props.placeholder}
      class={`select-field ${styles.root}${props.fieldLabel ? ' form-field' : ''}${props.class ? ` ${props.class}` : ''}`}
      disabled={props.disabled}
      onOpenChange={(next) => {
        open = next;
        props.onOpenChange?.(next);
      }}
      options={options()}
      value={options().find((option) => option.value === props.value)}
      // Kobalte reserves the empty key for placeholders; empty domain values are valid options here.
      optionValue={(option) => `option:${option.value}`}
      optionTextValue="label"
      allowDuplicateSelectionEvents={false}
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
      <Show when={props.fieldLabel}>
        <Select.Label class="field-label">{props.fieldLabel}</Select.Label>
      </Show>
      <Select.Trigger
        class={`select-trigger ${styles.trigger}`}
        classList={{
          [styles.filter]: props.variant === 'filter',
          [styles.outlined]: props.variant === 'outlined',
        }}
        aria-label={props.label}
      >
        <Select.Value<SelectOption> class={styles.value}>
          {(state) => state.selectedOption()?.label}
        </Select.Value>
        <Select.Icon class={`select-icon ${styles.icon}`}>
          <Icon name="chevron" />
        </Select.Icon>
      </Select.Trigger>
      <Select.Portal mount={dialogMount()}>
        <Select.Content class="select-menu">
          <Select.Listbox ref={listbox} as={ScrollArea} class="select-listbox" aria-label={props.label} />
        </Select.Content>
      </Select.Portal>
    </Select>
  );
}
