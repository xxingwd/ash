import { createSignal } from 'solid-js';
import { readPreference, writePreference } from './preferences';

const PREFIX = 'ash.sidebar.';
export const DEFAULT_SESSION_LIMIT = 6;

const projectKey = (directory: string) => `${PREFIX}project.${encodeURIComponent(directory)}`;
export function projectCollapsed(directory: string) {
  return readPreference(projectKey(directory)) === '1';
}

export function setProjectCollapsed(directory: string, collapsed: boolean) {
  writePreference(projectKey(directory), collapsed ? '1' : null);
}

/** Expanded ranges belong to the current opening, not browser preferences. */
export function createSessionLimit() {
  const [limit, setLimit] = createSignal(DEFAULT_SESSION_LIMIT);
  return {
    limit,
    more: () => setLimit((value) => value + 20),
    reset: () => setLimit(DEFAULT_SESSION_LIMIT),
  };
}
