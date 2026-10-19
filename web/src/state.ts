import type { Change, Entry, Preview, Session, Snapshot, Turn, Input, Processing } from './protocol';

function sameProcessing(a: Processing, b: Processing) {
  switch (a.kind) {
    case 'pending':
      return b.kind === 'pending';
    case 'turn':
      return b.kind === 'turn' && a.turn_id === b.turn_id && a.history_seq === b.history_seq;
    case 'consumed_by':
      return b.kind === 'consumed_by' && a.entry_id === b.entry_id && a.tool_call_id === b.tool_call_id;
  }
}
/** Committed facts are normalized by identity. Drafts and previews have separate lifetimes. */
export class Projection {
  readonly sessions = new Map<string, Session>();
  readonly entries = new Map<string, Entry>();
  readonly turns = new Map<string, Turn>();
  readonly previews = new Map<string, Preview>();
  put(entry: Entry) {
    const previous = this.entries.get(entry.id);
    if (previous === entry || (previous?.discarded_at && !entry.discarded_at)) return;
    if (
      previous?.body.kind === 'input' &&
      entry.body.kind === 'input' &&
      previous.body.processing.kind !== 'pending' &&
      entry.body.processing.kind === 'pending'
    ) {
      entry = { ...entry, body: { ...entry.body, processing: previous.body.processing } };
    }
    // Entry content is immutable; snapshots only change withdrawal and input processing.
    if (
      previous &&
      previous.discarded_at === entry.discarded_at &&
      previous.body.kind === entry.body.kind &&
      (previous.body.kind !== 'input' ||
        (entry.body.kind === 'input' && sameProcessing(previous.body.processing, entry.body.processing)))
    )
      return;
    this.entries.set(entry.id, entry);
  }
  deleteSession(id: string) {
    this.sessions.delete(id);
    for (const [key, entry] of this.entries) if (entry.session_id === id) this.entries.delete(key);
    for (const [key, turn] of this.turns) if (turn.session_id === id) this.turns.delete(key);
    for (const [key, preview] of this.previews) if (preview.session_id === id) this.previews.delete(key);
  }
  install(snapshot: Snapshot) {
    const scope = snapshot.scope;
    if (scope.kind === 'project') {
      const present = new Set(snapshot.sessions.map((session) => session.id));
      for (const session of this.sessions.values())
        if (session.project_id === scope.project_id && !present.has(session.id))
          this.deleteSession(session.id);
    }
    if (scope.kind === 'session') {
      for (const [id, preview] of this.previews)
        if (preview.session_id === scope.session_id) this.previews.delete(id);
    }
    for (const session of snapshot.sessions) this.sessions.set(session.id, session);
    for (const entry of snapshot.entries) this.put(entry);
    for (const turn of snapshot.turns) this.turns.set(turn.id, turn);
    for (const preview of snapshot.previews) this.previews.set(preview.entry_id, preview);
  }
  apply(change: Change) {
    switch (change.kind) {
      case 'session':
        this.sessions.set(change.view.id, change.view);
        break;
      case 'session_deleted':
        this.deleteSession(change.session_id);
        break;
      case 'entry':
        this.put(change.entry);
        this.previews.delete(change.entry.id);
        break;
      case 'turn':
        this.turns.set(change.turn.id, change.turn);
        for (const [id, preview] of this.previews)
          if (preview.turn_id === change.turn.id) this.previews.delete(id);
        break;
      case 'preview':
        if (!this.entries.has(change.preview.entry_id) && !this.turns.get(change.preview.turn_id)?.result)
          this.previews.set(change.preview.entry_id, change.preview);
        break;
    }
  }
}
export function inputText(input: Input) {
  return input.content.map((part) => (part.kind === 'text' ? part.text : '[图片]')).join('\n');
}
export function historySeq(entry: Entry): bigint | null {
  const body = entry.body;
  return body.kind === 'input'
    ? body.processing.kind === 'turn'
      ? BigInt(body.processing.history_seq)
      : null
    : BigInt(body.history_seq);
}
export function isPendingUserInput(entry: Entry) {
  const body = entry.body;
  return body.kind === 'input' && body.source.kind === 'user' && body.processing.kind === 'pending';
}
export function orderedEntries(entries: Iterable<Entry>, session: string) {
  return [...entries]
    .filter((entry) => entry.session_id === session && !entry.discarded_at)
    .sort((a, b) => {
      const x = historySeq(a),
        y = historySeq(b);
      if (x !== null && y !== null) return x < y ? -1 : x > y ? 1 : 0;
      if (x !== null) return -1;
      if (y !== null) return 1;
      const q = (e: Entry) => (e.body.kind === 'input' ? BigInt(e.body.queue_order) : 0n);
      return q(a) < q(b) ? -1 : 1;
    });
}
