import { SessionDetails } from './session-details';
import type {
  Branch,
  ItemOverview,
  ItemPage,
  QueuePage,
  HistoryPage,
  HistoryWindow,
  ItemRange,
  TimelinePage,
  TimelineRange,
  TurnView,
} from './protocol';
import {
  isAssistantText,
  itemCursor,
  timelineStart,
  timelineEnd,
  timelineId,
  type DirectoryRow,
} from './timeline';

type QueueRange = {
  branchId: string;
  after: string | null;
  next: string | null;
  ids: string[];
};

function sameStreamingPlacement(previous: ItemOverview, next: ItemOverview): boolean {
  if (
    previous.turn_id !== next.turn_id ||
    previous.position !== next.position ||
    previous.durability !== next.durability
  )
    return false;
  const a = previous.body,
    b = next.body;
  if (a.kind === 'reasoning' && b.kind === 'reasoning') return a.finished === b.finished;
  return (
    a.kind === 'message' &&
    b.kind === 'message' &&
    a.source.kind === 'assistant' &&
    b.source.kind === 'assistant' &&
    isAssistantText(previous) === isAssistantText(next)
  );
}

/** Content is owned by one session. Process windows additionally track the observing session. */
export class SessionContent {
  readonly details = new SessionDetails();
  readonly branches = new Map<string, Branch>();
  readonly turns = new Map<string, TurnView>();
  readonly items = new Map<string, ItemOverview>();
  readonly ranges = new Map<
    string,
    {
      sessionId: string;
      range: HistoryWindow;
      ids: Set<string>;
      offline?: true;
    }
  >();
  readonly timelineRanges = new Map<
    string,
    { sessionId: string; branchId: string; range: TimelineRange; rows: DirectoryRow[]; cached?: true }
  >();
  readonly timelineVersions = new Map<string, number>();
  readonly itemRanges = new Map<
    string,
    { sessionId: string; branchId: string | undefined; range: ItemRange; ids: Set<string>; cached?: true }
  >();
  readonly queuePages = new Map<string, QueueRange>();
  private historyAnchor: string | undefined;
  branchScope: object = {};
  sessionScope: object | undefined;
  private readonly itemIds = new Map<string, Set<string>>();
  private readonly readers = new Map<symbol, Set<string>>();
  private sizes = new WeakMap<object, number>();
  private itemClock = 0;
  private readonly itemVersions = new Map<string, number>();
  processStamp() {
    return this.itemClock;
  }
  constructor(
    readonly id: string,
    private readonly selectedBranch: () => string | undefined,
    private readonly trimmed: (id: string) => void,
    private readonly ownerBranch: (id: string) => string | undefined,
  ) {}

