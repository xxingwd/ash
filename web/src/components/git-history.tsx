import { createDelayedLoading } from '../delayed-loading';
import { ScrollArea } from './scroll-area';
import { Button } from '@kobalte/core/button';
import { Listbox, useListboxContext, type ListboxItemProps } from '@kobalte/core/listbox';
import { createVirtualizer, defaultRangeExtractor } from '@tanstack/solid-virtual';
import { For, Show, createEffect, createMemo, createSignal, onCleanup, untrack } from 'solid-js';
import { GitCommitHorizontal } from 'lucide-solid';
import {
  COMMIT_ROW_HEIGHT,
  TOUCH_COMMIT_ROW_HEIGHT,
  commitGraph,
  graphWidth,
  laneColor,
  laneX,
  type CommitRow,
} from '../git-graph';
import type { GitCommit } from '../workspace-api';
import { formatLocalTime } from '../time';
import { createMediaQuery } from '../media';
import { textScalePercent } from '../fonts';
import { resizeVirtualRows } from '../virtual-rows';
import styles from './git-history.module.css';

type CommitRef = { label: string; kind: 'head' | 'tag' | 'remote' | 'branch' };

const relative = new Intl.RelativeTimeFormat('zh-CN', { numeric: 'auto' });
const units: [Intl.RelativeTimeFormatUnit, number][] = [
  ['year', 31_536_000_000],
  ['month', 2_592_000_000],
  ['week', 604_800_000],
  ['day', 86_400_000],
  ['hour', 3_600_000],
  ['minute', 60_000],
];

function relativeTime(seconds: number) {
  const delta = seconds * 1000 - Date.now();
  for (const [unit, size] of units) {
    if (Math.abs(delta) >= size) return relative.format(Math.round(delta / size), unit);
  }
  return '刚刚';
}

function commitRefs(commit: GitCommit): CommitRef[] {
  return commit.refs.map((ref) => {
    if (ref.startsWith('tag: ')) return { label: ref.slice(5), kind: 'tag' };
    if (ref.startsWith('HEAD -> ')) return { label: `HEAD → ${ref.slice(8)}`, kind: 'head' };
    if (ref === 'HEAD') return { label: 'HEAD', kind: 'head' };
    return { label: ref, kind: ref.includes('/') ? 'remote' : 'branch' };
  });
}

