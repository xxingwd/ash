import { createComputed, createRoot } from 'solid-js';
import { expect, it, vi } from 'vite-plus/test';
import { bindCatalog } from './session-catalog';
import { bindSession } from './session-client';
import type { CatalogBatch, CatalogSnapshot, SessionSummary, SessionSnapshot } from './session-wire';
import { RpcClient } from './rpc-client';

vi.mock('solid-js', () => vi.importActual('solid-js/dist/solid.js'));

class Connection extends RpcClient {
  epoch = 1;
  receives = new Set<(method: string, params: unknown) => void>();
  requests: { method: string; params: object; reply: (value: unknown) => void }[] = [];
  constructor() {
    super();
    this.instanceId = 'server';
  }
  override identity() {
    return this.epoch;
  }
  override listenNotifications(receive: (method: string, params: unknown) => void) {
    this.receives.add(receive);
    return () => {
      this.receives.delete(receive);
    };
  }
  override call<T>(method: string, params: object, install?: (value: T) => void) {
    return new Promise<T>((resolve, reject) => {
      this.requests.push({
        method,
        params,
        reply: (value) => {
          try {
            install?.(value as T);
            resolve(value as T);
          } catch (error) {
            reject(error);
          }
        },
      });
    });
  }
  notify(method: string, params: unknown) {
    for (const receive of this.receives) receive(method, params);
  }
  catalog(batch: CatalogBatch) {
    this.notify('watch.events', batch);
  }
}

const alpha = { id: 'p1', directory: '/fixture/p1', name: 'First', archived: false };
const beta = { id: 'p2', directory: '/fixture/p2', name: 'Second', archived: false };
const gamma = { id: 'p3', directory: '/fixture/p3', name: 'Third', archived: false };
const date = '2026-12-07T00:00:00Z';
const session = (id: string, project_id: string): SessionSummary => ({
  id,
  project_id,
  parent_id: null,
  root_id: id,
  selected_branch_id: 'branch',
  name: id,
  title: null,
  model: 'fixture/test',
  archived: false,
  created_at: date,
  updated_at: date,
  usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  queued: 0,
  child_count: 0,
  current_step: { id: 'step', body: { kind: 'text', text: 'bounded preview' } },
  status: 'idle',
  active_started_at: null,
  last_result: null,
});
const first = session('first', alpha.id);
const second = session('second', beta.id);
const seed = (): CatalogSnapshot =>
  structuredClone({
    watch_id: 'catalog',
    seq: '0',
    bots: [],
    projects: [alpha, beta, gamma],
    sessions: [first, second],
  });

it('closes an incompatible catalog before installing the snapshot', async () => {
  const rpc = new Connection();
  const catalog = bindCatalog(rpc);
  const opening = catalog.open();
  const { bots: _bots, ...old } = seed();
  rpc.requests[0].reply(old);
  await expect(opening).rejects.toMatchObject({ kind: 'ProtocolMismatch' });
  expect(catalog.snapshot()).toBeUndefined();
  expect(catalog.ready()).toBe(false);
  expect(rpc.requests[1]).toMatchObject({ method: 'watch/close', params: { watch_id: old.watch_id } });
  rpc.requests[1].reply(null);
  catalog.dispose();
});

it('replaces project order and membership atomically with session upserts and removals', async () => {
  const rpc = new Connection();
  const catalog = bindCatalog(rpc);
  const opening = catalog.open();
  rpc.requests[0].reply(seed());
  await opening;
  const prior = catalog.snapshot()!;
  const priorRows = catalog.sessions();
  createRoot((dispose) => {
    try {
      const observations: unknown[] = [];
      createComputed(() => {
        const current = catalog.snapshot()!;
        observations.push([current.projects.map(({ id }) => id), catalog.sessions().map(({ id }) => id)]);
      });
      rpc.catalog({
        watch_id: 'catalog',
        seq: '1',
        events: [
          { type: 'projects.updated', projects: structuredClone([beta, alpha]) },
          { type: 'sessions.updated', removed: [first.id], sessions: structuredClone([second]) },
        ],
      });
      expect(observations).toEqual([
        [
          ['p1', 'p2', 'p3'],
          ['first', 'second'],
        ],
        [['p2', 'p1'], ['second']],
      ]);
      const current = catalog.snapshot()!;
      expect(current.projects[0]).toBe(prior.projects[1]);
      expect(current.projects[1]).toBe(prior.projects[0]);
      const currentRows = catalog.sessions();
      expect(currentRows[0]).toBe(priorRows[1]);
      rpc.catalog({
        watch_id: 'catalog',
        seq: '2',
        events: [
          {
            type: 'sessions.updated',
            removed: [],
            sessions: [{ ...second, usage: { ...second.usage, input_tokens: 5 } }],
          },
        ],
      });
      expect(catalog.snapshot()?.projects).toBe(current.projects);
      expect(catalog.sessions()[0]).not.toBe(currentRows[0]);
      expect(catalog.sessions()[0].usage.input_tokens).toBe(5);
    } finally {
      dispose();
      catalog.dispose();
    }
  });
});

