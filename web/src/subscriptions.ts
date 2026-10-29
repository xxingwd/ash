import { createSignal } from 'solid-js';
import { rpc, type RpcClient } from './rpc';
import type { Change, Scope, Snapshot } from './protocol';

type Observation = { scope: Scope; users: number; id?: string; pending?: Promise<void> };
/** The controller and bound panels share scopes and restore the same desired observations. */
export class Subscriptions {
  private readonly desired = new Map<string, Observation>();
  private generation = 0;
  private readonly status = createSignal(0);
  private publish() {
    this.status[1]((version) => version + 1);
  }
  isReady(scope: Scope) {
    this.status[0]();
    return !!this.desired.get(JSON.stringify(scope))?.id;
  }
  install: (snapshot: Snapshot) => void = () => {};
  change: (event: Change) => void = () => {};
  constructor(private readonly client: RpcClient) {}
  retain(scope: Scope) {
    const key = JSON.stringify(scope);
    let observation = this.desired.get(key);
    if (!observation) {
      observation = { scope, users: 0 };
      this.desired.set(key, observation);
    }
    observation.users++;
    const current = observation;
    let released = false;
    const owner = this;
    return {
      get ready() {
        return released ? Promise.resolve() : owner.ensure(key, current);
      },
      release: () => {
        if (released) return;
        released = true;
        if (--current.users) return;
        if (this.desired.get(key) === current) this.desired.delete(key);
        this.publish();
        if (current.id && this.client.connected) void this.client.unsubscribe(current.id).catch(() => {});
      },
    };
  }
  forgetSession(id: string) {
    const key = JSON.stringify({ kind: 'session', session_id: id });
    const observation = this.desired.get(key);
    this.desired.delete(key);
    this.publish();
    if (observation?.id && this.client.connected)
      void this.client.unsubscribe(observation.id).catch(() => {});
  }
  reset() {
    this.generation++;
    for (const observation of this.desired.values()) {
      observation.id = undefined;
      observation.pending = undefined;
    }
    this.publish();
  }
  async restore() {
    const ordered = [...this.desired].sort(
      (a, b) => Number(a[1].scope.kind === 'session') - Number(b[1].scope.kind === 'session'),
    );
    for (const [key, observation] of ordered)
      if (this.desired.get(key) === observation) await this.ensure(key, observation);
  }
  private ensure(key: string, observation: Observation): Promise<void> {
    if (!this.client.connected || this.desired.get(key) !== observation || observation.id)
      return Promise.resolve();
    if (observation.pending) return observation.pending;
    const generation = this.generation;
    const valid = () => generation === this.generation && this.desired.get(key) === observation;
    observation.pending = this.client
      .subscribe(
        observation.scope,
        (snapshot) => {
          if (valid()) this.install(snapshot);
        },
        (event) => {
          if (valid()) this.change(event);
        },
      )
      .then((id) => {
        if (valid()) {
          observation.id = id;
          this.publish();
        } else if (generation === this.generation && this.client.connected)
          void this.client.unsubscribe(id).catch(() => {});
      })
      .finally(() => {
        if (valid()) observation.pending = undefined;
      });
    return observation.pending;
  }
}
export const subscriptions = new Subscriptions(rpc);