  reader() {
    const token = Symbol();
    return {
      use: (ids: readonly string[]) => this.readers.set(token, new Set(ids)),
      release: () => {
        this.readers.delete(token);
        this.trim();
      },
    };
  }
  private putTurn(turn: TurnView) {
    if (this.turns.get(turn.id)?.state.kind === 'finished' && turn.state.kind === 'running') return;
    this.turns.set(turn.id, turn);
  }
  private putItem(item: ItemOverview) {
    // A promoted input keeps its ItemId but moves to the execution's Turn.
    const previous = this.items.get(item.id);
    if (previous?.durability === 'confirmed' && item.durability === 'temporary') return;
    if (previous && previous.turn_id !== item.turn_id) this.unindexItem(previous);
    // An overlapping page can carry a less truncated preview even for a confirmed item.
    this.items.set(item.id, item);
    let ids = this.itemIds.get(item.turn_id);
    if (!ids) this.itemIds.set(item.turn_id, (ids = new Set()));
    ids.add(item.id);
  }
  private removeItem(id: string) {
    const item = this.items.get(id);
    this.items.delete(id);
    this.itemVersions.delete(id);
    if (item) this.unindexItem(item);
  }
  private unindexItem(item: ItemOverview) {
    const ids = this.itemIds.get(item.turn_id);
    ids?.delete(item.id);
    if (!ids?.size) this.itemIds.delete(item.turn_id);
  }
  installTimeline(branchId: string, page: TimelinePage, stamp: number) {
    const { range, rows } = page;
    const start = range.before ? range.start : -Infinity;
    const end = range.after ? range.end : Infinity;
    for (const [id, entry] of this.timelineRanges) {
      if (entry.sessionId !== this.id || entry.branchId !== branchId || entry.range.turn_id !== range.turn_id)
        continue;
      if (!rows.length && range.after && entry.range.before?.item_id === range.after.item_id)
        entry.range = { ...entry.range, before: null };
      if (!rows.length && range.before && entry.range.after?.item_id === range.before.item_id)
        entry.range = { ...entry.range, after: null };
      entry.rows = entry.rows.filter(
        (row) => timelineEnd(row).position < start || timelineStart(row).position >= end,
      );
      if (!entry.rows.length) {
        this.timelineRanges.delete(id);
      }
    }
    if (!rows.length && (range.before || range.after)) {
      return;
    }
    const directory = rows.map((row): DirectoryRow => {
      if (row.kind === 'group') return row;
      if ((this.itemVersions.get(row.item.id) ?? 0) <= stamp) this.putItem(row.item);
      return { kind: 'item', cursor: itemCursor(row.item) };
    });
    const key = JSON.stringify([branchId, range.turn_id, range.start, range.end]);
    this.timelineRanges.set(key, { sessionId: this.id, branchId, range, rows: directory });
  }
  timelinePages(turnId: string) {
    return [...this.timelineRanges.values()]
      .filter(
        (entry) =>
          entry.branchId === this.ownerBranch(entry.range.session_id) && entry.range.turn_id === turnId,
      )
      .sort((a, b) => a.range.start - b.range.start);
  }
  timelineRows(turnId: string): DirectoryRow[] {
    const rows = new Map<string, DirectoryRow>();
    for (const entry of this.timelinePages(turnId)) {
      for (const row of entry.rows) {
        if (row.kind === 'item') {
          const item = this.items.get(row.cursor.item_id);
          if (item?.turn_id !== turnId || item.position !== row.cursor.position) continue;
        }
        rows.set(timelineId(row), row);
      }
    }
    return [...rows.values()].sort((a, b) => timelineStart(a).position - timelineStart(b).position);
  }
  observe() {
    this.dropForeignOfflineHistory();
    this.sessionScope = {};
    this.queuePages.clear();
  }
  branchChanged() {
    this.historyAnchor = undefined;
    this.branchScope = {};
    if (this.sessionScope) this.sessionScope = {};
    this.dropForeignOfflineHistory();
  }
  reset() {
    this.historyAnchor = undefined;
    this.details.clear();
    this.branches.clear();
    this.turns.clear();
    this.items.clear();
    this.itemVersions.clear();
    this.itemClock = 0;
    this.itemIds.clear();
    this.ranges.clear();
    this.timelineRanges.clear();
    this.timelineVersions.clear();
    this.itemRanges.clear();
    this.queuePages.clear();
    this.sessionScope = undefined;
    this.branchScope = {};
    this.sizes = new WeakMap();
  }

