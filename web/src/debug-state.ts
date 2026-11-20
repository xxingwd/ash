import { createSignal } from 'solid-js';
import type { DebugTurn, TurnView } from './protocol';
type DebugIndex = {
  sessionId: string;
  branchId: string | null;
  observation: string;
  instance: string;
  revision: string;
  entries: ReadonlyMap<string, DebugTurn>;
  before: string | null;
};
export function debugTurnMetadata(live: TurnView | undefined, entry: DebugTurn) {
  const fixed = entry.turn;
  const state = live?.state;
  // Turn lifecycle only moves forward. Running observations also include transient usage.
  const stateFromLive =
    state &&
    ((fixed.state.kind === 'pending' && state.kind !== 'pending') ||
      (fixed.state.kind === 'running' && (state.kind === 'running' || state.kind === 'finished')));
  return {
    turn: stateFromLive ? { ...fixed, state } : fixed,
    stats: entry.stats,
    visible_end: entry.visible_end,
    item_count: entry.item_count,
  };
}

/** Only passive reading state survives unmounting the session's workspace. */
export function createDebugState() {
  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set());
  return {
    scope: createSignal<'all' | 'branch'>('all'),
    index: createSignal<DebugIndex>(),
    isExpanded: (key: string) => expanded().has(key),
    expand: (key: string, open: boolean) =>
      setExpanded((previous) => {
        const next = new Set(previous);
        if (open) next.add(key);
        else next.delete(key);
        return next;
      }),
    position: { top: 0 },
  };
}
export type DebugState = ReturnType<typeof createDebugState>;