it('catalog removal leaves the detail watch intact and reconnect fences scope and old replies', async () => {
  const rpc = new Connection();
  const catalog = bindCatalog(rpc);
  const detail = bindSession(rpc, { session_id: first.id, branch_id: first.selected_branch_id });
  const opening = catalog.open();
  rpc.requests[0].reply(seed());
  await opening;
  const detailOpening = detail.open();
  const snapshot: SessionSnapshot = {
    watch_id: 'detail',
    seq: '0',
    live_items: [],
    state: {
      session: first,
      revision: '1',
      members: [],
      tasks: [],
      history_head: null,
      tail_closed: true,
      queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
      execution_id: null,
      held_input_ids: [],
      retry: null,
    },
  };
  rpc.requests[1].reply(snapshot);
  await detailOpening;
  const priorDetail = detail.state();
  rpc.catalog({
    watch_id: 'catalog',
    seq: '1',
    events: [
      { type: 'projects.updated', projects: [beta, gamma] },
      { type: 'sessions.updated', removed: [first.id], sessions: [] },
    ],
  });
  expect(detail.ready()).toBe(true);
  expect(detail.state()).toBe(priorDetail);
  const prior = catalog.snapshot()!;
  const priorRows = catalog.sessions();
  rpc.notify('watch.events', {
    watch_id: 'detail',
    seq: '1',
    events: [{ type: 'tail.updated', closed: false }],
  });
  expect(detail.state()?.tail_closed).toBe(false);
  expect(catalog.snapshot()).toBe(prior);

  rpc.epoch++;
  const stale = catalog.open();
  rpc.epoch++;
  const reopened = catalog.open();
  expect(catalog.open()).toBe(reopened);
  expect(rpc.requests.slice(2).map(({ method, params }) => [method, params])).toEqual([
    ['watch/open', { kind: 'catalog' }],
    ['watch/open', { kind: 'catalog' }],
  ]);
  rpc.requests[3].reply({
    ...seed(),
    watch_id: 'new-catalog',
    projects: [structuredClone(beta)],
    sessions: [structuredClone(second)],
  });
  await reopened;
  const fresh = catalog.snapshot()!;
  expect(fresh.projects[0]).toBe(prior.projects[0]);
  expect(catalog.sessions()).toBe(priorRows);
  rpc.requests[2].reply(seed());
  await stale;
  rpc.catalog({ watch_id: 'catalog', seq: '2', events: [{ type: 'projects.updated', projects: [] }] });
  expect(catalog.ready()).toBe(true);
  expect(catalog.snapshot()).toBe(fresh);
  catalog.dispose();
  detail.dispose();
});

it('indexes the final session per batch and reports changes only for existing rows', async () => {
  const rpc = new Connection();
  const changed = vi.fn();
  const catalog = bindCatalog(rpc, changed);
  const opening = catalog.open();
  rpc.requests[0].reply(seed());
  await opening;
  const old = catalog.session(first.id);
  const edited = { ...first, selected_branch_id: 'edited' };
  rpc.catalog({
    watch_id: 'catalog',
    seq: '1',
    events: [
      { type: 'sessions.updated', removed: [second.id], sessions: [{ ...first, name: 'transient' }] },
      { type: 'sessions.updated', removed: [], sessions: [edited, session('new', alpha.id)] },
    ],
  });
  expect(changed.mock.calls).toEqual([[old, edited]]);
  expect(catalog.session(first.id)).toBe(catalog.sessions()[0]);
  expect(catalog.session(second.id)).toBeUndefined();
  rpc.catalog({
    watch_id: 'catalog',
    seq: '2',
    events: [{ type: 'sessions.updated', removed: [], sessions: [structuredClone(edited)] }],
  });
  expect(catalog.session(first.id)).toBe(edited);
  expect(changed).toHaveBeenCalledTimes(1);
  catalog.dispose();
});

