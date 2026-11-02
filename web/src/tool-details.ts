import { createSignal } from 'solid-js';
import { rpc, RpcError, type RpcClient } from './rpc';
import type { Json, PartDurability, ToolResult, ToolInputResponse, ToolResultResponse } from './protocol';

export type DetailState<T = ToolResult> =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'loaded'; content: T; durability: PartDurability }
  | { kind: 'failed'; error: string };
type Identity = { session_id: string; message_id: string; part_id: string };
type ReadContent = { 'session/toolResult': ToolResult; 'session/toolInput': Json };
type ReadMethod = keyof ReadContent;
type Entry = {
  id: Identity;
  method: ReadMethod;
  state: ReturnType<typeof createSignal<DetailState<ToolResult | Json>>>;
  users: number;
  confirmed: boolean;
  bytes: number;
  touched: number;
  generation: number;
  valid: ReturnType<typeof createSignal<boolean>>;
};

/** Shared across panes. Disclosure owns demand; confirmation does not download the result again. */
export class ToolDetails {
  private entries = new Map<string, Entry>();
  private running = 0;
  private generation = 0;
  private readonly status = createSignal(0);
  version = () => this.status[0]();
  private validated = new Set<string>();
  constructor(
    private client: RpcClient,
    private byteLimit = 32 * 1024 * 1024,
  ) {}
  validate(partId: string) {
    if (this.validated.has(partId)) return;
    this.validated.add(partId);
    for (const entry of this.entries.values()) if (entry.id.part_id === partId) entry.valid[1](true);
    this.pump();
  }
  forget(partId: string) {
    this.validated.delete(partId);
    for (const entry of this.entries.values()) if (entry.id.part_id === partId) entry.valid[1](false);
  }
  retainResult(id: Identity) {
    return this.retain(id, 'session/toolResult');
  }
  retainInput(id: Identity) {
    return this.retain(id, 'session/toolInput');
  }
  private retain<M extends ReadMethod>(id: Identity, method: M) {
    const key = `${method}/${this.client.instanceId}/${id.session_id}/${id.message_id}/${id.part_id}`;
    let entry = this.entries.get(key);
    if (!entry) {
      entry = {
        id,
        method,
        state: createSignal<DetailState<ToolResult | Json>>({ kind: 'idle' }),
        valid: createSignal(this.validated.has(id.part_id)),
        users: 0,
        confirmed: false,
        bytes: 0,
        touched: 0,
        generation: this.generation,
      };
      this.entries.set(key, entry);
    }
    const current = entry;
    current.users++;
    current.touched = performance.now();
    this.pump();
    let released = false;
    return {
      // The method is part of the cache key and determines the cached content type.
      state: (): DetailState<ReadContent[M]> => {
        return (current.valid[0]() ? current.state[0]() : { kind: 'idle' }) as DetailState<ReadContent[M]>;
      },
      retry: () => {
        current.state[1]({ kind: 'idle' });
        this.pump();
      },
      release: () => {
        if (released) return;
        released = true;
        current.users--;
        this.evict();
      },
    };
  }
  confirm(partId: string) {
    for (const entry of this.entries.values())
      if (entry.id.part_id === partId) {
        entry.confirmed = true;
        const state = entry.state[0]();
        if (state.kind === 'loaded' && state.durability === 'temporary')
          entry.state[1]({ ...state, durability: 'confirmed' });
      }
  }
  invalidate(partId: string) {
    this.validated.delete(partId);
    for (const [key, entry] of this.entries)
      if (entry.id.part_id === partId) {
        entry.generation = -1;
        entry.state[1]({ kind: 'failed', error: '这次工具详情已撤销' });
        this.entries.delete(key);
      }
  }
  reset(instanceChanged = false) {
    this.generation++;
    this.validated.clear();
    for (const [key, entry] of this.entries) {
      entry.valid[1](false);
      const state = entry.state[0]();
      if (instanceChanged || state.kind !== 'loaded' || state.durability === 'temporary') {
        entry.generation = -1;
        entry.state[1]({ kind: 'failed', error: '连接已变化，请重试' });
        this.entries.delete(key);
      } else entry.generation = this.generation;
    }
    this.status[1]((value) => value + 1);
  }
  private pump() {
    for (const entry of this.entries.values()) {
      if (this.running >= 4) break;
      if (
        !this.client.connected ||
        !this.validated.has(entry.id.part_id) ||
        !entry.users ||
        entry.state[0]().kind !== 'idle'
      )
        continue;
      this.running++;
      entry.state[1]({ kind: 'loading' });
      const generation = entry.generation;
      void this.client
        .call<ToolInputResponse | ToolResultResponse>(entry.method, entry.id)
        .then((response) => {
          if (generation !== entry.generation) return;
          if (response.kind === 'not_ready') throw new RpcError('详情尚不可读', 'NotReady');
          if (response.part_id !== entry.id.part_id) throw new RpcError('工具详情归属不符', 'Conflict');
          entry.confirmed ||= response.durability === 'confirmed';
          const bytes = JSON.stringify(response.content).length * 2;
          this.evict(bytes);
          if ([...this.entries.values()].reduce((sum, entry) => sum + entry.bytes, bytes) > this.byteLimit)
            throw new RpcError('已打开的工具详情超过缓存容量，请先收起其他详情', 'Overloaded');
          entry.bytes = bytes;
          entry.state[1]({
            kind: 'loaded',
            content: response.content,
            durability: entry.confirmed ? 'confirmed' : 'temporary',
          });
        })
        .catch((error) => {
          if (generation === entry.generation)
            entry.state[1]({ kind: 'failed', error: String(error instanceof Error ? error.message : error) });
        })
        .finally(() => {
          this.running--;
          this.evict();
          this.pump();
        });
    }
  }
  private evict(reserve = 0) {
    let bytes = [...this.entries.values()].reduce((total, entry) => total + entry.bytes, reserve);
    const unused = [...this.entries]
      .filter(([, entry]) => !entry.users && entry.state[0]().kind !== 'loading')
      .sort((a, b) => a[1].touched - b[1].touched);
    for (const [key, entry] of unused) {
      if (bytes <= this.byteLimit && this.entries.size <= 256) break;
      this.entries.delete(key);
      bytes -= entry.bytes;
    }
  }
}
export const toolDetails = new ToolDetails(rpc);
