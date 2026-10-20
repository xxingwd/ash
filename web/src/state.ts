import type { Branch, Change, Input, Message, Session, Snapshot } from './protocol';

/** Complete Message upserts replace content, including removed temporary Parts. */
export class Projection {
  readonly sessions = new Map<string, Session>();
  readonly branches = new Map<string, Branch>();
  readonly messages = new Map<string, Message>();
  put(message: Message) {
    const previous = this.messages.get(message.id);
    if (previous?.execution?.kind === 'finished' && message.execution?.kind === 'running') return;
    if (previous?.queue && previous.queue.kind !== 'queued' && message.queue?.kind === 'queued') return;
    if (previous) {
      const parts = new Map(previous.parts.map((p) => [p.id, p]));
      message = {
        ...message,
        parts: message.parts.map((part) => {
          const old = parts.get(part.id);
          return old && JSON.stringify(old.body) === JSON.stringify(part.body) ? old : part;
        }),
      };
    }
    this.messages.set(message.id, message);
  }
  deleteSession(id: string) {
    this.sessions.delete(id);
    for (const [key, message] of this.messages) if (message.session_id === id) this.messages.delete(key);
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
    for (const session of snapshot.sessions) this.sessions.set(session.id, session);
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
    }
    for (const message of snapshot.messages) this.put(message);
  }
  apply(change: Change) {
    switch (change.kind) {
      case 'session':
        this.sessions.set(change.view.id, change.view);
        break;
      case 'session_deleted':
        this.deleteSession(change.session_id);
        break;
      case 'branch':
        this.branches.set(change.branch.id, change.branch);
        break;
      case 'message_upsert':
        this.put(change.message);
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
    return result.reverse();
  }
  queued(sessionId: string) {
    const selected = this.sessions.get(sessionId)?.selected_branch_id;
    return [...this.messages.values()]
      .filter((m) => m.session_id === sessionId && m.branch_id === selected && m.queue?.kind === 'queued')
      .sort((a, b) => (BigInt(a.queue_order!) < BigInt(b.queue_order!) ? -1 : 1));
  }
}
export function inputText(input: Input) {
  return input.content.map((p) => (p.kind === 'text' ? p.text : '[图片]')).join('\n');
}
export function inputOf(message: Message): Input {
  const content: Input['content'] = [];
  for (const { body } of message.parts) {
    if (body.kind === 'text') content.push({ kind: 'text', text: body.text });
    else if (body.kind === 'image')
      content.push({ kind: 'image', media_type: body.media_type, data: body.data });
  }
  return { content };
}
export function messageText(message: Message) {
  for (let index = message.parts.length - 1; index >= 0; index--) {
    const body = message.parts[index].body;
    if (body.kind === 'text') return body.text;
  }
  return '';
}