it('updates summaries without reordering until membership or ordering changes', async () => {
  const rpc = new Connection();
  const catalog = bindCatalog(rpc);
  const opening = catalog.open();
  rpc.requests[0].reply(seed());
  await opening;
  createRoot((dispose) => {
    try {
      const seen: string[][] = [];
      createComputed(() => seen.push(catalog.directory().roots.map((row) => row.id)));
      const update = (seq: string, row: SessionSummary) =>
        rpc.catalog({
          watch_id: 'catalog',
          seq,
          events: [{ type: 'sessions.updated', removed: [], sessions: [row] }],
        });
      const renamed = { ...second, title: 'Edited' };
      update('1', renamed);
      expect(catalog.session(second.id)?.title).toBe('Edited');
      expect(seen).toEqual([['first', 'second']]);
      update('2', { ...renamed, status: 'running' });
      expect(seen.at(-1)).toEqual(['second', 'first']);
      update('3', { ...renamed, parent_id: first.id });
      expect(catalog.directory().children.get(first.id)).toEqual([second.id]);
      expect(seen.at(-1)).toEqual(['first']);
      update('4', { ...renamed, archived: true });
      expect(catalog.directory().children.size).toBe(0);
      rpc.instanceId = 'other';
      rpc.epoch++;
      expect(catalog.session(first.id)).toBeUndefined();
      expect(catalog.sessions()).toEqual([]);
      expect(catalog.directory().roots).toEqual([]);
    } finally {
      dispose();
      catalog.dispose();
    }
  });
});

it('invalidates only the changed row and the views that use its changed fields', async () => {
  const rpc = new Connection();
  const catalog = bindCatalog(rpc);
  const opening = catalog.open();
  rpc.requests[0].reply(seed());
  await opening;
  createRoot((dispose) => {
    try {
      const seen: (SessionSummary | undefined)[] = [];
      const other = vi.fn();
      const labels = vi.fn();
      const board = vi.fn();
      createComputed(() => seen.push(catalog.session(first.id)));
      createComputed(() => other(catalog.session(second.id)));
      createComputed(() => labels(catalog.sessionLabels()));
      createComputed(() => board(catalog.boardSessions()));
      let seq = 0;
      const send = (row?: SessionSummary) =>
        rpc.catalog({
          watch_id: 'catalog',
          seq: String(++seq),
          events: [
            {
              type: 'sessions.updated',
              removed: row ? [] : [first.id],
              sessions: row ? [structuredClone(row)] : [],
            },
          ],
        });
      const used = { ...first, usage: { ...first.usage, input_tokens: 7 } };
      send(used);
      expect(seen).toEqual([first, used]);
      expect(board).toHaveBeenCalledTimes(1);
      expect(labels).toHaveBeenCalledTimes(1);
      send({ ...used, current_step: null });
      expect(board).toHaveBeenCalledTimes(2);
      expect(labels).toHaveBeenCalledTimes(1);
      send({ ...used, title: 'Edited' });
      expect(board).toHaveBeenCalledTimes(3);
      expect(labels).toHaveBeenCalledTimes(2);
      send();
      expect(seen.at(-1)).toBeUndefined();
      send(first);
      expect(seen.at(-1)).toEqual(first);
      expect(other).toHaveBeenCalledTimes(1);
      rpc.instanceId = 'other';
      rpc.epoch++;
      expect(catalog.sessionLabels()).toEqual([]);
      expect(catalog.boardSessions()).toEqual([]);
      const next = { ...first, title: 'From another instance' };
      void catalog.open();
      seq = 0;
      rpc.requests[1].reply({ ...seed(), sessions: [next] });
      expect(seen.at(-1)).toEqual(next);
      expect(other).toHaveBeenLastCalledWith(undefined);
      send({ ...next, name: 'Reconnected' });
      expect(seen.at(-1)?.name).toBe('Reconnected');
    } finally {
      dispose();
      catalog.dispose();
    }
  });
});
