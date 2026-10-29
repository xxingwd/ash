import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_SESSION_LIMIT,
  agentExpanded,
  forgetAgent,
  projectCollapsed,
  sessionLimit,
  setAgentExpanded,
  setProjectCollapsed,
  setSessionLimit,
} from './sidebar-state';

describe('sidebar preferences', () => {
  let values: Map<string, string>;

  beforeEach(() => {
    values = new Map();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key),
    });
  });
  afterEach(() => vi.unstubAllGlobals());

  it('uses defaults when no preferences are saved', () => {
    expect(projectCollapsed('/workspace/app')).toBe(false);
    expect(agentExpanded('project', 'agent')).toBe(false);
    expect(sessionLimit('/workspace/app')).toBe(DEFAULT_SESSION_LIMIT);
    expect(values.size).toBe(0);
  });

  it('persists independent entity preferences and restores them after reload', async () => {
    setProjectCollapsed('/workspace/app', true);
    setAgentExpanded('project', 'agent-1', true);
    setSessionLimit('/workspace/app', 10028);

    vi.resetModules();
    const restored = await import('./sidebar-state');
    expect(restored.projectCollapsed('/workspace/app')).toBe(true);
    expect(restored.agentExpanded('project', 'agent-1')).toBe(true);
    expect(restored.sessionLimit('/workspace/app')).toBe(10028);
    expect(restored.projectCollapsed('/workspace/other')).toBe(false);
    expect(restored.agentExpanded('other-project', 'agent-1')).toBe(false);
    expect(restored.agentExpanded('project', 'agent-2')).toBe(false);
    expect(restored.sessionLimit('/workspace/other')).toBe(DEFAULT_SESSION_LIMIT);
  });

  it('removes saved values when preferences return to their defaults', () => {
    setProjectCollapsed('/workspace/app', true);
    setAgentExpanded('project', 'agent', true);
    setSessionLimit('/workspace/app', 16);
    expect(values.size).toBe(3);

    setProjectCollapsed('/workspace/app', false);
    setAgentExpanded('project', 'agent', false);
    setSessionLimit('/workspace/app', DEFAULT_SESSION_LIMIT);
    expect(projectCollapsed('/workspace/app')).toBe(false);
    expect(agentExpanded('project', 'agent')).toBe(false);
    expect(sessionLimit('/workspace/app')).toBe(DEFAULT_SESSION_LIMIT);
    expect(values.size).toBe(0);
  });

  it('uses defaults for invalid stored preferences and session limits', () => {
    values.set('ash.sidebar.project.%2Fworkspace%2Fapp', 'invalid');
    values.set('ash.sidebar.agent.project.agent', 'true');
    expect(projectCollapsed('/workspace/app')).toBe(false);
    expect(agentExpanded('project', 'agent')).toBe(false);
    for (const value of ['invalid', '0', '7', '8.5', 'Infinity', '9007199254740992']) {
      values.set('ash.sidebar.limit.%2Fworkspace%2Fapp', value);
      expect(sessionLimit('/workspace/app')).toBe(DEFAULT_SESSION_LIMIT);
    }
    for (const limit of [0, 7, 8.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1]) {
      setSessionLimit('/workspace/app', 16);
      setSessionLimit('/workspace/app', limit);
      expect(sessionLimit('/workspace/app')).toBe(DEFAULT_SESSION_LIMIT);
      expect(values.has('ash.sidebar.limit.%2Fworkspace%2Fapp')).toBe(false);
    }
  });

  it('forgets only the deleted agent and preserves archived and unrelated preferences', () => {
    setProjectCollapsed('/workspace/app', true);
    setSessionLimit('/workspace/app', 16);
    setAgentExpanded('project', 'deleted', true);
    setAgentExpanded('project', 'archived', true);
    setAgentExpanded('other-project', 'deleted', true);

    forgetAgent('project', 'deleted');
    expect(agentExpanded('project', 'deleted')).toBe(false);
    expect(values.has('ash.sidebar.agent.project.deleted')).toBe(false);
    expect(agentExpanded('project', 'archived')).toBe(true);
    expect(agentExpanded('other-project', 'deleted')).toBe(true);
    expect(projectCollapsed('/workspace/app')).toBe(true);
    expect(sessionLimit('/workspace/app')).toBe(16);
    expect(values.size).toBe(4);
  });
});
