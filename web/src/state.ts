import type {
  Branch,
  Change,
  Input,
  Message,
  Session,
  Snapshot,
  ResultInput,
  HistoryRange,
  ReadPage,
  CommunicationPreview,
  ProcessRange,
  Part,
} from './protocol';
import { updateMessage } from './message-update';

/** Optional cache lifecycle belongs to the frontend that consumes these framework-free facts. */
export type PartLifecycle = {
  forget(id: string): void;
  confirm(id: string): void;
  invalidate(id: string): void;
  validate(id: string): void;
};

/** Shared facts. A page declares a loaded range; absence from a page is not deletion. */
export class Projection {
  constructor(private readonly details?: PartLifecycle) {}
  private sizes = new WeakMap<object, number>();
  private readers = new Map<symbol, { sessionId: string; ids: Set<string>; process?: string }>();
  releaseRange: (sessionId: string, rangeId: string) => void = () => {};
  trimmed: (sessionIds: ReadonlySet<string>) => void = () => {};
  reader() {
    const key = Symbol();
    return {
      use: (sessionId: string, ids: readonly string[]) => {
        const previous = this.readers.get(key)?.process;
        this.readers.set(key, { sessionId, ids: new Set(ids) });
        this.releaseProcesses();
        if (previous && !this.processHeld(previous)) this.pruneParts(previous);
      },
      process: (sessionId: string, messageId: string) => {
        this.readers.set(key, { sessionId, ids: new Set([messageId]), process: messageId });
        this.releaseProcesses();
      },
      release: () => {
        const previous = this.readers.get(key)?.process;
        this.readers.delete(key);
        this.releaseProcesses();
        if (previous && !this.processHeld(previous)) this.pruneParts(previous);
        this.trim();
      },
    };
  }
  trim() {
    const changed = new Set<string>();
    const protectedIds = new Set<string>();
    for (const reader of this.readers.values()) for (const id of reader.ids) protectedIds.add(id);
    const candidates = [...this.ranges].filter(
      ([, entry]) =>
        !entry.range.message_ids.some(
          (id) => protectedIds.has(id) || this.messages.get(id)?.execution?.kind === 'running',
        ),
    );
    const messageBytes = (id: string) =>
      this.messages.get(id)?.parts.reduce((sum, part) => {
        let size = this.sizes.get(part);
        if (size === undefined) {
          size = JSON.stringify(part.body).length * 2 + 128;
          this.sizes.set(part, size);
        }
        return sum + size;
      }, 512) ?? 0;
    let bytes = [...this.messages.keys()].reduce((sum, id) => sum + messageBytes(id), 0);
    let count = this.messages.size;
    for (const [id, entry] of this.processRanges) {
      if (this.processHeld(entry.range.message_id)) continue;
      if (
        bytes <= 48 * 1024 * 1024 &&
        this.ranges.size + this.queueRanges.size + this.processRanges.size <= 96
      )
        break;
      const before = messageBytes(entry.range.message_id);
      this.processRanges.delete(id);
      if (entry.watched) this.releaseRange(entry.sessionId, id);
      this.pruneParts(entry.range.message_id);
      bytes -= before - messageBytes(entry.range.message_id);
      changed.add(entry.sessionId);
    }
    const references = new Map<string, number>();
    for (const entry of this.ranges.values())
      for (const id of entry.range.message_ids) references.set(id, (references.get(id) ?? 0) + 1);
    for (const entry of this.queueRanges.values())
      for (const id of entry.ids) references.set(id, (references.get(id) ?? 0) + 1);
    for (const entry of this.processRanges.values())
      references.set(entry.range.message_id, (references.get(entry.range.message_id) ?? 0) + 1);
    const release = (ids: readonly string[]) => {
      for (const id of ids) {
        const remaining = (references.get(id) ?? 1) - 1;
        references.set(id, remaining);
        if (!remaining && !protectedIds.has(id) && this.messages.get(id)?.execution?.kind !== 'running') {
          bytes -= messageBytes(id);
          count--;
        }
      }
    };
    // Retain recently read pages; active readers and selected text keep their complete ranges.
    for (const [id, entry] of candidates) {
      if (bytes <= 48 * 1024 * 1024 && count <= 240 && this.ranges.size + this.queueRanges.size <= 96) break;
      this.ranges.delete(id);
      changed.add(entry.sessionId);
      release(entry.range.message_ids);
      this.releaseRange(entry.sessionId, id);
    }
    for (const [id, entry] of this.queueRanges) {
      const unused = entry.ids.every(
        (id) =>
          !protectedIds.has(id) &&
          this.messages.get(id)?.execution?.kind !== 'running' &&
          this.messages.get(id)?.queue?.kind !== 'queued',
      );
      if (
        unused &&
        (bytes > 48 * 1024 * 1024 || count > 240 || this.ranges.size + this.queueRanges.size > 96)
      ) {
        this.queueRanges.delete(id);
        changed.add(entry.sessionId);
        release(entry.ids);
        this.releaseRange(entry.sessionId, id);
      }
    }
    const held = new Set([...this.ranges.values()].flatMap((entry) => entry.range.message_ids));
    for (const entry of this.queueRanges.values()) for (const id of entry.ids) held.add(id);
    for (const entry of this.processRanges.values()) held.add(entry.range.message_id);
    for (const [id, message] of this.messages)
      if (!held.has(id) && !protectedIds.has(id) && message.execution?.kind !== 'running') {
        for (const part of message.parts) this.details?.forget(part.id);
        this.messages.delete(id);
        changed.add(message.session_id);
      }
    if (changed.size) this.trimmed(changed);
  }
  readonly sessions = new Map<string, Session>();
  private readonly deletedSessions = new Set<string>();
  /** Missing facts are unknown until a deletion or replacement snapshot removes a known Session. */
  sessionPresence(id: string): 'present' | 'deleted' | 'unknown' {
    if (this.sessions.has(id)) return 'present';
    return this.deletedSessions.has(id) ? 'deleted' : 'unknown';
  }
  readonly branches = new Map<string, Branch>();
  readonly messages = new Map<string, Message>();
  readonly communications = new Map<string, CommunicationPreview>();
  readonly ranges = new Map<string, { sessionId: string; range: HistoryRange }>();
  readonly queueRanges = new Map<string, { sessionId: string; ids: string[] }>();
  readonly processRanges = new Map<
    string,
    { sessionId: string; range: ProcessRange; ids: Set<string>; watched: boolean }
  >();
  readonly queueNext = new Map<string, string | null>();
  readonly communicationBefore = new Map<string, string | null>();
  resetInstance() {
    this.sessions.clear();
    this.deletedSessions.clear();
    this.branches.clear();
    this.messages.clear();
    this.communications.clear();
    this.ranges.clear();
    this.queueRanges.clear();
    this.processRanges.clear();
    this.queueNext.clear();
    this.communicationBefore.clear();
    this.sizes = new WeakMap();
  }
  put(message: Message) {
    const previous = this.messages.get(message.id);
    if (previous?.execution?.kind === 'finished' && message.execution?.kind === 'running') return;
    if (previous?.queue && previous.queue.kind !== 'queued' && message.queue?.kind === 'queued') return;
    if (previous) {
      const parts = new Map(previous.parts.map((p) => [p.id, p]));
      message = {
        ...message,
        parts: [...new Map([...previous.parts, ...message.parts].map((part) => [part.id, part])).values()]
          .map((part) => {
            const old = parts.get(part.id);
            if (part.durability === 'confirmed') this.details?.confirm(part.id);
            return old?.durability === 'confirmed' && part.durability === 'confirmed' ? old : part;
          })
          .sort((a, b) => a.position - b.position),
      };
      const present = new Set(message.parts.map((part) => part.id));
      for (const old of previous.parts)
        if (!present.has(old.id) && old.durability === 'temporary') this.details?.invalidate(old.id);
    }
    for (const part of message.parts) {
      this.details?.validate(part.id);
      if (part.durability === 'confirmed') this.details?.confirm(part.id);
    }
    this.messages.set(message.id, message);
    if (!this.processHeld(message.id)) this.pruneParts(message.id);
  }
  private pruneParts(messageId: string) {
    const message = this.messages.get(messageId);
    if (!message) return;
    const kept = new Set(message.overview.outside);
    for (const entry of this.processRanges.values())
      if (entry.range.message_id === messageId) for (const id of entry.ids) kept.add(id);
    const parts = message.parts.filter((part) => kept.has(part.id)).sort((a, b) => a.position - b.position);
    for (const part of message.parts)
      if (!kept.has(part.id) && part.durability === 'temporary') this.details?.invalidate(part.id);
    if (parts.length !== message.parts.length) this.messages.set(messageId, { ...message, parts });
  }
  private processHeld(messageId: string) {
    return [...this.readers.values()].some((reader) => reader.process === messageId);
  }
  private releaseProcesses() {
    const changed = new Set<string>();
    for (const [id, entry] of this.processRanges) {
      if (!entry.watched || this.processHeld(entry.range.message_id)) continue;
      entry.watched = false;
      this.releaseRange(entry.sessionId, id);
      const message = this.messages.get(entry.range.message_id);
      if (message?.parts.some((part) => entry.ids.has(part.id) && part.durability === 'temporary')) {
        this.processRanges.delete(id);
        changed.add(entry.range.message_id);
      }
    }
    for (const id of changed) this.pruneParts(id);
  }
  processPages(messageId: string) {
    return [...this.processRanges.values()]
      .filter((entry) => entry.range.message_id === messageId)
      .sort((a, b) => a.range.start - b.range.start);
  }
  releaseObservation(sessionId: string) {
    const changed = new Set<string>();
    for (const [id, entry] of this.processRanges) {
      if (entry.sessionId !== sessionId) continue;
      entry.watched = false;
      const message = this.messages.get(entry.range.message_id);
      if (
        message?.execution?.kind === 'running' ||
        message?.parts.some((part) => entry.ids.has(part.id) && part.durability === 'temporary')
      ) {
        const confirmed = message.parts.filter(
          (part) => entry.ids.has(part.id) && part.durability === 'confirmed',
        );
        if (confirmed.length) {
          const first = confirmed[0],
            last = confirmed.at(-1)!;
          const cursor = (part: Part) => ({
            session_id: message.session_id,
            message_id: message.id,
            part_id: part.id,
            confirmed_through: last.id,
          });
          entry.ids = new Set(confirmed.map((part) => part.id));
          entry.range = {
            ...entry.range,
            start: first.position,
            end: last.position + 1,
            before: first.position > 0 ? cursor(first) : null,
            after: cursor(last),
          };
        } else this.processRanges.delete(id);
        changed.add(entry.range.message_id);
      }
    }
    for (const id of changed) this.pruneParts(id);
  }
  private mergeProcessParts(messageId: string, parts: Part[]) {
    const message = this.messages.get(messageId);
    if (!message) return;
    const existing = new Map(message.parts.map((part) => [part.id, part]));
    for (const part of parts) {
      const old = existing.get(part.id);
      existing.set(part.id, old?.durability === 'confirmed' && part.durability === 'confirmed' ? old : part);
      this.details?.validate(part.id);
      if (part.durability === 'confirmed') this.details?.confirm(part.id);
    }
    this.messages.set(messageId, {
      ...message,
      parts: [...existing.values()].sort((a, b) => a.position - b.position),
    });
  }
  deleteSession(id: string) {
    this.deletedSessions.add(id);
    this.sessions.delete(id);
    this.queueNext.delete(id);
    this.communicationBefore.delete(id);
    for (const [key, message] of this.messages)
      if (message.session_id === id) {
        for (const part of message.parts) this.details?.invalidate(part.id);
        this.messages.delete(key);
      }
    for (const [key, entry] of this.ranges) if (entry.sessionId === id) this.ranges.delete(key);
    for (const [key, entry] of this.queueRanges) if (entry.sessionId === id) this.queueRanges.delete(key);
    for (const [key, entry] of this.processRanges)
      if (entry.range.session_id === id || entry.sessionId === id) this.processRanges.delete(key);
    for (const [key, entry] of this.communications)
      if (entry.session_id === id) this.communications.delete(key);
    for (const [key, branch] of this.branches) if (branch.session_id === id) this.branches.delete(key);
  }
  install(snapshot: Snapshot) {
    const scope = snapshot.scope;
    if (scope.kind === 'project') {
      const present = new Set(snapshot.sessions.map((s) => s.id));
      for (const session of this.sessions.values())
        if (session.project_id === scope.project_id && !present.has(session.id))
          this.deleteSession(session.id);
    }
    for (const session of snapshot.sessions) {
      this.deletedSessions.delete(session.id);
      this.sessions.set(session.id, session);
    }
    for (const branch of snapshot.branches) this.branches.set(branch.id, branch);
    if (scope.kind === 'session') {
      const selected = this.sessions.get(scope.session_id)?.selected_branch_id;
      const present = new Set(snapshot.messages.map((message) => message.id));
      for (const [id, message] of this.messages)
        if (
          message.session_id === scope.session_id &&
          message.branch_id === selected &&
          message.queue?.kind === 'queued' &&
          !present.has(id)
        )
          this.messages.delete(id);

      // Previously read history stays mounted until its anchor is validated on this observation.
      for (const [id, entry] of this.queueRanges)
        if (entry.sessionId === scope.session_id) this.queueRanges.delete(id);
      if (snapshot.history) this.putHistory(scope.session_id, snapshot.history);
      if (snapshot.queue_range_id)
        this.queueRanges.set(snapshot.queue_range_id, {
          sessionId: scope.session_id,
          ids: snapshot.messages
            .filter((message) => message.queue?.kind === 'queued')
            .map((message) => message.id),
        });
      this.queueNext.set(scope.session_id, snapshot.queue_next);
      for (const entry of snapshot.communications.entries) this.communications.set(entry.id, entry);
      this.communicationBefore.set(scope.session_id, snapshot.communications.before);
    }
    for (const message of snapshot.messages) {
      const previous = this.messages.get(message.id);
      if (previous) {
        const current = new Set(message.parts.map((part) => part.id));
        this.messages.set(message.id, {
          ...previous,
          parts: previous.parts.filter(
            (part) =>
              part.durability === 'confirmed' ||
              current.has(part.id) ||
              [...this.processRanges.values()].some(
                (entry) => entry.watched && entry.range.message_id === message.id && entry.ids.has(part.id),
              ),
          ),
        });
      }
      this.put(message);
    }
  }
  page(sessionId: string, page: ReadPage) {
    switch (page.kind) {
      case 'process':
        if (!this.messages.has(page.range.message_id)) {
          this.releaseRange(sessionId, page.range.range_id);
          break;
        }
        for (const [id, entry] of this.processRanges) {
          if (entry.range.message_id !== page.range.message_id) continue;
          // A new page is authoritative about its endpoint, including a terminal empty page.
          // Reconcile equal edges before sorting so old nulls cannot hide fresh continuations.
          if (entry.range.end === page.range.end) entry.range = { ...entry.range, after: page.range.after };
          if (entry.range.start < page.range.start || entry.range.end > page.range.end) continue;
          this.processRanges.delete(id);
          if (entry.watched) this.releaseRange(entry.sessionId, id);
        }
        this.processRanges.set(page.range.range_id, {
          sessionId,
          range: page.range,
          ids: new Set(page.parts.map((part) => part.id)),
          watched: true,
        });
        this.mergeProcessParts(page.range.message_id, page.parts);
        this.releaseProcesses();
        break;
      case 'history':
        if (this.sessions.get(sessionId)?.selected_branch_id !== page.range.branch_id) return;
        for (const message of page.messages) this.put(message);
        this.putHistory(sessionId, page.range);
        break;
      case 'queue':
        if (this.sessions.get(sessionId)?.selected_branch_id !== page.branch_id) return;
        for (const message of page.messages) this.put(message);
        for (const [id, old] of this.queueRanges) {
          if (
            old.sessionId === sessionId &&
            old.ids.every((id) => page.messages.some((message) => message.id === id))
          ) {
            this.queueRanges.delete(id);
            this.releaseRange(sessionId, id);
          }
        }
        this.queueRanges.set(page.range_id, { sessionId, ids: page.messages.map((message) => message.id) });
        this.queueNext.set(sessionId, page.next);
        break;
      case 'message':
        this.put(page.message);
        this.queueRanges.set(page.range_id, { sessionId, ids: [page.message.id] });
        break;
      case 'communications':
        for (const entry of page.page.entries) this.communications.set(entry.id, entry);
        this.communicationBefore.set(sessionId, page.page.before);
        break;
    }
  }
  private putHistory(sessionId: string, range: HistoryRange) {
    const end = range.start_depth + range.message_ids.length;
    for (const [id, entry] of this.ranges) {
      if (entry.sessionId !== sessionId || entry.range.branch_id !== range.branch_id) continue;
      const old = entry.range;
      if (old.start_depth < range.start_depth || old.start_depth + old.message_ids.length > end) continue;
      this.ranges.delete(id);
      this.releaseRange(sessionId, id);
    }
    this.ranges.set(range.range_id, { sessionId, range });
  }
  before(sessionId: string) {
    return (
      [...this.ranges.values()]
        .filter(
          (entry) =>
            entry.sessionId === sessionId &&
            entry.range.branch_id === this.sessions.get(sessionId)?.selected_branch_id,
        )
        .sort((a, b) => a.range.start_depth - b.range.start_depth)[0]?.range.before ?? null
    );
  }
  gapBefore(sessionId: string, messageId: string): string | null {
    const message = this.messages.get(messageId);
    if (!message?.parent_id) return null;
    const path = new Set(this.history(sessionId).map((entry) => entry.id));
    return path.has(message.parent_id) ? null : message.id;
  }
  invalid: (sessionId: string, messageId: string) => void = () => {};
  apply(change: Change) {
    switch (change.kind) {
      case 'session':
        this.deletedSessions.delete(change.view.id);
        this.sessions.set(change.view.id, change.view);
        break;
      case 'session_deleted':
        this.deleteSession(change.session_id);
        break;
      case 'branch':
        this.branches.set(change.branch.id, change.branch);
        break;
      case 'message_update': {
        const previous = this.messages.get(change.update.message_id);
        if (!previous) break;
        try {
          const next = updateMessage(previous, change.update);
          const present = new Set(next.parts.map((part) => part.id));
          for (const entry of this.processRanges.values())
            if (entry.range.message_id === next.id) {
              for (const id of entry.ids) if (!present.has(id)) entry.ids.delete(id);
              if (entry.watched)
                for (const part of next.parts)
                  if (
                    part.position >= entry.range.start &&
                    (entry.range.after === null || part.position < entry.range.end)
                  ) {
                    entry.ids.add(part.id);
                    if (entry.range.after === null)
                      entry.range.end = Math.max(entry.range.end, part.position + 1);
                  }
            }
          for (const part of previous.parts) if (!present.has(part.id)) this.details?.invalidate(part.id);
          for (const part of next.parts) {
            this.details?.validate(part.id);
            if (part.durability === 'confirmed') this.details?.confirm(part.id);
          }
          this.messages.set(next.id, next);
          if (!this.processHeld(next.id)) this.pruneParts(next.id);
        } catch {
          this.invalid(previous.session_id, previous.id);
        }
        break;
      }
      case 'message_baseline':
        this.put(change.message);
        this.queueRanges.set(change.range_id, {
          sessionId: change.message.session_id,
          ids: [change.message.id],
        });
        break;
      case 'communication':
        this.communications.set(change.preview.id, change.preview);
        break;
    }
  }
  history(sessionId: string) {
    const session = this.sessions.get(sessionId);
    const branch = session && this.branches.get(session.selected_branch_id);
    const result: Message[] = [];
    const seen = new Set<string>();
    let id = branch?.head_message_id;
    while (id && !seen.has(id)) {
      seen.add(id);
      const message = this.messages.get(id);
      if (!message || message.session_id !== sessionId) break;
      result.push(message);
      id = message.parent_id;
    }
    const ordered = new Map<string, number>();
    for (const { sessionId: owner, range } of this.ranges.values())
      if (owner === sessionId && range.branch_id === session?.selected_branch_id)
        range.message_ids.forEach((id, index) => ordered.set(id, range.start_depth + index));
    const path = result.reverse();
    const anchor = path.findIndex((message) => ordered.has(message.id));
    // A cached ancestor belongs before its paged child, not after the newest page.
    // One known depth locates this entire continuous path, including live successors.
    const start = anchor < 0 ? Math.max(-1, ...ordered.values()) + 1 : ordered.get(path[anchor].id)! - anchor;
    path.forEach((message, index) => {
      if (!ordered.has(message.id)) ordered.set(message.id, start + index);
    });
    return [...ordered]
      .sort((a, b) => a[1] - b[1])
      .flatMap(([id]) => {
        const message = this.messages.get(id);
        return message ? [message] : [];
      });
  }
  queued(sessionId: string) {
    const selected = this.sessions.get(sessionId)?.selected_branch_id;
    return [...this.messages.values()]
      .filter((m) => m.session_id === sessionId && m.branch_id === selected && m.queue?.kind === 'queued')
      .sort((a, b) => (BigInt(a.queue_order!) < BigInt(b.queue_order!) ? -1 : 1));
  }
}
export function inputText(input: Input | ResultInput) {
  return input.content.map((p) => (p.kind === 'text' ? p.text : '[图片]')).join('\n');
}
export function inputOf(message: Message): ResultInput {
  const content: ResultInput['content'] = [];
  for (const { body } of message.parts) {
    if (body.kind === 'text') content.push({ kind: 'text', text: body.text });
    else if (body.kind === 'image')
      content.push({ kind: 'image', media_type: body.media_type, url: body.url });
  }
  return { content };
}

export function messageText(message: Message) {
  const part = message.parts.find((part) => part.id === message.overview.copy?.part_id);
  return part?.body.kind === 'text' ? part.body.text : '';
}
