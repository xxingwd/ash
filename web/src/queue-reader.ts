import type { QueuePage, QueueParams } from './protocol';
import { rpc } from './rpc';
import { facts, queue } from './store';
import { subscriptions } from './subscriptions';

/** Direct pages are fixed facts, invalidated by queue_changed rather than server leases. */
export class QueueReader {
  private readonly versions = new WeakMap<object, number>();
  private readonly refreshes = new WeakMap<object, Promise<void>>();
  private readonly reads = new Map<string, Promise<QueuePage>>();
  private readonly scopes = new WeakMap<object, number>();
  private serial = 0;
  constructor(
    private readonly projection = facts,
    private readonly client = rpc,
    private readonly observations = subscriptions,
    private readonly publish = () => queue.publish(),
  ) {}
  private async read(
    sessionId: string,
    branchId: string,
    after: string | null,
    version: number,
    target: { observation: string; scope: object },
  ) {
    let scope = this.scopes.get(target.scope);
    if (scope === undefined) this.scopes.set(target.scope, (scope = ++this.serial));
    const key = JSON.stringify([sessionId, branchId, after, version, target.observation, scope]);
    let pending = this.reads.get(key);
    if (!pending) {
      pending = this.client.call<QueuePage>('session/queue', {
        session_id: sessionId,
        branch_id: branchId,
        after,
      } satisfies QueueParams);
      this.reads.set(key, pending);
      void pending
        .finally(() => {
          if (this.reads.get(key) === pending) this.reads.delete(key);
        })
        .catch(() => {});
    }
    return pending;
  }
  private target(sessionId: string, branchId: string) {
    const observation = this.observations.identity(sessionId);
    const scope = this.projection.existingContent(sessionId)?.sessionScope;
    return observation && scope && this.projection.sessions.get(sessionId)?.selected_branch_id === branchId
      ? { observation, scope }
      : undefined;
  }
  private current(
    sessionId: string,
    branchId: string,
    target: { observation: string; scope: object },
    version: number,
  ) {
    const now = this.target(sessionId, branchId);
    return (
      now?.observation === target.observation &&
      now.scope === target.scope &&
      (this.versions.get(target.scope) ?? 0) === version
    );
  }
  async load(sessionId: string, branchId: string) {
    const initial = this.target(sessionId, branchId);
    if (!initial) return;
    await this.refreshes.get(initial.scope);
    const target = this.target(sessionId, branchId);
    if (!target || target.scope !== initial.scope || target.observation !== initial.observation) return;
    const cursor = this.projection.content(sessionId).queueNext();
    if (!cursor) return;
    const version = this.versions.get(target.scope) ?? 0;
    let page: QueuePage;
    try {
      page = await this.read(sessionId, branchId, cursor, version, target);
    } catch (error) {
      if (!this.current(sessionId, branchId, target, version)) return;
      throw error;
    }
    if (!this.current(sessionId, branchId, target, version)) return;
    if (page.branch_id !== branchId || page.after !== cursor) throw new Error('队列响应范围错误');
    this.projection.content(sessionId).installQueuePages([page]);
    this.publish();
  }
  invalidate(sessionId: string) {
    const branchId = this.projection.sessions.get(sessionId)?.selected_branch_id;
    const target = branchId && this.target(sessionId, branchId);
    if (!target) return Promise.resolve();
    const scope = target.scope;
    this.versions.set(scope, (this.versions.get(scope) ?? 0) + 1);
    const existing = this.refreshes.get(scope);
    if (existing) return existing;
    const refresh = this.refresh(sessionId, scope);
    this.refreshes.set(scope, refresh);
    void refresh
      .finally(() => {
        if (this.refreshes.get(scope) === refresh) this.refreshes.delete(scope);
      })
      .catch(() => {});
    return refresh;
  }
  private async refresh(sessionId: string, scope: object) {
    for (;;) {
      const branchId = this.projection.sessions.get(sessionId)?.selected_branch_id;
      const target = branchId && this.target(sessionId, branchId);
      if (!branchId || !target || target.scope !== scope) return;
      const version = this.versions.get(scope)!;
      const loaded = this.projection.content(sessionId).queueCursors(branchId);
      const cursors = loaded.length ? loaded : [null];
      let pages: QueuePage[];
      try {
        pages = await Promise.all(
          cursors.map((after) => this.read(sessionId, branchId, after, version, target)),
        );
      } catch (error) {
        if (!this.current(sessionId, branchId, target, version)) {
          if (
            this.target(sessionId, branchId)?.scope === target.scope &&
            this.versions.get(scope) !== version
          )
            continue;
          return;
        }
        throw error;
      }
      if (!this.current(sessionId, branchId, target, version)) {
        if (this.target(sessionId, branchId)?.scope === target.scope && this.versions.get(scope) !== version)
          continue;
        return;
      }
      if (pages.some((page, index) => page.branch_id !== branchId || page.after !== cursors[index]))
        throw new Error('队列响应范围错误');
      this.projection.content(sessionId).installQueuePages(pages);
      this.publish();
      return;
    }
  }
}
export const queueReader = new QueueReader();
