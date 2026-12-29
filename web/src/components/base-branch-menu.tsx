import { Listbox } from '@kobalte/core/listbox';
import { Popover } from '@kobalte/core/popover';
import { createMemo, createSignal, Show } from 'solid-js';
import { baseLabel } from '../git-branch';
import { Icon } from './icon';
import { PickerSearch } from './picker-search';
import { ScrollArea } from './scroll-area';
import type { SelectOption } from './select-field';
import styles from './base-branch-menu.module.css';

export function BaseBranchMenu(props: {
  anchor: () => HTMLElement;
  options: SelectOption[];
  selected?: SelectOption;
  onChange: (ref: string) => void;
}) {
  const [open, setOpen] = createSignal(false);
  const [query, setQuery] = createSignal('');
  let chosen = false;
  const matches = createMemo(() => {
    const term = query().trim().toLowerCase();
    return term ? props.options.filter((option) => option.label.toLowerCase().includes(term)) : props.options;
  });
  let list!: HTMLDivElement;
  function changeOpen(next: boolean) {
    setOpen(next);
    if (!next) setQuery('');
  }
  function choose(ref?: string) {
    if (!ref) return;
    chosen = true;
    changeOpen(false);
    props.onChange(ref);
  }
  function navigate(event: KeyboardEvent) {
    if (
      event.target instanceof HTMLInputElement ||
      event.isComposing ||
      event.altKey ||
      event.ctrlKey ||
      event.metaKey
    )
      return;
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    event.preventDefault();
    changeOpen(event.key === 'ArrowRight');
  }
  return (
    <Popover
      open={open()}
      onOpenChange={changeOpen}
      gutter={4}
      placement="right-end"
      flip="top-start"
      getAnchorRect={() => props.anchor().getBoundingClientRect()}
    >
      <Popover.Trigger
        class={styles.trigger}
        aria-label="基准分支"
        title={props.selected?.label}
        onKeyDown={navigate}
      >
        <Icon name="git" />
        分支
        <span class={styles.value}>
          <Show when={props.selected} fallback="选择">
            {(option) => <CompactLabel label={baseLabel(option().value)} />}
          </Show>
        </span>
        <Icon name="chevron" />
      </Popover.Trigger>
      <Popover.Portal mount={props.anchor()}>
        <Popover.Content
          class={`select-menu ${styles.flyout}`}
          aria-label="选择基准分支"
          onKeyDown={navigate}
          onOpenAutoFocus={(event) => event.preventDefault()}
          onCloseAutoFocus={(event) => {
            if (chosen) event.preventDefault();
            chosen = false;
          }}
        >
          <Show when={props.options.length > 6}>
            <PickerSearch
              label="搜索分支"
              value={query()}
              onChange={setQuery}
              list={() => list}
              chooseFirst={() => choose(matches()[0]?.value)}
            />
            <Show when={!matches().length}>
              <span role="status" class="empty-copy">
                没有匹配项
              </span>
            </Show>
          </Show>
          <Listbox
            as={ScrollArea}
            ref={list}
            class="select-listbox"
            aria-label="基准分支"
            options={matches()}
            optionValue="value"
            optionTextValue="label"
            value={props.selected ? [props.selected.value] : []}
            autoFocus
            shouldFocusOnHover
            selectOnFocus={false}
            disallowEmptySelection
            allowDuplicateSelectionEvents
            shouldSelectOnPressUp
            onChange={([ref]) => choose(ref)}
            renderItem={(item) => (
              <Listbox.Item item={item} class="select-option">
                <Listbox.ItemLabel
                  class={styles.optionLabel}
                  title={item.rawValue.label}
                  aria-label={item.rawValue.label}
                >
                  <CompactLabel label={item.rawValue.label} />
                </Listbox.ItemLabel>
                <Listbox.ItemIndicator class="select-option-indicator">
                  <Icon name="check" />
                </Listbox.ItemIndicator>
              </Listbox.Item>
            )}
          />
        </Popover.Content>
      </Popover.Portal>
    </Popover>
  );
}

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