/** A virtualized commit lane graph with Kobalte-managed selection and focus. */
export function GitHistory(props: {
  commits: readonly GitCommit[];
  loading: boolean;
  loaded: boolean;
  error?: Error;
  hasNext: boolean;
  active?: string;
  onOpen: (commit: GitCommit) => void;
  onEndReached: () => void;
  onRetry: () => void;
}) {
  const initialLoading = createDelayedLoading(() => props.loading && !props.loaded);
  // The scrollport mounts only when there are commits to read.
  const [viewport, setViewport] = createSignal<HTMLDivElement | null>(null);
  // A ref fires before insertion; the virtualizer's observers need the element's window.
  const attachViewport = (element: HTMLDivElement) => queueMicrotask(() => setViewport(element));
  const [tail, setTail] = createSignal<HTMLDivElement>();
  createEffect(() => {
    const root = viewport(),
      end = tail();
    if (!root || !end || !props.hasNext || props.loading || props.error) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (root.clientHeight && entries.some((entry) => entry.isIntersecting)) props.onEndReached();
      },
      { root, rootMargin: '0px 0px 120px' },
    );
    observer.observe(end);
    onCleanup(() => observer.disconnect());
  });
  // Keep the focused option mounted until the destination receives focus.
  // Replacing the pin first unmounts that option; Kobalte does not retry focus.
  const [pinned, setPinned] = createSignal<readonly string[]>([]);
  // Touch targets match the file tree; pointer rows stay compact.
  const touch = createMediaQuery('(pointer: coarse), (max-width: 1050px)');
  const rowHeight = () =>
    Math.max(touch() ? TOUCH_COMMIT_ROW_HEIGHT : 0, COMMIT_ROW_HEIGHT * (textScalePercent() / 100));
  let updatingFocus: Element | null = null;
  const graph = createMemo(() => {
    // Capture before reactive row lookups can remove the focused option.
    const captured = (updatingFocus = untrack(() =>
      viewport()?.contains(document.activeElement) ? document.activeElement : null,
    ));
    // Only this update may recover a removed node, not a later intentional blur.
    queueMicrotask(() => {
      if (updatingFocus === captured) updatingFocus = null;
    });
    return commitGraph(props.commits);
  });
  const rowByHash = createMemo(() => new Map(graph().rows.map((row) => [row.commit.hash, row])));
  // Long histories keep only the visible rows mounted, like the file tree.
  const virtual = createVirtualizer<HTMLDivElement, HTMLButtonElement>({
    get count() {
      return graph().rows.length;
    },
    getScrollElement: () => viewport() ?? null,
    estimateSize: () => rowHeight(),
    overscan: 8,
    getItemKey: (index) => graph().rows[index].commit.hash,
    get rangeExtractor() {
      pinned();
      return (range: Parameters<typeof defaultRangeExtractor>[0]) => {
        const indexes = [...defaultRangeExtractor(range)];
        const include = (hash: string | null | undefined) => {
          if (!hash) return;
          const index = graph().rows.findIndex((row) => row.commit.hash === hash);
          if (index >= 0 && !indexes.includes(index)) indexes.push(index);
        };
        // Read pins at extraction time. A closure from before setPinned would
        // otherwise drop the focused option during the synchronous scroll.
        for (const hash of pinned()) include(hash);
        if (pinned().length > 1 && viewport()?.contains(document.activeElement))
          include(document.activeElement?.getAttribute('data-hash'));
        return indexes.sort((a, b) => a - b);
      };
    },
  });
  // The pane can reach its final size before the observer's first callback.
  createEffect(() => {
    if (!viewport()) return;
    const frame = requestAnimationFrame(() => virtual.measure());
    onCleanup(() => cancelAnimationFrame(frame));
  });
  resizeVirtualRows(rowHeight, viewport, virtual);
  createEffect(() => {
    if (graph().rows.length) queueMicrotask(() => virtual.measure());
  });
  const itemByHash = createMemo(
    () => new Map(virtual.getVirtualItems().map((item) => [String(item.key), item])),
  );
  const scrollToItem = (hash: string) => {
    const list = viewport();
    const active = document.activeElement;
    const inside = list?.contains(active) ? (active?.getAttribute('data-hash') ?? undefined) : undefined;
    // Typeahead replaces the pin itself. Retaining the previous option there
    // unmounts the match after Kobalte has already focused it.
    const typing = Date.now() < typingUntil;
    setPinned(!typing && inside && inside !== hash ? [inside, hash] : [hash]);
    const index = graph().rows.findIndex((row) => row.commit.hash === hash);
    if (index >= 0) virtual.scrollToIndex(index, { align: 'auto' });
  };
  // Kobalte 0.13 selects an option on Space before its parent handles typeahead.
  // Mirror only its 500 ms typing window, not its search or keyboard navigation.
  let typingUntil = 0;
  let searchSpace = false;
  const onItemKeyDown = (event: KeyboardEvent) => {
    const typing = Date.now() < typingUntil;
    searchSpace = event.key === ' ' && typing && !event.ctrlKey && !event.metaKey;
    if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && (event.key !== ' ' || typing))
      typingUntil = Date.now() + 500;
    queueMicrotask(() => (searchSpace = false));
    // Suppress the button's native second activation; Kobalte still handles the key.
    if (event.key === 'Enter' || event.key === ' ') event.preventDefault();
  };
  const openSelection = (keys: Set<string>) => {
    if (searchSpace) return;
    const hash = keys.values().next().value;
    const row = hash ? rowByHash().get(hash) : undefined;
    if (row) props.onOpen(row.commit);
  };
  return (
    <Show
      when={props.loaded || !props.error}
      fallback={
        <p class="resource-error" role="alert">
          {props.error?.message}
        </p>
      }
    >
      <Show when={initialLoading()}>
        <p class="resource-empty" role="status">
          正在读取提交历史…
        </p>
      </Show>
      <Show when={props.loaded}>
        <Show
          when={props.commits.length}
          fallback={
            <div class="resource-blank">
              <GitCommitHorizontal />
              <span>还没有提交</span>
            </div>
          }
        >
          <Listbox
            as={ScrollArea}
            class="resource-scroll commit-scroll"
            ref={attachViewport}
            aria-label="提交历史"
            options={[...props.commits]}
            optionValue="hash"
            optionTextValue="subject"
            value={props.active ? [props.active] : []}
            onChange={openSelection}
            selectOnFocus={false}
            disallowEmptySelection
            allowDuplicateSelectionEvents
            shouldSelectOnPressUp
            virtualized
            scrollToItem={scrollToItem}
          >
            {(collection) => {
              const context = useListboxContext();
              const hashes = createMemo(() => {
                const keys = virtual.getVirtualItems().map((item) => String(item.key));
                // Capture focus before <For> mounts/moves options; Kobalte's effect
                // can run before insertion and native DOM moves can blur an option.
                untrack(() => {
                  const element = viewport();
                  const manager = context.listState().selectionManager();
                  const active =
                    document.activeElement === document.body && updatingFocus && !updatingFocus.isConnected
                      ? updatingFocus
                      : document.activeElement;
                  if (!element || (!element.contains(active) && active !== updatingFocus)) return;
                  const hash = active?.getAttribute('data-hash');
                  if (!hash) return;
                  const key = manager.focusedKey();
                  const rows = graph().rows;
                  const next = rowByHash().has(hash)
                    ? hash
                    : rows[Math.min(Number(active?.getAttribute('aria-posinset')) - 1, rows.length - 1)]
                        ?.commit.hash;
                  queueMicrotask(() => {
                    const stillInside = () =>
                      document.activeElement === document.body || element.contains(document.activeElement);
                    if (
                      !next ||
                      (manager.focusedKey() !== key && (next === hash || manager.focusedKey() != null)) ||
                      !stillInside()
                    )
                      return;
                    if (next !== hash) {
                      manager.setFocusedKey(next);
                      scrollToItem(next);
                    }
                    // The destination may materialize only after Kobalte's focus effect.
                    queueMicrotask(() => {
                      if (manager.focusedKey() === next && stillInside())
                        element
                          .querySelector<HTMLButtonElement>(`[data-hash="${CSS.escape(next)}"]`)
                          ?.focus({ preventScroll: true });
                    });
                  });
                });
                return keys;
              });
              return (
                <>
                  <div class="commit-list" style={{ height: `${virtual.getTotalSize()}px` }}>
                    <For each={hashes()}>
                      {(hash) => (
                        <Show when={rowByHash().get(hash)}>
                          {(row) => (
                            <CommitRowView
                              item={collection().getItem(hash)!}
                              row={row()}
                              lanes={graph().lanes}
                              height={rowHeight()}
                              top={itemByHash().get(hash)?.start ?? 0}
                              onKeyDown={onItemKeyDown}
                            />
                          )}
                        </Show>
                      )}
                    </For>
                  </div>
                  <div class={styles.tail} ref={setTail} aria-hidden="true" />
                  <Show when={props.loading}>
                    <p class="resource-empty" role="status">
                      正在读取提交历史…
                    </p>
                  </Show>
                </>
              );
            }}
          </Listbox>
        </Show>
        <Show when={props.error}>
          <p class="resource-error" role="alert">
            {props.error?.message}
          </p>
          <Button class="text-button" onClick={props.onRetry}>
            重试读取历史
          </Button>
        </Show>
      </Show>
    </Show>
  );
}

