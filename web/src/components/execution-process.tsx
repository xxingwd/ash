import {
  createEffect,
  createMemo,
  createSignal,
  For,
  on,
  onCleanup,
  onMount,
  type Accessor,
  type JSX,
} from 'solid-js';
import { createVirtualizer, defaultRangeExtractor, type Range } from '@tanstack/solid-virtual';
import {
  assignScroll,
  bindTailPause,
  isPlacedScroll,
  atScrollTail,
  scrollEnd,
  tailFollowBlocked,
} from '../reading';
import { processLabels, type ProcessGroup } from '../process-groups';
import type { TranscriptRow } from '../session-state';
import { displayToolName, toolDescription } from '../tool-display';
import { ProcessDisclosure } from './process-disclosure';
import { ScrollArea } from './scroll-area';
import { ToolRow } from './tool-row';
import styles from './execution-process.module.css';

export function ExecutionProcess(props: {
  group: Accessor<ProcessGroup>;
  directory?: string;
  renderItem: (row: TranscriptRow, expanded: Set<string>) => JSX.Element;
  onNearStart: () => void;
}) {
  const running = createMemo(() => props.group().running);
  const [disclosure, setDisclosure] = createSignal<'open' | 'pending' | 'closed'>(
    running() ? 'open' : 'closed',
  );
  const open = createMemo(() => disclosure() !== 'closed');
  const [viewport, setViewport] = createSignal<HTMLDivElement>();
  const [measuredViewport, setMeasuredViewport] = createSignal<HTMLDivElement>();
  const [protectedIds, setProtectedIds] = createSignal<ReadonlySet<string>>(new Set());
  const [interacting, setInteracting] = createSignal(false);
  const expanded = new Set<string>();
  let following = running();
  let dragging = false;
  let frame = 0;
  let refreshProtection: (() => void) | undefined;
  let position: { id: string; offset: number } | undefined;
  let firstAtPlacement: string | undefined;
  const members = () => props.group().members;

  const virtual = createVirtualizer<HTMLDivElement, HTMLDivElement>({
    get count() {
      return members().length;
    },
    getScrollElement: () => (open() ? (measuredViewport() ?? null) : null),
    get getItemKey() {
      const rows = members();
      return (index: number) => rows[index].id;
    },
    estimateSize: () => 32,
    measureElement: (element, entry) =>
      entry?.borderBoxSize[0]?.blockSize ?? element.getBoundingClientRect().height,
    overscan: 8,
    get rangeExtractor() {
      const ids = protectedIds();
      if (!ids.size) return defaultRangeExtractor;
      const rows = members();
      return (range: Range) => {
        const visible = new Set(defaultRangeExtractor(range));
        for (const id of ids) {
          const index = rows.findIndex((row) => row.id === id);
          if (index >= 0) visible.add(index);
        }
        return [...visible].sort((a, b) => a - b);
      };
    },
    onChange: () => schedule(),
  });
  virtual.shouldAdjustScrollPositionOnItemSizeChange = (item, _delta, instance) =>
    !following && !tailFollowBlocked(dragging) && item.end <= (instance.scrollOffset ?? 0);

  function record(port: HTMLDivElement) {
    const first = virtual.getVirtualItemForOffset(port.scrollTop);
    if (first) position = { id: String(first.key), offset: port.scrollTop - first.start };
  }
  function schedule() {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      const port = viewport();
      if (!open() || !port?.isConnected || !port.clientHeight) return;
      setMeasuredViewport(port);
      if (tailFollowBlocked(dragging)) return;
      if (following) assignScroll(port, scrollEnd(port));
      else if (firstAtPlacement === undefined && !running()) assignScroll(port, 0);
      else if (firstAtPlacement !== members()[0]?.id && position) {
        const { id } = position;
        const index = members().findIndex((row) => row.id === id);
        if (index >= 0) {
          const offset = virtual.getOffsetForIndex(index, 'start');
          if (offset) assignScroll(port, offset[0] + position.offset);
        }
      }
      firstAtPlacement = members()[0]?.id;
      record(port);
      if (!following && port.scrollTop <= Math.min(96, port.clientHeight / 2)) props.onNearStart();
    });
  }
  onCleanup(() => cancelAnimationFrame(frame));
  createEffect(() => {
    const port = viewport();
    if (!port || !open()) return;
    const unbind = bindTailPause(port, () => {
      following = false;
    });
    const protect = () => {
      const active = document.activeElement;
      const keep = new Set<string>();
      const focusedRow = active?.closest<HTMLElement>('[data-item]');
      if (focusedRow?.dataset.item && port.contains(focusedRow)) keep.add(focusedRow.dataset.item);
      const selection = window.getSelection();
      const selected = !!(
        selection?.rangeCount &&
        !selection.isCollapsed &&
        selection.getRangeAt(0).intersectsNode(port)
      );
      if (selected) {
        const range = selection.getRangeAt(0);
        for (const node of port.querySelectorAll<HTMLElement>('[data-item]'))
          if (node.dataset.item && range.intersectsNode(node)) keep.add(node.dataset.item);
      }
      setProtectedIds(keep);
      setInteracting(selected || (!!active && port.contains(active)) || dragging);
      schedule();
    };
    refreshProtection = protect;
    document.addEventListener('selectionchange', protect);
    port.addEventListener('focusin', protect);
    const afterFocus = () =>
      queueMicrotask(() => {
        if (viewport() === port && open()) protect();
      });
    port.addEventListener('focusout', afterFocus);
    protect();
    onCleanup(() => {
      refreshProtection = undefined;
      unbind();
      document.removeEventListener('selectionchange', protect);
      port.removeEventListener('focusin', protect);
      port.removeEventListener('focusout', afterFocus);
    });
  });
  createEffect(
    on(
      running,
      (active) => {
        following = active;
        setDisclosure(active ? 'open' : interacting() ? 'pending' : 'closed');
      },
      { defer: true },
    ),
  );
  createEffect(() => {
    if (disclosure() === 'pending' && !interacting()) setDisclosure('closed');
  });
  createEffect(() => {
    if (open()) {
      members();
      schedule();
    } else {
      setMeasuredViewport(undefined);
      firstAtPlacement = undefined;
    }
  });

  const label = () => {
    if (!props.group().sealed) {
      for (let index = members().length - 1; index >= 0; index--) {
        const { item } = members()[index].value();
        if (item.kind === 'tool')
          return (
            <ToolRow
              name={displayToolName(item.name)}
              description={toolDescription(item, props.directory)}
              active={item.phase === 'running' || item.phase === 'preparing'}
            />
          );
      }
      return '执行过程';
    }
    return processLabels(props.group()).join(' · ');
  };
  const visible = createMemo(
    () => new Map(virtual.getVirtualItems().map((item) => [String(item.key), item])),
  );
  return (
    <div
      class="conversation-message"
      data-reading-item={props.group().key}
      data-process-group={props.group().key}
    >
      <ProcessDisclosure
        open={open()}
        onOpenChange={(value) => {
          setInteracting(false);
          setDisclosure(value ? 'open' : 'closed');
        }}
        label={label()}
        chevron
      >
        <ScrollArea
          class={`process-window ${styles.viewport}`}
          ref={setViewport}
          aria-label="执行过程"
          tabIndex={0}
          onSizeChange={schedule}
          onWheel={(event) => {
            if (!event.ctrlKey && event.deltaY < 0) following = false;
          }}
          onScrollDragChange={(active) => {
            dragging = active;
            if (active) {
              setInteracting(true);
              following = false;
            }
            if (!active) {
              const port = viewport();
              following = running() && !!port && atScrollTail(port);
              refreshProtection?.();
              schedule();
            }
          }}
          onScroll={(event) => {
            const port = event.currentTarget;
            if (event.target !== port || isPlacedScroll(port)) return;
            following = running() && !dragging && atScrollTail(port);
            record(port);
          }}
        >
          <div class={styles.list} style={{ height: `${virtual.getTotalSize()}px` }}>
            <For each={[...visible().keys()]}>
              {(id) => {
                const row = members()[visible().get(id)!.index];
                return (
                  <div
                    ref={(element) => onMount(() => virtual.measureElement(element))}
                    data-index={visible().get(id)?.index}
                    class={styles.item}
                    style={{ transform: `translateY(${visible().get(id)?.start ?? 0}px)` }}
                  >
                    {props.renderItem(row, expanded)}
                  </div>
                );
              }}
            </For>
          </div>
        </ScrollArea>
      </ProcessDisclosure>
    </div>
  );
}
