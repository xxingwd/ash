import type {
  Branch,
  Change,
  ItemDetail,
  ItemDetailOperation,
  ItemOverview,
  ItemRange,
  ReadPage,
  Session,
  Snapshot,
  TurnHistoryRange,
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
  sessionId: string;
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

function visibleParent(session?: Session): string | null {
  return session && !session.archived ? session.parent_id : null;
}

/** Canonical public facts and their observation leases. UI reading state stays in each pane. */
export class Projection {
  private readonly sessionRows = new Map<string, Session>();
  readonly sessions: ReadonlyMap<string, Session> = this.sessionRows;
  private childrenByParent: ReadonlyMap<string, readonly string[]> | undefined;
  readonly branches = new Map<string, Branch>();
  readonly turns = new Map<string, TurnView>();
  readonly items = new Map<string, ItemOverview>();
  readonly details = new Map<string, ItemDetail>();
  readonly ranges = new Map<
    string,
    { sessionId: string; range: TurnHistoryRange; ids: Set<string>; live?: boolean; offline?: true }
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
  readonly queueRanges = new Map<string, QueueRange>();
  readonly detailRanges = new Map<string, { sessionId: string; itemId: string }>();
  private readonly deletedSessions = new Set<string>();
  private readonly itemIds = new Map<string, Set<string>>();
  private readonly fixedDetails = new Map<string, number>();
  private readonly readers = new Map<symbol, { sessionId: string; ids: Set<string> }>();
  private sizes = new WeakMap<object, number>();
  releaseRange: (sessionId: string, rangeId: string) => void = () => {};
  trimmed: (sessionIds: ReadonlySet<string>) => void = () => {};
  invalid: (observed: string, sessionId: string, itemId: string) => void = () => {};

  retainFixedDetail(id: string) {
    this.fixedDetails.set(id, (this.fixedDetails.get(id) ?? 0) + 1);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const count = this.fixedDetails.get(id) ?? 0;
      if (count > 1) this.fixedDetails.set(id, count - 1);
      else this.fixedDetails.delete(id);
      this.discardUnheldDetail(id);
    };
  }
  discardUnheldDetail(id: string) {
    if (!this.fixedDetails.has(id) && ![...this.detailRanges.values()].some((entry) => entry.itemId === id))
      this.details.delete(id);
  }
  reader() {
    const token = Symbol();
    return {
      use: (sessionId: string, ids: readonly string[]) =>
        this.readers.set(token, { sessionId, ids: new Set(ids) }),
      release: () => {
        this.readers.delete(token);
        this.trim();
      },
    };
  }
  sessionPresence(id: string): 'present' | 'deleted' | 'unknown' {
    return this.sessions.has(id) ? 'present' : this.deletedSessions.has(id) ? 'deleted' : 'unknown';
  }
  sessionChildrenIndex(): ReadonlyMap<string, readonly string[]> {
    if (this.childrenByParent) return this.childrenByParent;
    const index = new Map<string, string[]>();
    for (const session of this.sessions.values()) {
      const parent = visibleParent(session);
      if (!parent) continue;
      const siblings = index.get(parent);
      if (siblings) siblings.push(session.id);
      else index.set(parent, [session.id]);
    }
    return (this.childrenByParent = index);
  }
  private putSession(session: Session) {
    const previous = this.sessions.get(session.id);
    if (visibleParent(previous) !== visibleParent(session)) this.childrenByParent = undefined;
    this.deletedSessions.delete(session.id);
    this.sessionRows.set(session.id, session);
    if (previous && previous.selected_branch_id !== session.selected_branch_id)
      this.dropForeignOfflineHistory(session.id);
  }
  resetInstance() {
    this.childrenByParent = undefined;
    this.sessionRows.clear();
    this.branches.clear();
    this.turns.clear();
    this.items.clear();
    this.itemIds.clear();
    this.details.clear();
    this.fixedDetails.clear();
    this.ranges.clear();
    this.timelineRanges.clear();
    this.timelineVersions.clear();
    this.itemRanges.clear();
    this.queueRanges.clear();
    this.detailRanges.clear();
    this.deletedSessions.clear();
    this.sizes = new WeakMap();
  }
  deleteSession(id: string) {
    this.deletedSessions.add(id);
    if (visibleParent(this.sessions.get(id))) this.childrenByParent = undefined;
    this.sessionRows.delete(id);
    const turnIds = new Set(
      [...this.turns.values()].filter((turn) => turn.session_id === id).map((turn) => turn.id),
    );
    for (const turnId of turnIds) {
      this.turns.delete(turnId);
      this.timelineVersions.delete(turnId);
    }
    for (const [itemId, item] of this.items)
      if (turnIds.has(item.turn_id)) {
        this.removeItem(itemId);
      }
    for (const [key, entry] of this.ranges) if (entry.sessionId === id) this.ranges.delete(key);
    for (const [key, entry] of this.timelineRanges)
      if (entry.sessionId === id || turnIds.has(entry.range.turn_id)) this.timelineRanges.delete(key);
    for (const [key, entry] of this.itemRanges) if (entry.sessionId === id) this.itemRanges.delete(key);
    for (const [key, entry] of this.queueRanges) if (entry.sessionId === id) this.queueRanges.delete(key);
    for (const [key, entry] of this.detailRanges) if (entry.sessionId === id) this.detailRanges.delete(key);
    for (const [key, branch] of this.branches) if (branch.session_id === id) this.branches.delete(key);
  }
  private putTurn(turn: TurnView) {
    this.turns.set(turn.id, turn);
  }
  private putItem(item: ItemOverview) {
    // A promoted input keeps its ItemId but moves to the execution's Turn.
    const previous = this.items.get(item.id);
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
    this.details.delete(id);
    if (item) this.unindexItem(item);
  }
  private unindexItem(item: ItemOverview) {
    const ids = this.itemIds.get(item.turn_id);
    ids?.delete(item.id);
    if (!ids?.size) this.itemIds.delete(item.turn_id);
  }
  private installTimeline(sessionId: string, page: TimelinePage, branchId: string) {
    const { range, rows } = page;
    const start = range.before ? range.start : -Infinity;
    const end = range.after ? range.end : Infinity;
    for (const [id, entry] of this.timelineRanges) {
      if (
        entry.sessionId !== sessionId ||
        entry.branchId !== branchId ||
        entry.range.turn_id !== range.turn_id
      )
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
        if (!entry.cached) this.releaseRange(sessionId, id);
      }
    }
    if (!rows.length && (range.before || range.after)) {
      this.releaseRange(sessionId, range.range_id);
      return;
    }
    const directory = rows.map((row): DirectoryRow => {
      if (row.kind === 'group') return row;
      this.putItem(row.item);
      return { kind: 'item', cursor: itemCursor(row.item) };
    });
    this.timelineRanges.set(range.range_id, { sessionId, branchId, range, rows: directory });
  }
  timelinePages(sessionId: string, turnId: string) {
    const branchId = this.sessions.get(sessionId)?.selected_branch_id;
    return [...this.timelineRanges.values()]
      .filter(
        (entry) =>
          entry.sessionId === sessionId && entry.branchId === branchId && entry.range.turn_id === turnId,
      )
      .sort((a, b) => a.range.start - b.range.start);
  }
  timelineRows(sessionId: string, turnId: string): DirectoryRow[] {
    const rows = new Map<string, DirectoryRow>();
    for (const entry of this.timelinePages(sessionId, turnId)) {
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
  install(snapshot: Snapshot) {
    const scope = snapshot.scope;
    if (scope.kind === 'project') {
      const present = new Set(snapshot.sessions.map((session) => session.id));
      for (const session of this.sessions.values())
        if (session.project_id === scope.project_id && !present.has(session.id))
          this.deleteSession(session.id);
    }
    for (const session of snapshot.sessions) this.putSession(session);
    if (scope.kind === 'session') this.dropForeignOfflineHistory(scope.session_id);
    for (const branch of snapshot.branches) this.branches.set(branch.id, branch);
    for (const turn of snapshot.turns) this.putTurn(turn);
    for (const item of snapshot.items) this.putItem(item);
    if (scope.kind !== 'session') return;
    const sessionId = scope.session_id;
    for (const [id, entry] of this.queueRanges)
      if (entry.sessionId === sessionId) this.queueRanges.delete(id);
    if (snapshot.history) {
      const ids = new Set(snapshot.history.turn_ids);
      this.ranges.set(snapshot.history.range_id, {
        sessionId,
        range: snapshot.history,
        ids: new Set(snapshot.items.filter((item) => ids.has(item.turn_id)).map((item) => item.id)),
      });
    }
    const branchId = this.sessions.get(sessionId)?.selected_branch_id;
    if (snapshot.queue_range_id && branchId)
      this.queueRanges.set(snapshot.queue_range_id, {
        sessionId,
        branchId,
        after: null,
        next: snapshot.queue_next,
        ids: snapshot.turns.filter((turn) => turn.state.kind === 'pending').map((turn) => turn.id),
      });
  }
  // Subscriptions validates the page kind and branch synchronously before installation.
  page(sessionId: string, page: ReadPage, branchId?: string) {
    switch (page.kind) {
      case 'debug_turns':
        // Fixed index entries belong to the Debug reader's selected scope.
        break;
      case 'debug_items':
        for (const item of page.page.items)
          if (item.durability === 'confirmed' && this.items.get(item.id)?.durability !== 'confirmed')
            this.putItem(item);
        break;
      case 'debug_item_detail':
        if (
          page.detail.durability === 'confirmed' &&
          this.details.get(page.detail.id)?.durability !== 'confirmed'
        )
          this.details.set(page.detail.id, page.detail);
        break;
      case 'history': {
        const { range, turns, items } = page.page;
        for (const turn of turns) this.putTurn(turn);
        for (const item of items) this.putItem(item);
        this.ranges.set(range.range_id, { sessionId, range, ids: new Set(items.map((item) => item.id)) });
        break;
      }
      case 'timeline':
        if (branchId !== undefined) this.installTimeline(sessionId, page.page, branchId);
        break;
      case 'items': {
        const { range, items } = page.page;
        if (branchId === undefined) break;
        for (const item of items) this.putItem(item);
        this.itemRanges.set(range.range_id, {
          sessionId,
          branchId,
          range,
          ids: new Set(items.map((item) => item.id)),
        });
        break;
      }
      case 'item_detail':
        this.details.set(page.detail.id, page.detail);
        this.detailRanges.set(page.range_id, { sessionId, itemId: page.detail.id });
        break;
      case 'queue':
        for (const turn of page.page.turns) {
          const current = this.turns.get(turn.id);
          if (current && current.state.kind !== 'pending' && turn.state.kind === 'pending') continue;
          this.putTurn(turn);
        }
        for (const item of page.page.items) {
          const current = this.items.get(item.id);
          if (current && current.turn_id !== item.turn_id) continue;
          this.putItem(item);
        }
        this.installQueueRange(page.range_id, {
          sessionId,
          branchId: page.page.branch_id,
          after: page.page.after,
          next: page.page.next,
          ids: page.page.turns.map((turn) => turn.id),
        });
        break;
      case 'error':
        break;
    }
  }
  /** Return 'item-content' when readers of the transcript structure need no notification. */
  apply(change: Change): 'item-content' | void {
    switch (change.kind) {
      case 'session':
        this.putSession(change.view);
        this.dropForeignOfflineHistory(change.view.id);
        break;
      case 'sessions_archived':
        for (const { session_id, revision } of change.sessions) {
          const session = this.sessions.get(session_id);
          if (session && BigInt(revision) > BigInt(session.revision))
            this.putSession({ ...session, archived: true, revision });
        }
        break;
      case 'session_deleted':
        this.deleteSession(change.session_id);
        break;
      case 'branch':
        this.branches.set(change.branch.id, change.branch);
        break;
      case 'turn_baseline': {
        this.putTurn(change.turn);
        const history = this.ranges.get(change.range_id);
        if (!history && change.turn.state.kind === 'running') {
          this.ranges.set(change.range_id, {
            sessionId: change.turn.session_id,
            range: {
              range_id: change.range_id,
              branch_id: change.turn.branch_id,
              visible_cursor: null,
              visible_ends: [null],
              messages_complete: false,
              turn_ids: [change.turn.id],
              before: null,
              after: null,
            },
            ids: new Set(),
            live: true,
          });
        }
        if (history && !history.range.turn_ids.includes(change.turn.id))
          history.range = {
            ...history.range,
            turn_ids: [...history.range.turn_ids, change.turn.id],
            visible_ends: [...history.range.visible_ends, null],
          };
        const queue = this.queueRanges.get(change.range_id);
        if (queue && !queue.ids.includes(change.turn.id)) queue.ids.push(change.turn.id);
        break;
      }
      case 'item_baseline':
        this.putItem(change.item);
        this.ranges.get(change.range_id)?.ids.add(change.item.id);
        this.itemRanges.get(change.range_id)?.ids.add(change.item.id);
        this.noteLiveItem(change.item);
        break;
      case 'turn_update': {
        const update = change.update;
        const turn = this.turns.get(update.turn_id);
        if (!turn) break;
        this.turns.set(turn.id, {
          ...turn,
          state: update.state ?? turn.state,
          has_output: update.has_output ?? turn.has_output,
          ...(update.stats && { stats: update.stats }),
        });
        if (turn.state.kind === 'running' && update.state?.kind === 'finished') {
          // Completion advances the execution branch, not an inherited fixed prefix.
          for (const entry of this.ranges.values()) {
            const { range } = entry;
            if (entry.offline || entry.sessionId !== turn.session_id || range.branch_id !== turn.branch_id)
              continue;
            const index = range.turn_ids.indexOf(turn.id);
            if (index === -1) continue;
            const visible_ends = range.visible_ends.slice();
            visible_ends[index] = { kind: 'end_of_turn', turn_id: turn.id };
            entry.range = {
              ...range,
              visible_ends,
              ...(update.copy_item_id && {
                copy_items: { ...range.copy_items, [turn.id]: update.copy_item_id },
              }),
            };
          }
        }
        break;
      }
      case 'item_update': {
        const { item } = change.update;
        const previous = this.items.get(item.id);
        this.putItem(item);
        const added = this.noteLiveItem(item);
        if (!added && previous && sameStreamingPlacement(previous, item)) return 'item-content';
        break;
      }
      case 'item_detail_update':
        this.updateDetail(change.session_id, change.item_id, change.operation);
        return 'item-content';
      case 'items_removed':
        for (const id of change.item_ids) this.removeItem(id);
        break;
      case 'timeline_changed':
        this.timelineVersions.set(change.turn_id, (this.timelineVersions.get(change.turn_id) ?? 0) + 1);
        break;
      case 'project':
      case 'queue_changed':
        break;
    }
  }
  private noteLiveItem(item: ItemOverview) {
    let added = false;
    for (const entry of this.ranges.values()) {
      if (entry.ids.has(item.id) || !entry.range.turn_ids.includes(item.turn_id)) continue;
      const head = this.branches.get(entry.range.branch_id)?.head;
      if (entry.live || (head?.kind === 'running' && head.turn_id === item.turn_id)) {
        entry.ids.add(item.id);
        added = true;
      }
    }
    return added;
  }
  private updateDetail(sessionId: string, id: string, operation: ItemDetailOperation) {
    const detail = this.details.get(id);
    if (!detail) return;
    if (operation.kind === 'replace') {
      this.details.set(id, operation.detail);
      return;
    }
    if (operation.kind === 'text_append' && detail.body.kind === 'message') {
      const content = detail.body.content[operation.content_index];
      if (content?.kind === 'text' && content.text.length === operation.utf16_offset) {
        const next = [...detail.body.content];
        next[operation.content_index] = { ...content, text: content.text + operation.text };
        this.details.set(id, { ...detail, body: { ...detail.body, content: next } });
        return;
      }
    }
    if (
      operation.kind === 'reasoning_append' &&
      detail.body.kind === 'reasoning' &&
      detail.body.text.length === operation.utf16_offset
    ) {
      this.details.set(id, { ...detail, body: { ...detail.body, text: detail.body.text + operation.text } });
      return;
    }
    const observed = [...this.detailRanges.values()].find((entry) => entry.itemId === id)?.sessionId;
    if (observed) this.invalid(observed, sessionId, id);
  }
  releaseDetail(rangeId: string) {
    const entry = this.detailRanges.get(rangeId);
    if (!entry) return;
    this.detailRanges.delete(rangeId);
    this.discardUnheldDetail(entry.itemId);
  }
  releaseObservation(sessionId: string) {
    for (const [id, entry] of this.ranges) if (entry.sessionId === sessionId) this.ranges.delete(id);
    this.releaseObservationPages(sessionId);
  }
  pauseObservation(sessionId: string) {
    const branch = this.sessions.get(sessionId)?.selected_branch_id;
    const alreadyOffline = this.historyRecovering(sessionId);
    for (const [id, entry] of this.ranges) {
      if (entry.sessionId !== sessionId || entry.offline) continue;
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
    // Fully visible completed Turns are immutable. Keep their read pages in the
    // same bounded cache, but do not treat their old IDs as live observation leases.
    const full = this.completedHistory(sessionId);
    for (const [id, entry] of this.timelineRanges) {
      if (entry.sessionId !== sessionId) continue;
      if (
        entry.branchId === branch &&
        full.has(entry.range.turn_id) &&
        entry.rows.every((row) =>
          row.kind === 'group' ? !row.active : this.items.get(row.cursor.item_id)?.durability === 'confirmed',
        )
      )
        entry.cached = true;
      else this.timelineRanges.delete(id);
    }
    for (const [id, entry] of this.itemRanges) {
      if (entry.sessionId !== sessionId) continue;
      if (
        entry.branchId === branch &&
        full.has(entry.range.turn_id) &&
        [...entry.ids].every((id) => this.items.get(id)?.durability === 'confirmed')
      )
        entry.cached = true;
      else this.itemRanges.delete(id);
    }
    this.releaseVolatilePages(sessionId);
    // The new observation supplies its own active facts; absence from its bounded
    // snapshot cannot confirm or revoke a temporary item from the old connection.
    for (const [id, item] of this.items)
      if (item.durability === 'temporary' && this.turns.get(item.turn_id)?.session_id === sessionId)
        this.removeItem(id);
  }
  private completedHistory(sessionId: string) {
    const completed = new Set<string>();
    for (const { range } of this.visibleHistoryRanges(sessionId))
      for (const end of range.visible_ends)
        if (end?.kind === 'end_of_turn' && this.turns.get(end.turn_id)?.state.kind === 'finished')
          completed.add(end.turn_id);
    return completed;
  }
  private pruneCachedProcess(sessionId: string) {
    const branch = this.sessions.get(sessionId)?.selected_branch_id;
    const full = this.completedHistory(sessionId);
    for (const pages of [this.timelineRanges, this.itemRanges])
      for (const [id, entry] of pages)
        if (
          entry.sessionId === sessionId &&
          entry.cached &&
          (entry.branchId !== branch || !full.has(entry.range.turn_id))
        )
          pages.delete(id);
  }
  private dropForeignOfflineHistory(sessionId: string) {
    const branch = this.sessions.get(sessionId)?.selected_branch_id;
    for (const [id, entry] of this.ranges)
      if (entry.offline && entry.sessionId === sessionId && entry.range.branch_id !== branch)
        this.ranges.delete(id);
    this.pruneCachedProcess(sessionId);
  }
  offlineHistories() {
    return new Set(
      [...this.ranges.values()].filter((entry) => entry.offline).map((entry) => entry.sessionId),
    );
  }
  historyRecovering(sessionId: string) {
    return this.historyRanges(sessionId).some((entry) => entry.offline);
  }
  historyRecovery(sessionId: string) {
    const branchId = this.sessions.get(sessionId)?.selected_branch_id;
    const pages = this.historyRanges(sessionId);
    if (!branchId || !pages.some((entry) => entry.offline)) return undefined;
    const oldest = this.history(sessionId)[0]?.id;
    if (!oldest) return undefined;
    const verified = pages.filter((entry) => !entry.offline);
    return {
      oldest,
      branchId,
      before: verified.find((entry) => !entry.live && !entry.range.after)?.range.before ?? null,
      covered: verified.some((entry) => entry.range.turn_ids.includes(oldest)),
    };
  }
  finishHistoryRecovery(sessionId: string) {
    for (const [id, entry] of this.ranges)
      if (entry.sessionId === sessionId && entry.offline) this.ranges.delete(id);
    this.pruneCachedProcess(sessionId);
  }
  private releaseObservationPages(sessionId: string) {
    for (const [id, entry] of this.timelineRanges)
      if (entry.sessionId === sessionId) this.timelineRanges.delete(id);
    for (const [id, entry] of this.itemRanges) if (entry.sessionId === sessionId) this.itemRanges.delete(id);
    this.releaseVolatilePages(sessionId);
  }
  private releaseVolatilePages(sessionId: string) {
    for (const [id, entry] of this.queueRanges)
      if (entry.sessionId === sessionId) this.queueRanges.delete(id);
    for (const [id, entry] of this.detailRanges)
      if (entry.sessionId === sessionId) {
        this.detailRanges.delete(id);
        this.discardUnheldDetail(entry.itemId);
      }
  }
  private leasedItems() {
    const ids = new Set<string>();
    for (const entry of this.ranges.values()) for (const id of entry.ids) ids.add(id);
    for (const entry of this.itemRanges.values()) for (const id of entry.ids) ids.add(id);
    for (const entry of this.timelineRanges.values())
      for (const row of entry.rows) if (row.kind === 'item') ids.add(row.cursor.item_id);
    for (const entry of this.detailRanges.values()) ids.add(entry.itemId);
    return ids;
  }
  /** Evict only unprotected ranges; release their server leases before discarding facts. */
  trim() {
    const protectedIds = new Set([...this.readers.values()].flatMap((reader) => [...reader.ids]));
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
      const referenced = this.leasedItems();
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
        this.itemRanges.size + this.timelineRanges.size + this.ranges.size + this.queueRanges.size > 96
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
      if (!entry.cached) this.releaseRange(entry.sessionId, id);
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
      if (!entry.cached) this.releaseRange(entry.sessionId, id);
      changed.add(entry.sessionId);
    }
    const reading = new Set([...this.readers.values()].map((reader) => reader.sessionId));
    const recovering = this.offlineHistories();
    for (const [id, entry] of this.ranges) {
      if (!overLimit()) break;
      if (
        (reading.has(entry.sessionId) && recovering.has(entry.sessionId)) ||
        entry.range.turn_ids.some(
          (turnId) => protectedIds.has(turnId) || this.turns.get(turnId)?.state.kind === 'running',
        ) ||
        [...entry.ids].some((itemId) => protectedIds.has(itemId))
      )
        continue;
      this.ranges.delete(id);
      if (!entry.offline) this.releaseRange(entry.sessionId, id);
      changed.add(entry.sessionId);
    }
    const held = this.leasedItems();
    const queuedTurns = new Set([...this.queueRanges.values()].flatMap((entry) => entry.ids));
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
    for (const entry of this.queueRanges.values()) for (const id of entry.ids) heldTurns.add(id);
    for (const entry of this.itemRanges.values()) heldTurns.add(entry.range.turn_id);
    for (const entry of this.timelineRanges.values()) heldTurns.add(entry.range.turn_id);
    for (const item of this.items.values()) heldTurns.add(item.turn_id);
    for (const [id, turn] of this.turns)
      if (!heldTurns.has(id) && !protectedIds.has(id) && turn.state.kind !== 'running') {
        this.turns.delete(id);
        changed.add(turn.session_id);
      }
    if (changed.size) this.trimmed(changed);
  }
  private historyRanges(sessionId: string) {
    const branchId = this.sessions.get(sessionId)?.selected_branch_id;
    return [...this.ranges.values()].filter(
      (entry) => entry.sessionId === sessionId && entry.range.branch_id === branchId,
    );
  }
  private visibleHistoryRanges(sessionId: string) {
    const pages = this.historyRanges(sessionId);
    const offline = pages.some((entry) => entry.offline);
    return pages.filter((entry) => !!entry.offline === offline);
  }
  history(sessionId: string) {
    const pages = this.visibleHistoryRanges(sessionId);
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
  before(sessionId: string) {
    const first = this.history(sessionId)[0]?.id;
    if (!first) return null;
    return (
      this.visibleHistoryRanges(sessionId).find(
        ({ range, offline }) => !offline && range.turn_ids[0] === first,
      )?.range.before ?? null
    );
  }
  copyItemFor(sessionId: string, turnId: string) {
    const range = this.visibleHistoryRanges(sessionId).findLast(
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
  visibleItemsFor(sessionId: string, branchId: string, turnId: string) {
    const histories = this.visibleHistoryRanges(sessionId).filter(
      ({ range }) => range.branch_id === branchId && range.turn_ids.includes(turnId),
    );
    if (!histories.length) return [];
    const proof = new Set(histories.flatMap((entry) => [...entry.ids]));
    const directory = this.timelineRows(sessionId, turnId);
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
      if (entry.sessionId !== sessionId || entry.branchId !== branchId || entry.range.turn_id !== turnId)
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
  private installQueueRange(id: string, page: QueueRange) {
    this.queueRanges.set(id, page);
    for (const [oldId, old] of this.queueRanges) {
      if (oldId === id || old.sessionId !== page.sessionId) continue;
      if (
        old.branchId === page.branchId &&
        old.after !== page.after &&
        (page.after !== null || page.next !== null)
      )
        continue;
      this.queueRanges.delete(oldId);
      this.releaseRange(page.sessionId, oldId);
    }
  }
  queueNext(sessionId: string) {
    const session = this.sessions.get(sessionId);
    let tail: QueueRange | undefined;
    for (const page of this.queueRanges.values()) {
      if (page.sessionId !== sessionId || page.branchId !== session?.selected_branch_id) continue;
      if (!tail || (page.after !== null && (tail.after === null || BigInt(page.after) > BigInt(tail.after))))
        tail = page;
    }
    if (!tail || !session) return null;
    // A previously exhausted tail can grow without changing the first page.
    return (
      tail.next ?? (tail.after !== null && session.queued > this.queued(sessionId).length ? tail.after : null)
    );
  }
  queued(sessionId: string) {
    const branch = this.sessions.get(sessionId)?.selected_branch_id;
    const ids = new Set(
      [...this.queueRanges.values()]
        .filter((entry) => entry.sessionId === sessionId)
        .flatMap((entry) => entry.ids),
    );
    return [...this.turns.values()]
      .filter(
        (turn) =>
          ids.has(turn.id) &&
          turn.session_id === sessionId &&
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
