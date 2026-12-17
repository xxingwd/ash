import { createVirtualizer, defaultRangeExtractor, type Range } from '@tanstack/solid-virtual';
import { commandSearch } from '../command-search';
import { Tooltip, TooltipTrigger } from './tooltip';
import * as Dialog from '@kobalte/core/dialog';
import { Combobox, useComboboxContext } from '@kobalte/core/combobox';
import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import {
  restoreOverlayFocus,
  commandPaletteOpen,
  takeCommandOrigin,
  setCommandPaletteOpen,
} from '../overlays';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';
import { assignScroll } from '../reading';
import styles from './command-palette.module.css';

export type Command = {
  id: string;
  label: string;
  detail: string;
  keys?: string;
  keywords?: string;
  disabled?: boolean;
  run: () => void;
};

export function CommandPalette(props: {
  commands: () => Command[];
  sessions: (search: boolean) => Command[];
}) {
  const [query, setQuery] = createSignal('');
  const [revealRequest, setRevealRequest] = createSignal(0);
  let input!: HTMLInputElement;
  let returnFocus: HTMLElement | null = null;
  let executing: Command | null = null;
  const searching = createMemo(() => !!query().trim());
  const commands = createMemo(() => commandSearch(props.commands()));
  const sessions = createMemo(() => commandSearch(props.sessions(searching())));
  const filtered = createMemo(() => [...commands()(query()), ...sessions()(query())]);
  const ids = createMemo(() => filtered().map((command) => command.id));
  const commandsById = createMemo(() => new Map(filtered().map((command) => [command.id, command])));
  const optionId = (id: string) => `command-option-${encodeURIComponent(id)}`;
  createEffect(() => {
    if (commandPaletteOpen()) {
      returnFocus = takeCommandOrigin();
      executing = null;
      setQuery('');
    }
  });
  function execute(command: Command) {
    if (command.disabled || executing) return;
    executing = command;
    setCommandPaletteOpen(false);
  }
  function Results() {
    const context = useComboboxContext();
    const manager = () => context.listState().selectionManager();
    const selected = () => manager().focusedKey();
    const selectedIndex = createMemo(() => ids().indexOf(selected() ?? ''));
    // Keep a still-valid business identity through title, status and ordering updates.
    createEffect(() => {
      const command = commandsById().get(selected() ?? '');
      if (!command || command.disabled)
        manager().setFocusedKey(filtered().find((command) => !command.disabled)?.id);
    });
    let results!: HTMLDivElement;
    const virtual = createVirtualizer<HTMLDivElement, HTMLDivElement>({
      get count() {
        return ids().length;
      },
      getScrollElement: () => results,
      estimateSize: () => 52,
      overscan: 5,
      get getItemKey() {
        const keys = ids();
        return (index: number) => keys[index];
      },
      // aria-activedescendant must also resolve after wrapping or a manual scroll.
      get rangeExtractor() {
        const index = selectedIndex();
        return (range: Range) => {
          const visible = defaultRangeExtractor(range);
          if (index >= 0 && index < range.count && !visible.includes(index)) visible.push(index);
          return visible.sort((a, b) => a - b);
        };
      },
    });
    const visible = createMemo(
      () => new Map(virtual.getVirtualItems().map((item) => [String(item.key), item])),
    );
    // Keyboard/search follows the selection; direct list interaction releases it.
    let following = true;
    let scrollTop = 0;
    let frame = 0;
    const pause = () => {
      following = false;
    };
    const scroll = () => {
      // Shrinking content may clamp scrollTop without a user scroll.
      const clamped = Math.max(0, Math.min(scrollTop, results.scrollHeight - results.clientHeight));
      if (results.scrollTop !== clamped) pause();
      scrollTop = results.scrollTop;
    };
    const schedule = () => {
      if (!following || frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        scroll();
        if (!following) return;
        const id = selected();
        const option = id && document.getElementById(optionId(id));
        if (!option) return;
        const box = option.getBoundingClientRect();
        const top = results.getBoundingClientRect().top + results.clientTop;
        const bottom = top + results.clientHeight;
        // Oversized options align at the top rather than alternating between both edges.
        const shift =
          box.top < top || box.height > results.clientHeight
            ? box.top - top
            : Math.max(0, box.bottom - bottom);
        assignScroll(results, results.scrollTop + shift);
        scrollTop = results.scrollTop;
      });
    };
    const resize = new ResizeObserver(schedule);
    onMount(() => resize.observe(results));
    onCleanup(() => {
      resize.disconnect();
      cancelAnimationFrame(frame);
    });
    createEffect(() => {
      selected();
      selectedIndex();
      schedule();
    });
    createEffect(
      on(revealRequest, () => {
        following = true;
        scrollTop = results.scrollTop;
        schedule();
      }),
    );
    return (
      <Combobox.Listbox<string, never, typeof ScrollArea>
        as={ScrollArea}
        ref={results}
        id="command-results"
        class="command-results"
        onScroll={scroll}
        onWheel={pause}
        onPointerDown={pause}
        onScrollDragChange={(dragging) => {
          if (dragging) pause();
        }}
        scrollToItem={schedule}
      >
        {(collection) => (
          <Show
            when={ids().length}
            fallback={
              <p class="settings-empty" role="status">
                没有匹配的命令或会话
              </p>
            }
          >
            <div class={styles.list} style={{ height: `${virtual.getTotalSize()}px` }}>
              <For each={[...visible().keys()]}>
                {(id) => {
                  let option!: HTMLDivElement;
                  const initial = collection().getItem(id)!;
                  const initialCommand = commandsById().get(id)!;
                  const item = () => collection().getItem(id) ?? initial;
                  const command = () => commandsById().get(id) ?? initialCommand;
                  onMount(() => {
                    virtual.measureElement(option);
                    resize.observe(option);
                  });
                  onCleanup(() => resize.unobserve(option));
                  return (
                    <Combobox.Item
                      as="div"
                      ref={option}
                      item={item()}
                      id={optionId(id)}
                      class={`command-option ${styles.item}`}
                      data-index={visible().get(id)?.index}
                      style={{ transform: `translateY(${visible().get(id)?.start ?? 0}px)` }}
                      onPointerMove={(event) => {
                        if (event.pointerType === 'mouse' && !event.buttons) pause();
                      }}
                    >
                      <div>
                        <Combobox.ItemLabel as="span">{command().label}</Combobox.ItemLabel>
                        <Combobox.ItemDescription as="small">{command().detail}</Combobox.ItemDescription>
                      </div>
                      <Show when={command().keys}>
                        <kbd>{command().keys}</kbd>
                      </Show>
                    </Combobox.Item>
                  );
                }}
              </For>
            </div>
          </Show>
        )}
      </Combobox.Listbox>
    );
  }
  function Search() {
    // Kobalte queries the DOM before a newly focused virtual row is mounted.
    const context = useComboboxContext();
    const active = () => context.listState().selectionManager().focusedKey();
    onMount(() => {
      const guard = (event: KeyboardEvent) => {
        // Kobalte 0.13 handles Enter even when default is prevented.
        if (event.isComposing || event.keyCode === 229) event.stopImmediatePropagation();
      };
      input.addEventListener('keydown', guard, true);
      onCleanup(() => input.removeEventListener('keydown', guard, true));
    });
    return (
      <Combobox.Control class="command-search">
        <Icon name="search" />
        <Combobox.Input
          class="text-input"
          ref={input}
          id="command-search"
          aria-activedescendant={active() ? optionId(active()!) : undefined}
          aria-label="搜索命令或会话"
          onKeyDown={(event) => {
            if (['ArrowDown', 'ArrowUp', 'Home', 'End', 'PageDown', 'PageUp'].includes(event.key))
              setRevealRequest((request) => request + 1);
          }}
        />
        <Tooltip content="关闭命令面板">
          <TooltipTrigger as={Dialog.CloseButton} class="icon-button" aria-label="关闭命令面板">
            <Icon name="close" />
          </TooltipTrigger>
        </Tooltip>
      </Combobox.Control>
    );
  }
  return (
    <Dialog.Root
      open={commandPaletteOpen()}
      onOpenChange={setCommandPaletteOpen}
      translations={{ dismiss: '关闭' }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content
          id="command-palette"
          class="dialog-content command-palette"
          aria-modal="true"
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            input.focus();
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            const command = executing;
            executing = null;
            restoreOverlayFocus(returnFocus);
            if (command) {
              // Kobalte releases its focus scope after this callback. Run the command
              // at that lifecycle boundary, not in a timer racing the focus trap.
              queueMicrotask(() => {
                command.run();
                restoreOverlayFocus(returnFocus);
              });
            }
          }}
        >
          <Dialog.Title class="sr-only">命令面板</Dialog.Title>
          <Dialog.Description class="sr-only">
            搜索命令或会话，使用上下方向键选择，Enter 执行，Esc 关闭。
          </Dialog.Description>
          <Combobox<string>
            class={styles.root}
            open
            virtualized
            shouldFocusWrap
            allowsEmptyCollection
            closeOnSelection={false}
            noResetInputOnBlur
            value={null}
            options={ids()}
            optionLabel={(id) => commandsById().get(id)?.label ?? id}
            optionTextValue={(id) => commandsById().get(id)?.label ?? id}
            optionDisabled={(id) => !!commandsById().get(id)?.disabled}
            defaultFilter={() => true}
            placeholder="搜索命令或会话…"
            translations={{
              triggerLabel: '显示命令',
              listboxLabel: '命令',
              focusAnnouncement: (label) => label,
              countAnnouncement: () => undefined,
              selectedAnnouncement: (label) => `执行 ${label}`,
            }}
            onInputChange={(value) => {
              setQuery(value);
              setRevealRequest((request) => request + 1);
            }}
            onChange={(id) => {
              const command = id && commandsById().get(id);
              if (command) execute(command);
            }}
          >
            <Search />
            <Results />
          </Combobox>
          <div class="command-footer">
            <span>
              <kbd>↑</kbd>
              <kbd>↓</kbd> 选择
            </span>
            <span>
              <kbd>Enter</kbd> 执行
            </span>
            <span>
              <kbd>Esc</kbd> 关闭
            </span>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
