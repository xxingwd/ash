import {
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  onMount,
  untrack,
  type Accessor,
} from 'solid-js';
import { createVirtualizer, defaultRangeExtractor } from '@tanstack/solid-virtual';
import type { ItemCursor, ItemPosition } from '../protocol';
import type { PaneReading } from '../pane-state';
import {
  assignScroll,
  bindTailPause,
  nearScrollTail,
  placedScroll,
  preserveSelection,
  scrollEnd,
  tailFollowBlocked,
} from '../reading';
import { itemElements, placeItems, type ItemNodes } from './item-placement';
import styles from './process-viewport.module.css';

const tailTolerance = 1;

/** Owns one process viewport's placement, pagination and reading continuity. */
export function createProcessViewport(options: {
  groupId: Accessor<string>;
  ids: Accessor<readonly string[]>;
  nodes: Accessor<ItemNodes>;
  active: Accessor<boolean>;
  staging: Accessor<boolean>;
  open: Accessor<boolean>;
  reading: Accessor<PaneReading>;
  loading: Accessor<boolean>;
  error: Accessor<string>;
  before: Accessor<ItemCursor | null | undefined>;
  after: Accessor<ItemCursor | null | undefined>;
  load: (position: ItemPosition) => unknown;
  demand: (ids: readonly string[]) => void;
}) {
  const { loading, error, before, after, load } = options;
  let viewport!: HTMLDivElement;
  let host!: HTMLDivElement;
  let following = true;
  let dragging = false;
  let frame = 0;
  let restoreFrame = 0;
  const [rowHeight, setRowHeight] = createSignal(24);
  const [rowGap, setRowGap] = createSignal(0);
  const schedule = () => {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      if (
        !options.active() ||
        !options.open() ||
        !viewport.clientHeight ||
        restoreFrame ||
        tailFollowBlocked(dragging)
      )
        return;
      // A cold historical group may have received its tail after it was opened.
      // Place it before checking either paging edge.
      if (following) assignScroll(viewport, viewport.scrollHeight);
      if (loading() || error()) return;
      const end = scrollEnd(viewport);
      const edge = 3 * (rowHeight() + rowGap());
      const next = after();
      const previous = before();
      if (next && end - viewport.scrollTop <= edge) void load({ kind: 'after', cursor: next });
      else if (previous && (end <= 1 || (!following && viewport.scrollTop <= edge)))
        void load({ kind: 'before', cursor: previous });
    });
  };
  const savedPosition = () => options.reading().processes.get(options.groupId());
  const [protectedIds, setProtectedIds] = createSignal<Set<string>>(new Set());
  const renderedIds = () =>
    (options.active() && options.open()) || protectedIds().size ? options.ids() : [];
  const virtual = createVirtualizer<HTMLDivElement, HTMLDivElement>({
    get count() {
      return renderedIds().length;
    },
    getScrollElement: () => viewport,
    getItemKey: (index) => renderedIds()[index],
    estimateSize: rowHeight,
    get gap() {
      return rowGap();
    },
    overscan: 8,
    rangeExtractor: (range) => {
      const indexes = new Set(defaultRangeExtractor(range));
      const saved = savedPosition();
      if (saved?.anchor && !saved.following) {
        const index = renderedIds().indexOf(saved.anchor.itemId);
        if (index >= 0) indexes.add(index);
      }
      for (const id of protectedIds()) {
        const index = renderedIds().indexOf(id);
        if (index >= 0) indexes.add(index);
      }
      return [...indexes].sort((a, b) => a - b);
    },
  });
  const visibleRows = () => virtual.getVirtualItems();
  createEffect(() => {
    const ids = visibleRows().map((row) => row.key as string);
    untrack(() => options.demand(ids));
  });
  onCleanup(() => options.demand([]));
  const slots = new Map<string, HTMLDivElement>();
  const remember = () => {
    if (!options.open() || !viewport.clientHeight) return;
    const top = viewport.getBoundingClientRect().top;
    const node = [...host.querySelectorAll<HTMLElement>('[data-item]')].find(
      (entry) => entry.getBoundingClientRect().bottom > top,
    );
    options.reading().processes.set(options.groupId(), {
      top: viewport.scrollTop,
      following,
      anchor: node?.dataset.item
        ? { itemId: node.dataset.item, offset: node.getBoundingClientRect().top - top }
        : undefined,
    });
  };
  const restore = () => {
    const saved = savedPosition();
    const anchor = saved?.anchor;
    if (!saved || saved.following || !anchor || !renderedIds().includes(anchor.itemId)) {
      following = true;
      assignScroll(viewport, viewport.scrollHeight);
      return;
    }
    following = false;
    const slot = slots.get(anchor.itemId);
    assignScroll(
      viewport,
      slot
        ? viewport.scrollTop +
            slot.getBoundingClientRect().top -
            viewport.getBoundingClientRect().top -
            anchor.offset
        : saved.top,
    );
  };
  const remeasure = () => {
    if (!viewport.clientHeight) return;
    setRowHeight(Number.parseFloat(getComputedStyle(viewport).lineHeight) || 24);
    setRowGap(Number.parseFloat(getComputedStyle(viewport).rowGap) || 0);
  };
  const scheduleRestore = () => {
    cancelAnimationFrame(restoreFrame);
    restoreFrame = requestAnimationFrame(() => {
      restoreFrame = 0;
      if (!options.open()) return;
      remeasure();
      restore();
      schedule();
    });
  };
  // Directory and Turn updates can re-evaluate open without reopening the group.
  const open = createMemo(options.open);
  createEffect(() => {
    if (open()) scheduleRestore();
  });
  createEffect(
    on(
      () => renderedIds()[0],
      (first, previous) => {
        // A prepend can temporarily move the old anchor out of the virtual window.
        if (
          !following &&
          first &&
          previous &&
          first !== previous &&
          open() &&
          renderedIds().includes(previous)
        )
          scheduleRestore();
      },
    ),
  );
  createEffect(() => {
    if (options.active() && options.open() && !loading() && !error()) {
      before();
      after();
      schedule();
    }
  });
  onMount(() => {
    const release = bindTailPause(viewport, () => {
      following = false;
    });
    const protect = () => {
      const ids = new Set<string>();
      const active = document.activeElement?.closest<HTMLElement>('[data-item]');
      if (active && host.contains(active) && active.dataset.item) ids.add(active.dataset.item);
      const selection = window.getSelection();
      if (selection?.rangeCount && !selection.isCollapsed) {
        const range = selection.getRangeAt(0);
        for (const node of host.querySelectorAll<HTMLElement>('[data-item]'))
          if (node.dataset.item && range.intersectsNode(node)) ids.add(node.dataset.item);
      }
      setProtectedIds(ids);
    };
    document.addEventListener('selectionchange', protect);
    host.addEventListener('focusin', protect);
    host.addEventListener('focusout', protect);
    onCleanup(() => {
      release();
      document.removeEventListener('selectionchange', protect);
      host.removeEventListener('focusin', protect);
      host.removeEventListener('focusout', protect);
    });
  });
  onCleanup(() => {
    cancelAnimationFrame(frame);
    cancelAnimationFrame(restoreFrame);
  });
  createEffect(() => {
    if (!options.active() && !protectedIds().size) return;
    const nodes = options.nodes();
    const top = viewport.getBoundingClientRect().top;
    const anchor = following
      ? undefined
      : [...host.querySelectorAll<HTMLElement>('[data-item]')].find(
          (node) => node.getBoundingClientRect().bottom > top,
        );
    const offset = anchor?.getBoundingClientRect().top;
    host.style.height = `${virtual.getTotalSize()}px`;
    const visible = visibleRows().map(({ key, index, start }) => {
      const id = key as string;
      let slot = slots.get(id);
      if (!slot) {
        slot = document.createElement('div');
        slot.className = styles.virtualItem;
        slots.set(id, slot);
      }
      slot.dataset.index = String(index);
      slot.style.transform = `translateY(${start}px)`;
      return { id, slot };
    });
    const staging = options.staging();
    preserveSelection(host.closest('.conversation-entry') ?? host, () => {
      placeItems(
        host,
        visible.map(({ slot }) => slot),
        staging,
      );
      for (const { id, slot } of visible) placeItems(slot, itemElements(nodes.get(id)), staging);
    });
    for (const { slot } of visible) virtual.measureElement(slot);
    if (!staging) for (const [id, slot] of slots) if (slot.parentNode !== host) slots.delete(id);
    if (anchor?.isConnected && offset !== undefined)
      assignScroll(viewport, viewport.scrollTop + anchor.getBoundingClientRect().top - offset);
    schedule();
  });
  return {
    viewportRef: (node: HTMLDivElement) => {
      viewport = node;
    },
    hostRef: (node: HTMLDivElement) => {
      host = node;
      host.className = styles.virtualList;
    },
    protected: () => protectedIds().size > 0,
    pause: () => {
      following = false;
    },
    resize: () => {
      remeasure();
      schedule();
    },
    onDragChange: (value: boolean) => {
      dragging = value;
      if (value) following = false;
      else {
        following = nearScrollTail(viewport, tailTolerance);
        remember();
        schedule();
      }
    },
    onScroll: () => {
      // Reopening can dispatch the scroll caused by clamping a collapsed list.
      if (!options.open() || restoreFrame) return;
      const end = scrollEnd(viewport);
      if (!placedScroll(viewport) && end > 1) {
        following = !dragging && nearScrollTail(viewport, tailTolerance);
        remember();
      }
      schedule();
    },
  };
}
