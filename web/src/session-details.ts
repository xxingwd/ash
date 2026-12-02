import { createSignal } from 'solid-js';
import type { ItemDetail } from './protocol';

type Entry = { debug: boolean; value: ItemDetail; fresh: boolean };
const inactiveLimit = 8;
const key = (branch: string | null, item: string, debug: boolean) => JSON.stringify([branch, item, debug]);

export class SessionDetails {
  private readonly entries = new Map<string, Entry>();
  private readonly readers = new Map<string, number>();
  private readonly changed = createSignal(0);

  get(branch: string | null, item: string, debug = false) {
    this.changed[0]();
    return this.entries.get(key(branch, item, debug))?.value;
  }

  fresh(branch: string | null, item: string, debug = false) {
    const entry = this.entries.get(key(branch, item, debug));
    return entry?.fresh ? entry.value : undefined;
  }

  retain(branch: string | null, item: string, debug = false) {
    const id = key(branch, item, debug);
    this.readers.set(id, (this.readers.get(id) ?? 0) + 1);
    let held = true;
    return () => {
      if (!held) return;
      held = false;
      const remaining = (this.readers.get(id) ?? 1) - 1;
      if (remaining) {
        this.readers.set(id, remaining);
      } else {
        this.readers.delete(id);
        if (this.entries.get(id)?.value.durability === 'temporary') {
          this.entries.delete(id);
          this.publish();
        }
        this.trim();
      }
    };
  }

  put(branch: string | null, detail: ItemDetail, debug = false) {
    const id = key(branch, detail.id, debug);
    const previous = this.entries.get(id);
    // A persisted body is immutable. Queue promotion can still change its Turn and position.
    if (previous?.value.durability === 'confirmed') {
      if (detail.durability !== 'confirmed') return previous.value;
      if (detail.turn_id === previous.value.turn_id && detail.position === previous.value.position) {
        previous.fresh = true;
        return previous.value;
      }
    }
    this.entries.delete(id);
    this.entries.set(id, { debug, value: detail, fresh: true });
    this.trim();
    this.publish();
    return detail;
  }

  invalidate(item: string) {
    for (const entry of this.entries.values())
      if (!entry.debug && entry.value.id === item) entry.fresh = false;
  }

  dropItem(item: string) {
    this.drop((entry) => entry.value.id === item);
  }

  disconnect() {
    for (const entry of this.entries.values()) if (!entry.debug) entry.fresh = false;
    this.drop((entry) => entry.value.durability === 'temporary');
  }

  clear() {
    this.entries.clear();
    this.publish();
  }

  private drop(match: (entry: Entry) => boolean) {
    let removed = false;
    for (const [id, entry] of this.entries) if (match(entry)) removed = this.entries.delete(id) || removed;
    if (removed) this.publish();
  }

  private trim() {
    const inactive = [...this.entries.keys()].filter((id) => !this.readers.has(id));
    if (inactive.length <= inactiveLimit) return;
    for (const id of inactive.slice(0, -inactiveLimit)) this.entries.delete(id);
    this.publish();
  }

  private publish() {
    this.changed[1]((version) => version + 1);
  }
}
