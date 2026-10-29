import { createSignal } from 'solid-js';
import { createDetails } from './detail-state';
import type { DirectoryTree } from './workspace-api';

export type GitArea = 'worktree' | 'index' | 'history';

/** Created on first use; no component owners, effects or IO survive a session switch. */
export function createBrowserState() {
  return {
    details: createDetails(),
    ratio: createSignal<number | undefined>(undefined),
    treeVisible: createSignal<boolean | undefined>(undefined),
    trees: createSignal(new Map<string, DirectoryTree>()),
    expanded: createSignal(new Set<string>()),
    area: createSignal<GitArea>('worktree'),
    list: createSignal(false),
    collapsed: createSignal(new Set<string>()),
  };
}
export type BrowserState = ReturnType<typeof createBrowserState>;
