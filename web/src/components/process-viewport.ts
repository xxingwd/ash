import { createEffect, createMemo, createSignal, onCleanup, untrack, type Accessor } from 'solid-js';
import {
  createVirtualizer,
  defaultRangeExtractor,
  observeElementOffset,
  type Range,
} from '@tanstack/solid-virtual';
import type { ItemCursor, ItemPosition } from '../protocol';
import { preserveSelection } from '../reading';
import { itemElements, placeItems, type ItemNodes } from './item-placement';
import styles from './process-viewport.module.css';

const overscan = 8;
// A shared scrollport may expose edges of multiple short groups at once.
const paging = new WeakMap<HTMLDivElement, HTMLDivElement>();

/** Places a group's virtual rows and pages its edges without writing the Turn's scroll position. */
export function createProcessViewport(options: {
  viewport: Accessor<HTMLDivElement | undefined>;
  attached?: Accessor<boolean>;
  ids: Accessor<readonly string[]>;
  nodes: Accessor<ItemNodes>;
  active: Accessor<boolean>;
  staging: Accessor<boolean>;
  open: Accessor<boolean>;
  present: Accessor<boolean>;
  anchor?: Accessor<string | undefined>;
  onLayout?: () => void;
  loading: Accessor<boolean>;
  error: Accessor<string>;
  before: Accessor<ItemCursor | null | undefined>;
  after: Accessor<ItemCursor | null | undefined>;
  load: (position: ItemPosition) => unknown;
  demand: (ids: readonly string[]) => void;
}) {
  const [host, setHost] = createSignal<HTMLDivElement>();
  const [rowHeight, setRowHeight] = createSignal(24);
  const [rowGap, setRowGap] = createSignal(0);
  const [scrollMargin, setScrollMargin] = createSignal(0);
  const [near, setNear] = createSignal(true);
  const [protectedIds, setProtectedIds] = createSignal<Set<string>>(new Set(), {
    equals: (a, b) => a.size === b.size && [...a].every((id) => b.has(id)),
  });
  const renderedIds = createMemo(() => (options.present() || protectedIds().size ? options.ids() : []));
  const attached = () => options.attached?.() !== false;
  const viewport = createMemo(() => (attached() && renderedIds().length ? options.viewport() : undefined));
  let frame = 0;
  let pageViewport: HTMLDivElement | undefined;
  let attempted: Partial<Record<'before' | 'after', string>> = {};
  const releasePage = () => {
    if (pageViewport && paging.get(pageViewport) === host()) paging.delete(pageViewport);
    pageViewport = undefined;
  };
  const schedule = () => {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      const port = viewport();
      const list = host();
      if (!port?.clientHeight || !list?.getClientRects().length) return;
      const top = port.getBoundingClientRect().top + port.clientTop;
      const bottom = top + port.clientHeight;
      const group = list.getBoundingClientRect();
      const row = rowHeight() + rowGap();
      setScrollMargin(group.top - top + port.scrollTop);
      setNear(group.bottom >= top - overscan * row && group.top <= bottom + overscan * row);
      if (!options.active() || !options.open() || options.loading() || options.error() || paging.has(port))
        return;
      const edge = 3 * row;
      const inReach = (position: number) => position >= top - edge && position <= bottom + edge;
      const readEdge = (kind: 'before' | 'after', cursor: ItemCursor | null | undefined) => {
        if (!cursor) return false;
        const key = `${cursor.turn_id}/${cursor.position}/${cursor.item_id}`;
        if (attempted[kind] === key) return false;
        void options.load({ kind, cursor });
        if (!options.loading()) return false;
        attempted[kind] = key;
        paging.set(port, list);
        pageViewport = port;
        return true;
      };
      if (inReach(group.bottom) && readEdge('after', options.after())) return;
      if (inReach(group.top)) readEdge('before', options.before());
    });
  };
  const virtual = createVirtualizer<HTMLDivElement, HTMLDivElement>({
    get count() {
      return renderedIds().length;
    },
    getScrollElement: () => viewport() ?? null,
    // TanStack initializes and compensates the port by default. Only the Turn may write to it.
    scrollToFn: () => {},
    observeElementOffset: (instance, update) => {
      if (instance.scrollElement) update(instance.scrollElement.scrollTop, false);
      return observeElementOffset(instance, (offset, scrolling) => {
        update(offset, scrolling);
        schedule();
      });
    },
    get getItemKey() {
      const ids = renderedIds();
      return (index: number) => ids[index];
    },
    estimateSize: rowHeight,
    // Keep the same subpixel row geometry as the CSS cap; rounding every row drifts at the tail.
    measureElement: (slot, entry) =>
      entry?.borderBoxSize[0]?.blockSize ?? slot.getBoundingClientRect().height,
    get gap() {
      return rowGap();
    },
    get scrollMargin() {
      return scrollMargin();
    },
    overscan,
    get rangeExtractor() {
      const keep = new Set(protectedIds());
      const anchor = options.anchor?.();
      if (anchor) keep.add(anchor);
      const ids = renderedIds();
      const retained = [...keep].map((id) => ids.indexOf(id)).filter((index) => index >= 0);
      const show = near();
      return (range: Range) => {
        const indexes = new Set(show ? defaultRangeExtractor(range) : []);
        for (const index of retained) indexes.add(index);
        return [...indexes].sort((a, b) => a - b);
      };
    },
  });
  virtual.shouldAdjustScrollPositionOnItemSizeChange = () => false;
  const visibleIds = createMemo(() => virtual.getVirtualItems().map((row) => row.key as string), [], {
    equals: (a, b) => a.length === b.length && a.every((id, index) => id === b[index]),
  });
  createEffect(() => {
    if (!attached()) return;
    const ids = visibleIds();
    untrack(() => options.demand(ids));
  });
  onCleanup(() => options.demand([]));

  createEffect(() => {
    const port = viewport();
    const list = host();
    if (!port || !list) return;
    const remeasure = () => {
      const style = getComputedStyle(list);
      setRowHeight(Number.parseFloat(style.lineHeight) || 24);
      setRowGap(Number.parseFloat(style.rowGap) || 0);
      schedule();
    };
    const resize = new ResizeObserver(remeasure);
    const mutations = new MutationObserver(schedule);
    // A preceding row can move this host while the capped scrollport retains its size.
    for (let node: HTMLElement | null = list; node; node = node.parentElement) {
      resize.observe(node);
      if (node !== list) mutations.observe(node, { childList: true });
      if (node === port) break;
    }
    remeasure();
    onCleanup(() => {
      resize.disconnect();
      mutations.disconnect();
    });
  });
  createEffect(() => {
    if (!options.loading()) releasePage();
    if (!attached() || !options.active() || !options.open()) {
      attempted = {};
      return;
    }
    if (!options.loading() && !options.error()) {
      options.before();
      options.after();
      schedule();
    }
  });
  createEffect(() => {
    const list = host();
    if (!list) return;
    const protect = () => {
      if (!attached()) return;
      const ids = new Set<string>();
      const active = document.activeElement?.closest<HTMLElement>('[data-item]');
      if (active && list.contains(active) && active.dataset.item) ids.add(active.dataset.item);
      const selection = window.getSelection();
      if (selection?.rangeCount && !selection.isCollapsed) {
        const range = selection.getRangeAt(0);
        for (const node of list.querySelectorAll<HTMLElement>('[data-item]'))
          if (node.dataset.item && range.intersectsNode(node)) ids.add(node.dataset.item);
      }
      setProtectedIds(ids);
    };
    document.addEventListener('selectionchange', protect);
    list.addEventListener('focusin', protect);
    list.addEventListener('focusout', protect);
    onCleanup(() => {
      document.removeEventListener('selectionchange', protect);
      list.removeEventListener('focusin', protect);
      list.removeEventListener('focusout', protect);
    });
  });
  onCleanup(() => {
    releasePage();
    cancelAnimationFrame(frame);
  });

  const slots = new Map<string, HTMLDivElement>();
  createEffect(() => {
    const list = host();
    if (!list || !attached() || (!options.active() && !options.present() && !protectedIds().size)) return;
    const nodes = options.nodes();
    const height = `${virtual.getTotalSize()}px`;
    if (list.style.height !== height) list.style.height = height;
    const margin = scrollMargin();
    const visible = virtual.getVirtualItems().map(({ key, index, start }) => {
      const id = key as string;
      let slot = slots.get(id);
      if (!slot) {
        slot = document.createElement('div');
        slot.className = styles.virtualItem;
        slots.set(id, slot);
      }
      const indexAttribute = String(index);
      const transform = `translateY(${start - margin}px)`;
      if (slot.dataset.index !== indexAttribute) slot.dataset.index = indexAttribute;
      if (slot.style.transform !== transform) slot.style.transform = transform;
      return { id, slot };
    });
    const staging = options.staging();
    preserveSelection(list.closest('.conversation-entry') ?? list, () => {
      placeItems(
        list,
        visible.map(({ slot }) => slot),
        staging,
      );
      for (const { id, slot } of visible) placeItems(slot, itemElements(nodes.get(id)), staging);
    });
    for (const { slot } of visible) virtual.measureElement(slot);
    if (!staging) for (const [id, slot] of slots) if (slot.parentNode !== list) slots.delete(id);
    untrack(() => options.onLayout?.());
    schedule();
  });
  return {
    hostRef: (node: HTMLDivElement) => {
      node.className = styles.virtualList;
      setHost(node);
    },
    protected: () => protectedIds().size > 0,
  };
}