function CommitRowView(props: {
  item: ListboxItemProps['item'];
  row: CommitRow;
  lanes: number;
  height: number;
  top: number;
  onKeyDown: (event: KeyboardEvent) => void;
}) {
  const commit = () => props.row.commit;
  const refs = () => commitRefs(commit());
  const date = () => formatLocalTime(new Date(commit().committed_at * 1000));
  return (
    <Listbox.Item
      as="button"
      type="button"
      item={props.item}
      class="commit-row"
      aria-label={`${commit().subject || '无提交说明'}，${commit().author}，${commit().hash.slice(0, 7)}`}
      title={`${commit().hash}\n${commit().author} · ${date()}${
        refs().length
          ? `\n${refs()
              .map((ref) => ref.label)
              .join(' · ')}`
          : ''
      }`}
      data-hash={commit().hash}
      style={{ top: `${props.top}px`, height: `${props.height}px` }}
      onKeyDown={props.onKeyDown}
    >
      <CommitGraph row={props.row} lanes={props.lanes} height={props.height} />
      <span class="commit-text">
        <span class="commit-subject">{commit().subject || '(无提交说明)'}</span>
        <span class="commit-meta">
          <code>{commit().hash.slice(0, 7)}</code>
          <span class="commit-author">{commit().author}</span>
          <Show when={refs().length}>
            <span class="commit-refs">
              <For each={refs().slice(0, 2)}>
                {(ref) => (
                  <span class="commit-ref" data-kind={ref.kind}>
                    {ref.label}
                  </span>
                )}
              </For>
              <Show when={refs().length > 2}>
                <span
                  class="commit-ref"
                  title={refs()
                    .map((ref) => ref.label)
                    .join('\n')}
                >
                  +{refs().length - 2}
                </span>
              </Show>
            </span>
          </Show>
          <span class="commit-time">{relativeTime(commit().committed_at)}</span>
        </span>
      </span>
    </Listbox.Item>
  );
}