  debugItems(page: ItemPage) {
    for (const item of page.items)
      if (item.durability === 'confirmed' && this.items.get(item.id)?.durability !== 'confirmed')
        this.putItem(item);
  }
  installHistory(page: HistoryPage, refresh = false) {
    for (const turn of page.turns) {
      const previous = this.turns.get(turn.id);
      if (refresh || !previous || previous.state.kind === 'pending') this.putTurn(turn);
    }
    for (const item of page.items) if (refresh || !this.items.has(item.id)) this.putItem(item);
    const key = JSON.stringify([
      page.range.branch_id,
      page.range.turn_ids,
      page.range.before,
      page.range.after,
    ]);
    this.ranges.set(key, {
      sessionId: this.id,
      range: page.range,
      ids: new Set(page.items.map((item) => item.id)),
    });
  }
  hasHistoryTurn(turnId: string) {
    return this.historyRanges().some((entry) => !entry.offline && entry.range.turn_ids.includes(turnId));
  }
  /** Merge the one Turn's state and visibility, without rewriting any loaded Item preview. */
  installHistoryTurn(page: HistoryPage) {
    const [turn] = page.turns;
    if (this.selectedBranch() !== page.range.branch_id) return;
    if (this.turns.get(turn.id)?.state.kind === 'finished' && turn.state.kind === 'running') return;
    this.putTurn(turn);
    for (const entry of this.historyRanges()) {
      const { range } = entry;
      const index = range.turn_ids.indexOf(turn.id);
      if (entry.offline || index === -1) continue;
      const visible_ends = range.visible_ends.slice();
      visible_ends[index] = page.range.visible_ends[0];
      const copy_items = { ...range.copy_items };
      const copy = page.range.copy_items?.[turn.id];
      if (copy) copy_items[turn.id] = copy;
      else delete copy_items[turn.id];
      entry.range = { ...range, visible_ends, copy_items };
    }
  }
  installGroup(branchId: string, page: ItemPage, stamp: number) {
    const { range, items } = page;
    for (const item of items) if ((this.itemVersions.get(item.id) ?? 0) <= stamp) this.putItem(item);
    const key = JSON.stringify([branchId, range.turn_id, range.start, range.end]);
    this.itemRanges.set(key, {
      sessionId: this.id,
      branchId,
      range,
      ids: new Set(items.map((item) => item.id)),
    });
  }
  wantsItemOverviews(turnId: string, ids: readonly string[]) {
    return (
      this.hasHistoryTurn(turnId) || ids.some((id) => this.items.has(id)) || this.hasItemReader(turnId, ids)
    );
  }
  private hasItemReader(turnId: string, ids: readonly string[]) {
    return [...this.readers.values()].some(
      (reader) => reader.has(turnId) || ids.some((id) => reader.has(id)),
    );
  }
  installItemOverviews(items: readonly ItemOverview[], missing: readonly string[] = []) {
    let changed: 'body' | 'structure' | undefined;
    for (const id of missing) if (this.removeTemporaryItem(id)) changed = 'structure';
    for (const item of items) {
      const previous = this.items.get(item.id);
      const histories = this.historyRanges().filter(
        ({ range, offline }) => !offline && range.turn_ids.includes(item.turn_id),
      );
      if (
        (!previous && !histories.length && !this.hasItemReader(item.turn_id, [item.id])) ||
        (previous?.durability === 'confirmed' && item.durability === 'temporary')
      )
        continue;
      this.itemVersions.set(item.id, ++this.itemClock);
      this.putItem(item);
      let added = false;
      for (const entry of histories) {
        if (entry.ids.has(item.id)) continue;
        if (item.body.kind !== 'message' && this.turns.get(item.turn_id)?.state.kind !== 'running') continue;
        entry.ids.add(item.id);
        added = true;
      }
      if (added || !previous || !sameStreamingPlacement(previous, item)) changed = 'structure';
      else changed ??= 'body';
    }
    return changed;
  }
  private removeTemporaryItem(id: string) {
    if (this.items.get(id)?.durability !== 'temporary') return false;
    this.removeItem(id);
    return true;
  }
  itemsRemoved(turnId: string, ids: readonly string[]) {
    for (const id of ids) this.removeTemporaryItem(id);
    this.invalidateTimeline(turnId);
  }
  invalidateTimeline(turnId: string) {
    this.timelineVersions.set(turnId, (this.timelineVersions.get(turnId) ?? 0) + 1);
  }
  releaseObservation() {
    this.historyAnchor = undefined;
    this.ranges.clear();
    this.timelineRanges.clear();
    this.itemRanges.clear();
    this.releaseVolatilePages();
  }
  pauseObservation() {
    const branch = this.selectedBranch();
    const alreadyOffline = this.historyRecovering();
    for (const [id, entry] of this.ranges) {
      if (entry.sessionId !== this.id || entry.offline) continue;
      const { range } = entry;
      const count = range.turn_ids.findIndex((turn) => this.turns.get(turn)?.state.kind !== 'finished');
      const turnIds = count === -1 ? range.turn_ids : range.turn_ids.slice(0, count);
      if (alreadyOffline || range.branch_id !== branch || !turnIds.length) {
        this.ranges.delete(id);
        continue;
      }
      const turns = new Set(turnIds);
      this.ranges.set(id, {
        ...entry,
        offline: true,
        range: { ...range, turn_ids: turnIds, visible_ends: range.visible_ends.slice(0, turnIds.length) },
        ids: new Set(
          [...entry.ids].filter((id) => {
            const item = this.items.get(id);
            return item?.durability === 'confirmed' && turns.has(item.turn_id);
          }),
        ),
      });
    }
    // Fully visible completed Turns can keep their already-read process pages.
    const full = this.completedHistory();
    for (const [id, entry] of this.timelineRanges) {
      if (entry.sessionId !== this.id) continue;
      if (
        entry.branchId === this.ownerBranch(entry.range.session_id) &&
        full.has(entry.range.turn_id) &&
        entry.rows.every((row) =>
          row.kind === 'group' ? !row.active : this.items.get(row.cursor.item_id)?.durability === 'confirmed',
        )
      )
        entry.cached = true;
      else this.timelineRanges.delete(id);
    }
    for (const [id, entry] of this.itemRanges) {
      if (entry.sessionId !== this.id) continue;
      if (
        entry.branchId === this.ownerBranch(entry.range.session_id) &&
        full.has(entry.range.turn_id) &&
        [...entry.ids].every((id) => this.items.get(id)?.durability === 'confirmed')
      )
        entry.cached = true;
      else this.itemRanges.delete(id);
    }
    this.releaseVolatilePages();
    // A new read must establish active facts; never carry over a disconnected preview.
    for (const [id, item] of this.items)
      if (item.durability === 'temporary' && this.turns.get(item.turn_id)?.session_id === this.id)
        this.removeItem(id);
  }
  private completedHistory() {
    const completed = new Set<string>();
    for (const { range } of this.visibleHistoryRanges())
      for (const end of range.visible_ends)
        if (end?.kind === 'end_of_turn' && this.turns.get(end.turn_id)?.state.kind === 'finished')
          completed.add(end.turn_id);
    return completed;
  }
  private pruneCachedProcess() {
    const full = this.completedHistory();
    for (const pages of [this.timelineRanges, this.itemRanges])
      for (const [id, entry] of pages)
        if (
          entry.sessionId === this.id &&
          entry.cached &&
          (entry.branchId !== this.ownerBranch(entry.range.session_id) || !full.has(entry.range.turn_id))
        )
          pages.delete(id);
  }
  private dropForeignOfflineHistory() {
    const branch = this.selectedBranch();
    for (const [id, entry] of this.ranges)
      if (entry.offline && entry.sessionId === this.id && entry.range.branch_id !== branch)
        this.ranges.delete(id);
    this.pruneCachedProcess();
  }
  historyRecovering() {
    return this.historyRanges().some((entry) => entry.offline);
  }
  acceptHistoryRecovery(anchor: string) {
    this.historyAnchor = anchor;
    for (const entry of this.ranges.values())
      if (entry.sessionId === this.id && entry.offline) delete entry.offline;
  }
  finishHistoryRecovery() {
    this.historyAnchor = undefined;
    for (const [id, entry] of this.ranges)
      if (entry.sessionId === this.id && entry.offline) this.ranges.delete(id);
    this.pruneCachedProcess();
  }
  dropProcessOwner(sessionId: string) {
    for (const [id, entry] of this.timelineRanges)
      if (entry.range.session_id === sessionId) this.timelineRanges.delete(id);
    for (const [id, entry] of this.itemRanges)
      if (entry.range.session_id === sessionId) this.itemRanges.delete(id);
  }
  private releaseVolatilePages() {
    this.sessionScope = undefined;
    this.queuePages.clear();
  }
  private retainedItemIds() {
    const ids = new Set<string>();
    for (const entry of this.ranges.values()) for (const id of entry.ids) ids.add(id);
    for (const entry of this.itemRanges.values()) for (const id of entry.ids) ids.add(id);
    for (const entry of this.timelineRanges.values())
      for (const row of entry.rows) if (row.kind === 'item') ids.add(row.cursor.item_id);
    return ids;
  }
  /** Evict only unprotected windows from the local cache. */
  trim() {
    const protectedIds = new Set([...this.readers.values()].flatMap((ids) => [...ids]));
    const changed = new Set<string>();
    const size = (item: object) => {
      let bytes = this.sizes.get(item);
      if (bytes === undefined) {
        bytes = JSON.stringify(item).length * 2 + 128;
        this.sizes.set(item, bytes);
      }
      return bytes;
    };
    const overLimit = () => {
      const referenced = this.retainedItemIds();
      for (const id of protectedIds) referenced.add(id);
      const bytes =
        [...referenced].reduce((sum, id) => {
          const item = this.items.get(id);
          return sum + (item ? size(item) : 0);
        }, 0) + [...this.timelineRanges.values()].reduce((sum, entry) => sum + size(entry.rows), 0);
      const turns = new Set([...this.ranges.values()].flatMap((entry) => entry.range.turn_ids));
      return (
        bytes > 48 * 1024 * 1024 ||
        turns.size > 240 ||
        this.itemRanges.size + this.timelineRanges.size + this.ranges.size > 96
      );
    };
    for (const [id, entry] of this.timelineRanges) {
      if (!overLimit()) break;
      if (
        protectedIds.has(entry.range.turn_id) ||
        entry.rows.some((row) => row.kind === 'item' && protectedIds.has(row.cursor.item_id))
      )
        continue;
      this.timelineRanges.delete(id);
      changed.add(entry.sessionId);
    }
    for (const [id, entry] of this.itemRanges) {
      if (!overLimit()) break;
      if (
        [...entry.ids].some(
          (itemId) => protectedIds.has(itemId) || this.items.get(itemId)?.durability === 'temporary',
        )
      )
        continue;
      this.itemRanges.delete(id);
      changed.add(entry.sessionId);
    }
    for (const [id, entry] of this.ranges) {
      if (!overLimit()) break;
      if (
        (this.readers.size > 0 && this.historyRecovering()) ||
        entry.range.turn_ids.some(
          (turnId) => protectedIds.has(turnId) || this.turns.get(turnId)?.state.kind === 'running',
        ) ||
        [...entry.ids].some((itemId) => protectedIds.has(itemId))
      )
        continue;
      this.ranges.delete(id);
      changed.add(entry.sessionId);
    }
    const held = this.retainedItemIds();
    const queuedTurns = new Set([...this.queuePages.values()].flatMap((entry) => entry.ids));
    for (const [id, item] of this.items) {
      const turn = this.turns.get(item.turn_id);
      if (
        !held.has(id) &&
        !queuedTurns.has(item.turn_id) &&
        !protectedIds.has(id) &&
        item.durability !== 'temporary'
      ) {
        this.removeItem(id);
        if (turn) changed.add(turn.session_id);
      }
    }
    const heldTurns = new Set([...this.ranges.values()].flatMap((entry) => entry.range.turn_ids));
    for (const entry of this.queuePages.values()) for (const id of entry.ids) heldTurns.add(id);
    for (const entry of this.itemRanges.values()) heldTurns.add(entry.range.turn_id);
    for (const entry of this.timelineRanges.values()) heldTurns.add(entry.range.turn_id);
    for (const item of this.items.values()) heldTurns.add(item.turn_id);
    for (const [id, turn] of this.turns)
      if (!heldTurns.has(id) && !protectedIds.has(id) && turn.state.kind !== 'running') {
        this.turns.delete(id);
        changed.add(turn.session_id);
      }
    if (changed.size) this.trimmed(this.id);
  }
  private historyRanges() {
    const branchId = this.selectedBranch();
    return [...this.ranges.values()].filter((entry) => entry.range.branch_id === branchId);
  }
  private visibleHistoryRanges() {
    const pages = this.historyRanges();
    const offline = pages.some((entry) => entry.offline);
    const eligible = pages.filter((entry) => !!entry.offline === offline);
    if (!this.historyAnchor || offline) return eligible;
    const connected = new Set([this.historyAnchor]);
    const selected = new Set<(typeof eligible)[number]>();
    let changed = true;
    while (changed) {
      changed = false;
      for (const entry of eligible) {
        if (selected.has(entry)) continue;
        const ids = entry.range.turn_ids;
        const adjacent =
          ids.some((id) => {
            const state = this.turns.get(id)?.state;
            const parent =
              state?.kind === 'running' || state?.kind === 'finished' ? state.parent?.turn_id : null;
            return connected.has(id) || (!!parent && connected.has(parent));
          }) ||
          [...connected].some((id) => {
            const state = this.turns.get(id)?.state;
            const parent =
              state?.kind === 'running' || state?.kind === 'finished' ? state.parent?.turn_id : null;
            return !!parent && ids.includes(parent);
          });
        if (!adjacent) continue;
        selected.add(entry);
        for (const id of ids) connected.add(id);
        changed = true;
      }
    }
    return eligible.filter((entry) => selected.has(entry));
  }
  history() {
    const pages = this.visibleHistoryRanges();
    const links = new Map<string, string>();
    const members = new Set<string>();
    for (const { range } of pages) {
      range.turn_ids.forEach((id, index) => {
        members.add(id);
        const next = range.turn_ids[index + 1];
        if (next) links.set(id, next);
      });
    }
    // Page boundaries identify the first/last item of this page, not its neighbour.
    // Join independently loaded pages through the immutable parent cursor instead.
    for (const id of members) {
      const state = this.turns.get(id)?.state;
      const parent =
        state?.kind === 'running' || state?.kind === 'finished' ? state.parent?.turn_id : undefined;
      if (parent && members.has(parent)) links.set(parent, id);
    }
    const incoming = new Set(links.values());
    const ordered: TurnView[] = [];
    const seen = new Set<string>();
    const visit = (id: string) => {
      while (members.has(id) && !seen.has(id)) {
        seen.add(id);
        const turn = this.turns.get(id);
        if (turn) ordered.push(turn);
        const next = links.get(id);
        if (!next) break;
        id = next;
      }
    };
    const byCreation = (a: string, b: string) =>
      (this.turns.get(a)?.created_at ?? '').localeCompare(this.turns.get(b)?.created_at ?? '') ||
      a.localeCompare(b);
    for (const id of [...members].filter((id) => !incoming.has(id)).sort(byCreation)) visit(id);
    for (const id of [...members].filter((id) => !seen.has(id)).sort(byCreation)) visit(id);
    return ordered;
  }
  before() {
    const first = this.history()[0]?.id;
    if (!first) return null;
    return (
      this.visibleHistoryRanges().find(({ range, offline }) => !offline && range.turn_ids[0] === first)?.range
        .before ?? null
    );
  }
  after() {
    const last = this.history().at(-1)?.id;
    if (!last) return null;
    return (
      this.visibleHistoryRanges().findLast(({ range, offline }) => !offline && range.turn_ids.at(-1) === last)
        ?.range.after ?? null
    );
  }
  copyItemFor(turnId: string) {
    const range = this.visibleHistoryRanges().findLast(
      ({ range, offline }) => !offline && range.turn_ids.includes(turnId),
    )?.range;
    return range?.copy_items?.[turnId];
  }
  itemsFor(turnId: string) {
    return [...(this.itemIds.get(turnId) ?? [])]
      .flatMap((id) => {
        const item = this.items.get(id);
        return item ? [item] : [];
      })
      .sort((a, b) => a.position - b.position || a.id.localeCompare(b.id));
  }
  visibleItemsFor(branchId: string, turnId: string) {
    const histories = this.visibleHistoryRanges().filter(
      ({ range }) => range.branch_id === branchId && range.turn_ids.includes(turnId),
    );
    if (!histories.length) return [];
    const proof = new Set(histories.flatMap((entry) => [...entry.ids]));
    const directory = this.timelineRows(turnId);
    for (const row of directory) if (row.kind === 'item') proof.add(row.cursor.item_id);
    const ends = histories.map(({ range }) => range.visible_ends[range.turn_ids.indexOf(turnId)]);
    const full = ends.some((end) => end?.kind === 'end_of_turn');
    const positions = ends.flatMap((end) => {
      if (end?.kind !== 'through_item') return [];
      const item = this.items.get(end.item_id);
      return item?.turn_id === turnId ? [item.position] : [];
    });
    const maxPosition = positions.length ? Math.max(...positions) : undefined;
    for (const entry of this.itemRanges.values()) {
      if (
        entry.sessionId !== this.id ||
        entry.branchId !== this.ownerBranch(entry.range.session_id) ||
        entry.range.turn_id !== turnId
      )
        continue;
      for (const id of entry.ids) {
        const item = this.items.get(id);
        if (
          item &&
          (full ||
            directory.some(
              (row) =>
                row.kind === 'group' &&
                row.start.position <= item.position &&
                item.position <= row.end.position,
            ) ||
            (maxPosition !== undefined && item.position <= maxPosition) ||
            ends.some((end) => end?.kind === 'through_item' && end.item_id === id))
        )
          proof.add(id);
      }
    }
    return this.itemsFor(turnId).filter((item) => proof.has(item.id));
  }
  queueCursors(branchId: string) {
    return [...this.queuePages.values()]
      .filter((page) => page.branchId === branchId)
      .map((page) => page.after);
  }
  installQueuePages(pages: QueuePage[]) {
    for (const page of pages) {
      for (const turn of page.turns) {
        const current = this.turns.get(turn.id);
        if (current && current.state.kind !== 'pending' && turn.state.kind === 'pending') continue;
        this.putTurn(turn);
      }
      for (const item of page.items) {
        const current = this.items.get(item.id);
        if (current && current.turn_id !== item.turn_id) continue;
        this.putItem(item);
      }
      this.queuePages.set(JSON.stringify([page.branch_id, page.after]), {
        branchId: page.branch_id,
        after: page.after,
        next: page.next,
        ids: page.turns.map((turn) => turn.id),
      });
    }
  }
  hasFirstQueuePage(branchId: string) {
    return this.queuePages.has(JSON.stringify([branchId, null]));
  }
  queueNext() {
    const branch = this.selectedBranch();
    let tail: QueueRange | undefined;
    for (const page of this.queuePages.values()) {
      if (page.branchId !== branch) continue;
      if (!tail || (page.after !== null && (tail.after === null || BigInt(page.after) > BigInt(tail.after))))
        tail = page;
    }
    return tail?.next ?? null;
  }
  queued() {
    const branch = this.selectedBranch();
    const ids = new Set(
      [...this.queuePages.values()]
        .filter((entry) => entry.branchId === branch)
        .flatMap((entry) => entry.ids),
    );
    return [...this.turns.values()]
      .filter(
        (turn) =>
          ids.has(turn.id) &&
          turn.session_id === this.id &&
          turn.branch_id === branch &&
          turn.state.kind === 'pending',
      )
      .sort((a, b) => {
        const left = this.itemsFor(a.id).find(
          (item) => item.body.kind === 'message' && item.body.submission,
        )?.body;
        const right = this.itemsFor(b.id).find(
          (item) => item.body.kind === 'message' && item.body.submission,
        )?.body;
        const l = left?.kind === 'message' ? left.submission?.queue_order : undefined;
        const r = right?.kind === 'message' ? right.submission?.queue_order : undefined;
        if (l === undefined || r === undefined)
          return l === r ? a.id.localeCompare(b.id) : l === undefined ? 1 : -1;
        const leftOrder = BigInt(l),
          rightOrder = BigInt(r);
        return leftOrder < rightOrder ? -1 : leftOrder > rightOrder ? 1 : a.id.localeCompare(b.id);
      });
  }
}
