import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import {
  DEFAULT_SESSION_LIMIT,
  projectCollapsed,
  createSessionLimit,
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
    expect(values.size).toBe(0);
  });

  it('persists independent project preferences and restores them after reload', async () => {
    setProjectCollapsed('/workspace/app', true);

    vi.resetModules();
    const restored = await import('./sidebar-state');
    expect(restored.projectCollapsed('/workspace/app')).toBe(true);
    expect(restored.projectCollapsed('/workspace/other')).toBe(false);
  });

  it('removes saved values when preferences return to their defaults', () => {
    setProjectCollapsed('/workspace/app', true);
    expect(values.size).toBe(1);

    setProjectCollapsed('/workspace/app', false);
    expect(projectCollapsed('/workspace/app')).toBe(false);
    expect(values.size).toBe(0);
  });

  it('ignores invalid collapse preferences', () => {
    values.set('ash.sidebar.project.%2Fworkspace%2Fapp', 'invalid');
    expect(projectCollapsed('/workspace/app')).toBe(false);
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
});