function CommitGraph(props: { row: CommitRow; lanes: number; height: number }) {
  const width = () => graphWidth(props.lanes);
  const x = (lane: number) => laneX(lane, props.lanes);
  const middle = () => props.height / 2;
  return (
    <svg
      class="commit-graph"
      width={width()}
      height={props.height}
      viewBox={`0 0 ${width()} ${props.height}`}
      style={{ width: `${width()}px`, height: `${props.height}px` }}
      aria-hidden="true"
    >
      <For each={props.row.before.map((_, index) => index).filter((lane) => lane !== props.row.lane)}>
        {(lane) => (
          <Show when={props.row.before[lane]}>
            <line
              x1={x(lane)}
              y1="0"
              x2={x(lane)}
              y2={props.height}
              stroke={laneColor(lane)}
              stroke-width="1.5"
            />
          </Show>
        )}
      </For>
      <Show when={props.row.before[props.row.lane]}>
        <line
          x1={x(props.row.lane)}
          y1="0"
          x2={x(props.row.lane)}
          y2={middle()}
          stroke={laneColor(props.row.lane)}
          stroke-width="1.5"
        />
      </Show>
      <For each={props.row.parents}>
        {(target) => (
          <path
            d={`M ${x(props.row.lane)} ${middle()} C ${x(props.row.lane)} ${props.height}, ${x(target)} ${middle()}, ${x(target)} ${props.height}`}
            fill="none"
            stroke={laneColor(target)}
            stroke-width="1.5"
          />
        )}
      </For>
      <circle
        cx={x(props.row.lane)}
        cy={middle()}
        r="3.5"
        fill={laneColor(props.row.lane)}
        stroke="var(--canvas)"
        stroke-width="1"
      />
    </svg>
  );
}
