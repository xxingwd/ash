import { createSignal } from 'solid-js';
import type { DebugMessage } from './protocol';

export type DebugIndex = {
  sessionId: string;
  branchId: string | null;
  observation: string;
  instance: string;
  revision: string;
  entries: ReadonlyMap<string, DebugMessage>;
  before: string | null;
};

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
