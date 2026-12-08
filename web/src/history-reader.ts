import { createSignal } from 'solid-js';
import type {
  HistoryPage,
  HistoryParams,
  HistoryPosition,
  ItemOverview,
  ItemOverviewsParams,
} from './protocol';
import { historyBatchSize } from './pane-state';
import { rpc, RpcError } from './rpc';
import { facts } from './store';
import { subscriptions } from './subscriptions';

type Target = { branch: string; observation: string; scope: object };
type TurnRefresh = { dirty: boolean; pending: Promise<void> };
type ItemRefresh = { dirty: Set<string>; removed: Set<string>; pending: Promise<void> };
const itemBatchSize = 32;

/** History is read after observing; invalidations arriving during a read start another pass. */
export class HistoryReader {
  private readonly versions = new WeakMap<object, number>();
  private readonly pages = new Map<string, { scope: object; pending: Promise<void> }>();
  private readonly refreshes = new WeakMap<object, Promise<void>>();
  private readonly turnRefreshes = new WeakMap<object, Map<string, TurnRefresh>>();
  private readonly itemRefreshes = new WeakMap<object, Map<string, ItemRefresh>>();
  private readonly removals = new WeakMap<object, Set<string>>();
  private readonly loadedScopes = new WeakSet<object>();
  private readonly errors = new Map<string, Error>();
  private readonly status = createSignal(0);
  constructor(
    private readonly projection = facts,
    private readonly client = rpc,
    private readonly observations = subscriptions,
    private readonly publish: (sessionId: string, source: 'refresh' | 'page') => void = () => {},
    private readonly failed: (error: Error) => void = () => {},
    private readonly publishStructure: (sessionId: string) => void = () => {},
    private readonly publishBody?: (publish: () => void) => void,
  ) {}
  error(sessionId: string) {
    this.status[0]();
    return this.errors.get(sessionId);
  }
  loaded(sessionId: string) {
    const scope = this.projection.existingContent(sessionId)?.sessionScope;
    return !!scope && this.loadedScopes.has(scope);
  }
  private target(sessionId: string) {
    const branch = this.projection.sessions.get(sessionId)?.selected_branch_id;
    const observation = this.observations.identity(sessionId);
    const scope = this.projection.existingContent(sessionId)?.sessionScope;
    return branch && observation && scope ? { branch, observation, scope } : undefined;
  }
  private current(sessionId: string, target: Target) {
    const now = this.target(sessionId);
    return (
      now?.scope === target.scope && now.observation === target.observation && now.branch === target.branch
    );
  }
  private read(sessionId: string, branch: string, position: HistoryPosition, limit = historyBatchSize) {
    return this.client.call<HistoryPage>('session/history', {
      session_id: sessionId,
      branch_id: branch,
      position,
      limit,
    } satisfies HistoryParams);
  }
  async loadPage(
    sessionId: string,
    branch: string,
    position: Extract<HistoryPosition, { kind: 'before' | 'after' }>,
  ): Promise<void> {
    const target = this.target(sessionId);
    if (!target) throw new RpcError('会话观察尚未就绪');
    if (target.branch !== branch) throw new RpcError('分支已变化，请重新读取');
    const version = this.versions.get(target.scope);
    const key = JSON.stringify([
      sessionId,
      branch,
      target.observation,
      version,
      position.kind,
      position.turn_id,
    ]);
    const existing = this.pages.get(key);
    if (existing?.scope === target.scope) return existing.pending;
    const pending = this.read(sessionId, branch, position).then((page) => {
      if (!this.current(sessionId, target)) throw new RpcError('观察或分支已变化');
      if (this.versions.get(target.scope) !== version) throw new RpcError('历史已变化，请重试');
      if (page.range.branch_id !== branch) throw new RpcError('读取响应分支错误');
      this.projection.content(sessionId).installHistory(page);
      this.publish(sessionId, 'page');
    });
    this.pages.set(key, { scope: target.scope, pending });
    try {
      await pending;
    } finally {
      if (this.pages.get(key)?.pending === pending) this.pages.delete(key);
    }
  }
  removeItems(sessionId: string, turnId: string, ids: readonly string[]) {
    const scope = this.projection.existingContent(sessionId)?.sessionScope;
    if (!scope) return;
    const removals = this.removals.get(scope);
    const job = this.itemRefreshes.get(scope)?.get(turnId);
    for (const id of ids) {
      removals?.add(id);
      if (job) {
        job.dirty.delete(id);
        job.removed.add(id);
      }
    }
  }
  invalidateItems(sessionId: string, turnId: string, ids: readonly string[]) {
    const target = this.target(sessionId);
    if (!target) return Promise.resolve();
    let turns = this.itemRefreshes.get(target.scope);
    if (!turns) this.itemRefreshes.set(target.scope, (turns = new Map()));
    const existing = turns.get(turnId);
    if (existing) {
      for (const id of ids) {
        existing.removed.delete(id);
        existing.dirty.add(id);
      }
      return existing.pending;
    }
    const job: ItemRefresh = {
      dirty: new Set(ids),
      removed: new Set(),
      pending: Promise.resolve().then(() => this.refreshItems(sessionId, turnId, target, job)),
    };
    turns.set(turnId, job);
    const active = turns;
    void job.pending.finally(() => active.delete(turnId)).catch(() => {});
    return job.pending;
  }
  private async waitForHistory(scope: object) {
    for (let history = this.refreshes.get(scope); history; history = this.refreshes.get(scope)) await history;
  }
  private async refreshItems(sessionId: string, turnId: string, target: Target, job: ItemRefresh) {
    while (job.dirty.size && this.current(sessionId, target)) {
      await this.waitForHistory(target.scope);
      if (!this.current(sessionId, target)) return;
      const ids = [...job.dirty].slice(0, itemBatchSize);
      for (const id of ids) job.dirty.delete(id);
      if (!ids.length || !this.projection.content(sessionId).wantsItemOverviews(turnId, ids)) continue;
      const version = this.versions.get(target.scope);
      try {
        const items = await this.client.call<ItemOverview[]>('session/itemOverviews', {
          observed_session_id: sessionId,
          session_id: sessionId,
          branch_id: target.branch,
          turn_id: turnId,
          item_ids: ids,
        } satisfies ItemOverviewsParams);
        if (!this.current(sessionId, target)) return;
        if (version !== this.versions.get(target.scope)) {
          for (const id of ids) if (!job.removed.has(id)) job.dirty.add(id);
          continue;
        }
        const wanted = new Set(ids);
        if (items.some((item) => item.turn_id !== turnId || !wanted.delete(item.id)))
          throw new Error('读取响应内容范围错误');
        const fresh = (id: string) => !job.removed.has(id) && !job.dirty.has(id);
        const changed = this.projection.content(sessionId).installItemOverviews(
          items.filter((item) => fresh(item.id)),
          [...wanted].filter(fresh),
          this.publishBody,
        );
        if (changed === 'structure') this.publishStructure(sessionId);
      } catch (error) {
        if (!this.current(sessionId, target)) return;
        if (version !== this.versions.get(target.scope)) {
          for (const id of ids) if (!job.removed.has(id)) job.dirty.add(id);
        } else if (ids.some((id) => !job.removed.has(id) && !job.dirty.has(id))) {
          this.failed(error instanceof Error ? error : new Error(String(error)));
        }
      }
    }
  }
  invalidateTurn(sessionId: string, turnId: string) {
    const target = this.target(sessionId);
    if (!target) return Promise.resolve();
    let turns = this.turnRefreshes.get(target.scope);
    if (!turns) this.turnRefreshes.set(target.scope, (turns = new Map()));
    const existing = turns.get(turnId);
    if (existing) {
      existing.dirty = true;
      return existing.pending;
    }
    const job: TurnRefresh = {
      dirty: true,
      pending: Promise.resolve().then(() => this.refreshTurn(sessionId, turnId, target, job)),
    };
    turns.set(turnId, job);
    const active = turns;
    void job.pending.finally(() => active.delete(turnId)).catch(() => {});
    return job.pending;
  }
  private async refreshTurn(sessionId: string, turnId: string, target: Target, job: TurnRefresh) {
    while (job.dirty && this.current(sessionId, target)) {
      // Initial and structural reads own membership. Do not create a second window.
      await this.waitForHistory(target.scope);
      if (!this.current(sessionId, target) || !this.projection.content(sessionId).hasHistoryTurn(turnId))
        return;
      job.dirty = false;
      const version = this.versions.get(target.scope);
      try {
        const page = await this.read(sessionId, target.branch, { kind: 'anchor', turn_id: turnId }, 1);
        if (!this.current(sessionId, target)) return;
        if (version !== this.versions.get(target.scope)) {
          job.dirty = true;
          continue;
        }
        if (
          page.range.branch_id !== target.branch ||
          page.range.turn_ids.length !== 1 ||
          page.range.turn_ids[0] !== turnId ||
          page.turns.length !== 1 ||
          page.turns[0].id !== turnId ||
          page.turns[0].session_id !== sessionId ||
          page.range.visible_ends.length !== 1
        )
          throw new Error('读取响应执行范围错误');
        if (!this.projection.content(sessionId).hasHistoryTurn(turnId)) return;
        this.projection.content(sessionId).installHistoryTurn(page);
        this.publish(sessionId, 'refresh');
      } catch (error) {
        if (!this.current(sessionId, target)) return;
        if (version !== this.versions.get(target.scope)) job.dirty = true;
        if (!job.dirty) this.failed(error instanceof Error ? error : new Error(String(error)));
      }
    }
  }
  invalidate(sessionId: string) {
    const target = this.target(sessionId);
    if (!target) return Promise.resolve();
    const { scope } = target;
    this.errors.delete(sessionId);
    this.status[1]((v) => v + 1);
    this.versions.set(scope, (this.versions.get(scope) ?? 0) + 1);
    const existing = this.refreshes.get(scope);
    if (existing) return existing;
    const pending = this.refresh(sessionId, target);
    this.refreshes.set(scope, pending);
    void pending
      .finally(() => {
        if (this.refreshes.get(scope) === pending) this.refreshes.delete(scope);
      })
      .catch(() => {});
    return pending;
  }
  private async refresh(sessionId: string, target: Target) {
    const current = () => this.current(sessionId, target);
    const read = (position: HistoryPosition, limit = historyBatchSize) =>
      this.read(sessionId, target.branch, position, limit);
    for (;;) {
      if (!current()) return;
      const version = this.versions.get(target.scope);
      const removals = new Set<string>();
      this.removals.set(target.scope, removals);
      try {
        const old = this.projection.content(sessionId).historyRecovering()
          ? this.projection
              .content(sessionId)
              .history()
              .map((turn) => turn.id)
          : [];
        const latest = await read({ kind: 'latest' });
        if (!current()) return;
        if (version !== this.versions.get(target.scope)) continue;
        let anchor: HistoryPage | undefined;
        if (old.length && !latest.range.turn_ids.some((id) => old.includes(id))) {
          try {
            anchor = await read({ kind: 'anchor', turn_id: old[old.length - 1] });
          } catch (error) {
            if (!(error instanceof RpcError) || error.kind !== 'NotFound') throw error;
          }
          if (!current()) return;
          if (version !== this.versions.get(target.scope)) continue;
        }
        if (latest.range.branch_id !== target.branch || (anchor && anchor.range.branch_id !== target.branch))
          throw new Error('读取响应分支错误');
        if (anchor && !anchor.range.turn_ids.includes(old[old.length - 1])) anchor = undefined;
        if (old.length) {
          const readingTurn = old[old.length - 1];
          if (latest.range.turn_ids.includes(readingTurn) || anchor) {
            this.projection.content(sessionId).acceptHistoryRecovery(readingTurn);
          } else {
            this.projection.content(sessionId).finishHistoryRecovery();
          }
        }
        const install = (page: HistoryPage) =>
          this.projection.content(sessionId).installHistory(
            {
              ...page,
              items: page.items.filter((item) => item.durability === 'confirmed' || !removals.has(item.id)),
            },
            true,
          );
        if (anchor) install(anchor);
        install(latest);
        this.loadedScopes.add(target.scope);
        this.errors.delete(sessionId);
        this.status[1]((v) => v + 1);
        this.publish(sessionId, 'refresh');
        return;
      } catch (error) {
        if (!current()) return;
        if (version !== this.versions.get(target.scope)) continue;
        const failure = error instanceof Error ? error : new Error(String(error));
        this.errors.set(sessionId, failure);
        this.status[1]((v) => v + 1);
        this.publish(sessionId, 'refresh');
        return;
      } finally {
        if (this.removals.get(target.scope) === removals) this.removals.delete(target.scope);
      }
    }
  }
}
