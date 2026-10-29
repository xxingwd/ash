import { readPreference, writePreference } from './preferences';

const PREFIX = 'ash.sidebar.';
export const DEFAULT_SESSION_LIMIT = 8;

const projectKey = (directory: string) => `${PREFIX}project.${encodeURIComponent(directory)}`;
const limitKey = (directory: string) => `${PREFIX}limit.${encodeURIComponent(directory)}`;
const agentKey = (projectId: string, id: string) =>
  `${PREFIX}agent.${encodeURIComponent(projectId)}.${encodeURIComponent(id)}`;

export function projectCollapsed(directory: string) {
  return readPreference(projectKey(directory)) === '1';
}

export function setProjectCollapsed(directory: string, collapsed: boolean) {
  writePreference(projectKey(directory), collapsed ? '1' : null);
}

export function agentExpanded(projectId: string, id: string) {
  return readPreference(agentKey(projectId, id)) === '1';
}

export function setAgentExpanded(projectId: string, id: string, expanded: boolean) {
  writePreference(agentKey(projectId, id), expanded ? '1' : null);
}

export function sessionLimit(directory: string) {
  const value = Number(readPreference(limitKey(directory)));
  return Number.isSafeInteger(value) && value >= DEFAULT_SESSION_LIMIT ? value : DEFAULT_SESSION_LIMIT;
}

export function setSessionLimit(directory: string, limit: number) {
  writePreference(
    limitKey(directory),
    Number.isSafeInteger(limit) && limit > DEFAULT_SESSION_LIMIT ? String(limit) : null,
  );
}

/** Remove only the deleted agent's preference; archived agents keep theirs. */
export function forgetAgent(projectId: string, id: string) {
  writePreference(agentKey(projectId, id), null);
}
