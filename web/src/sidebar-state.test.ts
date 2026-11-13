import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import {
  DEFAULT_SESSION_LIMIT,
  agentExpanded,
  forgetAgent,
  projectCollapsed,
  createSessionLimit,
  setAgentExpanded,
  setProjectCollapsed,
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
    expect(values.size).toBe(0);
  });

  it('persists independent entity preferences and restores them after reload', async () => {
    setProjectCollapsed('/workspace/app', true);
    setAgentExpanded('project', 'agent-1', true);

    vi.resetModules();
    const restored = await import('./sidebar-state');
    expect(restored.projectCollapsed('/workspace/app')).toBe(true);
    expect(restored.agentExpanded('project', 'agent-1')).toBe(true);
    expect(restored.projectCollapsed('/workspace/other')).toBe(false);
    expect(restored.agentExpanded('other-project', 'agent-1')).toBe(false);
    expect(restored.agentExpanded('project', 'agent-2')).toBe(false);
  });

  it('removes saved values when preferences return to their defaults', () => {
    setProjectCollapsed('/workspace/app', true);
    setAgentExpanded('project', 'agent', true);
    expect(values.size).toBe(2);

    setProjectCollapsed('/workspace/app', false);
    setAgentExpanded('project', 'agent', false);
    expect(projectCollapsed('/workspace/app')).toBe(false);
    expect(agentExpanded('project', 'agent')).toBe(false);
    expect(values.size).toBe(0);
  });

  it('ignores invalid collapse and expansion preferences', () => {
    values.set('ash.sidebar.project.%2Fworkspace%2Fapp', 'invalid');
    values.set('ash.sidebar.agent.project.agent', 'true');
    expect(projectCollapsed('/workspace/app')).toBe(false);
    expect(agentExpanded('project', 'agent')).toBe(false);
  });

  it('initially displays six sessions', () => {
    expect(createSessionLimit().limit()).toBe(6);
  });

  it('resets temporary ranges independently and does not restore old stored limits', () => {
    values.set('ash.sidebar.limit.%2Fworkspace%2Fapp', '10028');
    const recent = createSessionLimit(),
      project = createSessionLimit();
    expect(project.limit()).toBe(DEFAULT_SESSION_LIMIT);
    recent.more();
    project.more();
    project.more();
    recent.reset();
    expect(recent.limit()).toBe(DEFAULT_SESSION_LIMIT);
    expect(project.limit()).toBe(DEFAULT_SESSION_LIMIT + 40);
    project.reset();
    expect(project.limit()).toBe(DEFAULT_SESSION_LIMIT);
    expect(createSessionLimit().limit()).toBe(DEFAULT_SESSION_LIMIT);
  });

  it('forgets only the deleted agent and preserves archived and unrelated preferences', () => {
    setProjectCollapsed('/workspace/app', true);
    setAgentExpanded('project', 'deleted', true);
    setAgentExpanded('project', 'archived', true);
    setAgentExpanded('other-project', 'deleted', true);

    forgetAgent('project', 'deleted');
    expect(agentExpanded('project', 'deleted')).toBe(false);
    expect(values.has('ash.sidebar.agent.project.deleted')).toBe(false);
    expect(agentExpanded('project', 'archived')).toBe(true);
    expect(agentExpanded('other-project', 'deleted')).toBe(true);
    expect(projectCollapsed('/workspace/app')).toBe(true);
    expect(values.size).toBe(3);
  });
});
