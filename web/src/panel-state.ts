import { createSignal } from 'solid-js';
import { createDetails } from './detail-state';
import type { DirectoryTree } from './workspace-api';

/** Created on first use; no component owners, effects or IO survive a session switch. */
export function createBrowserState() {
  return {
    details: createDetails(),
    ratio: createSignal<number | undefined>(undefined),
    treeVisible: createSignal<boolean | undefined>(undefined),
    trees: createSignal(new Map<string, DirectoryTree>()),
    expanded: createSignal(new Set<string>()),
    area: createSignal('worktree'),
    list: createSignal(false),
    collapsed: createSignal(new Set<string>()),
  };
}
export type BrowserState = ReturnType<typeof createBrowserState>;
