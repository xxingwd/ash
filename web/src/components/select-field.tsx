import { Select } from '@kobalte/core/select';
import { children, createComputed, createMemo, createSignal, on, onMount, Show, type JSX } from 'solid-js';
import { Icon } from './icon';
import { PickerSearch } from './picker-search';
import { ScrollArea } from './scroll-area';
import styles from './select-field.module.css';

// Keep the distinguishing suffix visible when many refs share a long prefix.
function CompactLabel(props: { label: string }) {
  const parts = () => props.label.match(/^(.{14,})(.{10})$/u);
  return (
    <Show when={parts()} fallback={props.label}>
      {(match) => (
        <span class={styles.compact}>
          <span>{match()[1]}</span>
          <span>{match()[2]}</span>
        </span>
      )}
    </Show>
  );
}

export type SelectOption = { value: string; label: string };

export function SelectField(props: {
  label: string;
  fieldLabel?: string;
  valueLabel?: (value: string) => string;
  placeholder?: string;
  searchLabel?: string;
  variant?: 'default' | 'filter' | 'outlined';
  submenu?: JSX.Element;
  options: SelectOption[];
  value: string;
  disabled?: boolean;
  /** Root layout hook only; trigger appearance belongs to this control. */
  class?: string;
  onChange: (value: string) => void;
  onOpenChange?: (open: boolean) => void;
  onCloseAutoFocus?: (event: Event) => void;
}) {
  const submenu = children(() => props.submenu);
  let field!: HTMLDivElement;
  let listbox: HTMLDivElement | undefined;
  const [open, setOpen] = createSignal(false);
  const [query, setQuery] = createSignal('');
  // Kobalte reconciles selected keys when options change. That reconciliation
  // must not count as a second click on the already selected branch.
  const [filtering, setFiltering] = createSignal(false);
  function filter(value: string) {
    setFiltering(true);
    setQuery(value);
    queueMicrotask(() => setFiltering(false));
  }
  function changeOpen(next: boolean) {
    setOpen(next);
    if (!next && query()) filter('');
    props.onOpenChange?.(next);
  }
  // Capture before Select.Trigger interprets horizontal arrows as immediate selection.
  function bindSubmenuKeys(node: HTMLElement) {
    if (submenu()) node.addEventListener('keydown', navigateSubmenu, true);
  }
  function navigateSubmenu(event: KeyboardEvent) {
    if (event.target instanceof HTMLInputElement) return;
    if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    event.preventDefault();
    event.stopPropagation();
    changeOpen(event.key === 'ArrowRight');
  }
  const [dialogMount, setDialogMount] = createSignal<HTMLElement>();
  // Kobalte 0.13 rebuilds option nodes on catalog changes. Capture focus before its collection updates,
  // then restore only a lost menu focus through the public listbox ref, retaining its keyboard delegate.
  createComputed(
    on(
      () => props.options,
      () => {
        const focused = listbox?.contains(document.activeElement);
        queueMicrotask(() => {
          if (focused && open() && listbox?.isConnected && document.activeElement === document.body)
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
  const matches = createMemo(() => {
    const term = query().trim().toLowerCase();
    return term ? options().filter((option) => option.label.toLowerCase().includes(term)) : options();
  });
  const selected = createMemo(() => options().find((option) => option.value === props.value));
  const visibleSelection = () => matches().find((option) => option.value === props.value);
  onMount(() => setDialogMount(field.closest<HTMLElement>('[role="dialog"]') ?? undefined));
  return (
    <Select<SelectOption>
      placeholder={selected() && props.valueLabel ? props.valueLabel(props.value) : props.placeholder}
      ref={field}
      class={`select-field ${styles.root}${props.fieldLabel ? ' form-field' : ''}${props.class ? ` ${props.class}` : ''}`}
      disabled={props.disabled}
      open={open()}
      onOpenChange={changeOpen}
      options={matches()}
      value={visibleSelection() ?? null}
      // Kobalte reserves the empty key for placeholders; empty domain values are valid options here.
      optionValue={(option) => `option:${option.value}`}
      optionTextValue="label"
      allowDuplicateSelectionEvents={!!submenu() && !filtering()}
      onChange={(option) => {
        if (option && (submenu() || option.value !== props.value)) props.onChange(option.value);
      }}
      gutter={4}
      sameWidth={false}
      placement={submenu() ? 'right-end' : 'bottom'}
      flip={submenu() ? 'top-start' : true}
      getAnchorRect={(anchor) => (submenu() ? dialogMount() : anchor)?.getBoundingClientRect()}
      itemComponent={(props) => (
        <Select.Item item={props.item} class="select-option">
          <Select.ItemLabel
            class={styles.optionLabel}
            aria-label={submenu() ? props.item.rawValue.label : undefined}
            title={submenu() ? props.item.rawValue.label : undefined}
          >
            <Show when={submenu()} fallback={props.item.rawValue.label}>
              <CompactLabel label={props.item.rawValue.label} />
            </Show>
          </Select.ItemLabel>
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
          [styles.submenu]: !!submenu(),
        }}
        ref={bindSubmenuKeys}
        aria-label={props.label}
        title={props.valueLabel ? selected()?.label : undefined}
      >
        {submenu()}
        <Select.Value<SelectOption> class={styles.value}>
          {(state) => {
            const option = state.selectedOption();
            if (!option) return;
            const label = props.valueLabel?.(option.value) ?? option.label;
            return submenu() ? <CompactLabel label={label} /> : label;
          }}
        </Select.Value>
        <Select.Icon class={`select-icon ${styles.icon}`}>
          <Icon name="chevron" />
        </Select.Icon>
      </Select.Trigger>
      <Select.Portal mount={dialogMount()}>
        <Select.Content
          ref={bindSubmenuKeys}
          class="select-menu"
          classList={{ [styles.flyout]: !!submenu() }}
          onCloseAutoFocus={props.onCloseAutoFocus}
        >
          <Show when={props.searchLabel && options().length > 6}>
            <PickerSearch
              label={props.searchLabel!}
              value={query()}
              onChange={filter}
              list={() => listbox}
              chooseFirst={() => {
                const first = matches()[0];
                if (first) {
                  props.onChange(first.value);
                  changeOpen(false);
                }
              }}
            />
            <Show when={!matches().length}>
              <span role="status" class="empty-copy">
                没有匹配项
              </span>
            </Show>
          </Show>
          <Select.Listbox ref={listbox} as={ScrollArea} class="select-listbox" aria-label={props.label} />
        </Select.Content>
      </Select.Portal>
    </Select>
  );
}
