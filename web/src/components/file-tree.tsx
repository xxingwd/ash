import { ScrollArea } from './scroll-area';
import { Button } from '@kobalte/core/button';
import { createVirtualizer, defaultRangeExtractor, observeElementRect } from '@tanstack/solid-virtual';
import { For, Show, createMemo, createSignal, onMount, onCleanup } from 'solid-js';
import { ChevronRight, ArrowUpRight } from 'lucide-solid';
import type { TreeRow } from '../file-tree';
import { FileIcon } from './file-icon';
import { Spinner } from './icon';

export function FileTree(props: {
  rows: readonly TreeRow[];
  active?: string;
  label: string;
  rowClass?: string;
  busy?: (path: string) => boolean;
  status?: (path: string) => { code: string; label: string } | undefined;
  onToggle: (row: TreeRow) => void;
  onOpen: (row: TreeRow) => void;
}) {
  let scroll!: HTMLDivElement;
  const [focused, setFocused] = createSignal<string>();
  const rowByPath = createMemo(() => new Map(props.rows.map((row) => [row.path, row])));
  const tabStop = createMemo(
    () => [focused(), props.active].find((path) => path && rowByPath().has(path)) ?? props.rows[0]?.path,
  );
  const touch = matchMedia('(pointer: coarse), (max-width: 1050px)');
  const virtual = createVirtualizer<HTMLDivElement, HTMLButtonElement>({
    get count() {
      return props.rows.length;
    },
    getScrollElement: () => scroll,
    estimateSize: () => (touch.matches ? 44 : 30),
    observeElementRect: (instance, update) =>
      observeElementRect(instance, (rect) => {
        // Retained workspace tabs briefly have zero dimensions while hidden.
        if (rect.height > 0) update(rect);
      }),
    overscan: 10,
    getItemKey: (index) => props.rows[index].path,
    rangeExtractor: (range) => {
      const indexes = defaultRangeExtractor(range);
      const index = props.rows.findIndex((row) => row.path === focused());
      return index < 0 || indexes.includes(index) ? indexes : [...indexes, index].sort((a, b) => a - b);
    },
  });
  onMount(() => {
    const measure = () => virtual.measure();
    touch.addEventListener('change', measure);
    onCleanup(() => touch.removeEventListener('change', measure));
  });
  const itemByPath = createMemo(
    () => new Map(virtual.getVirtualItems().map((item) => [String(item.key), item])),
  );
  const focus = (index: number) => {
    const target = Math.max(0, Math.min(props.rows.length - 1, index));
    const row = props.rows[target];
    if (!row) return;
    setFocused(row.path);
    virtual.scrollToIndex(target, { align: 'auto' });
    queueMicrotask(() =>
      scroll.querySelector<HTMLButtonElement>(`[data-path="${CSS.escape(row.path)}"]`)?.focus(),
    );
  };
  const navigate = (event: KeyboardEvent, row: TreeRow) => {
    const index = props.rows.findIndex((entry) => entry.path === row.path);
    switch (event.key) {
      case 'ArrowDown':
        focus(index + 1);
        break;
      case 'ArrowUp':
        focus(index - 1);
        break;
      case 'Home':
        focus(0);
        break;
      case 'End':
        focus(props.rows.length - 1);
        break;
      case 'ArrowRight':
        if (row.directory) {
          if (!row.expanded) props.onToggle(row);
          else if (props.rows[index + 1]?.depth > row.depth) focus(index + 1);
        }
        break;
      case 'ArrowLeft': {
        if (row.expanded) props.onToggle(row);
        else {
          const parent = props.rows.findLastIndex((entry, at) => at < index && entry.depth < row.depth);
          if (parent >= 0) focus(parent);
        }
        break;
      }
      default:
        return;
    }
    event.preventDefault();
    event.stopPropagation();
  };
  return (
    <ScrollArea class="resource-scroll file-tree-scroll" ref={scroll} role="tree" aria-label={props.label}>
      <div class="file-tree" style={{ height: `${virtual.getTotalSize()}px` }}>
        <For each={virtual.getVirtualItems().map((item) => String(item.key))}>
          {(path) => (
            <Show when={rowByPath().get(path)}>
              {(row) => (
                <Button
                  class="file-tree-row"
                  classList={{ [props.rowClass ?? '']: !!props.rowClass }}
                  role="treeitem"
                  aria-label={row().name}
                  aria-level={row().depth + 1}
                  aria-expanded={row().directory ? row().expanded : undefined}
                  aria-selected={!row().directory && props.active === path}
                  tabIndex={tabStop() === path ? 0 : -1}
                  data-path={path}
                  data-selected={props.active === path ? '' : undefined}
                  title={`${path}${props.status?.(path) ? ` · ${props.status(path)!.label}` : ''}`}
                  style={{
                    top: `${itemByPath().get(path)?.start ?? 0}px`,
                    'padding-inline-start': `${8 + row().depth * 16}px`,
                  }}
                  onFocus={() => setFocused(path)}
                  onKeyDown={(event) => navigate(event, row())}
                  onClick={() => (row().directory ? props.onToggle(row()) : props.onOpen(row()))}
                >
                  <For each={Array.from({ length: row().depth })}>
                    {(_, index) => <span class="tree-guide" style={{ left: `${15 + index() * 16}px` }} />}
                  </For>
                  <span class="tree-chevron">
                    <Show when={row().directory}>
                      <ChevronRight classList={{ expanded: row().expanded }} />
                    </Show>
                  </span>
                  <Show when={!props.busy?.(path)} fallback={<Spinner />}>
                    <FileIcon name={row().name} directory={row().directory} expanded={row().expanded} />
                  </Show>
                  <span class="tree-label">{row().name}</span>
                  <Show when={row().symlink}>
                    <ArrowUpRight class="tree-symlink" />
                  </Show>
                  <Show when={props.status?.(path)}>
                    {(status) => (
                      <span class="git-status" data-status={status().code} aria-label={status().label}>
                        {status().code === '?' ? 'U' : status().code === 'U' ? '!' : status().code}
                      </span>
                    )}
                  </Show>
                </Button>
              )}
            </Show>
          )}
        </For>
      </div>
    </ScrollArea>
  );
}
