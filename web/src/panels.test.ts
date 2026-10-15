import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { inspect } from './inspector';
import { activePanel, closePanel, findPanel, fixedPanels, openPanel, panelList, resetPanels } from './panels';
import { createDetails } from './detail-state';

beforeEach(() => vi.stubGlobal('innerWidth', 1440));
afterEach(() => {
  resetPanels();
  vi.unstubAllGlobals();
});
const file = (path = '/project/a.md', line?: number) => ({
  kind: 'file' as const,
  directory: '/project',
  path,
  line,
});

describe('panel instances', () => {
  it('keeps fixed panels open and opens links as independent browsers', async () => {
    const id = inspect(file())!;
    await Promise.resolve();
    expect(activePanel()).toBe(id);
    closePanel('files');
    expect(panelList()).toHaveLength(4);
    expect(fixedPanels).toHaveLength(3);
    expect(findPanel(id)?.spec).toEqual({
      kind: 'explorer',
      source: { mode: 'bound', directory: '/project', path: '/project/a.md' },
      line: undefined,
    });
  });
  it('reuses relative and absolute file links and updates the requested line', () => {
    const id = inspect(file('a.md', 2))!;
    expect(inspect(file('/project/a.md', 42))).toBe(id);
    expect(panelList()).toHaveLength(4);
    expect(findPanel(id)?.spec).toMatchObject({ line: 42 });
  });
  it('binds independent agent instances to both parent session and agent id', () => {
    const spec = {
      kind: 'agent' as const,
      source: { mode: 'bound' as const, sessionId: 'parent', agentId: 'child', name: 'worker' },
    };
    const id = openPanel(spec)!;
    expect(openPanel({ ...spec, source: { ...spec.source, name: 'renamed' } })).toBe(id);
    expect(openPanel({ ...spec, source: { ...spec.source, sessionId: 'other' } })).not.toBe(id);
    expect(findPanel('info')?.spec).toEqual({ kind: 'agent', source: { mode: 'current' } });
  });
  it('keeps staged diffs and working-tree diffs distinct', () => {
    const target = { kind: 'git' as const, directory: '/project', path: '/project/a.md', staged: false };
    expect(inspect(target)).not.toBe(inspect({ ...target, staged: true }));
  });
  it('closes the active instance and selects a surviving tab', async () => {
    const id = inspect(file())!;
    await Promise.resolve();
    closePanel(id);
    expect(findPanel(id)).toBeUndefined();
    expect(activePanel()).toBe('git');
  });
  it('bounds retained instances without evicting fixed panels', () => {
    for (let i = 0; i < 20; i++) inspect(file(`/project/${i}.txt`));
    expect(panelList()).toHaveLength(11);
    expect(panelList().slice(0, 3)).toEqual(fixedPanels);
    expect(findPanel(inspect(file('/project/19.txt'))!)).toBeDefined();
  });
  it('rejects unsafe and malformed web links', () => {
    inspect({ kind: 'url', url: 'https://example.invalid' });
    inspect({ kind: 'url', url: 'javascript:alert(1)' });
    inspect({ kind: 'url', url: 'invalid' });
    expect(panelList()).toHaveLength(4);
  });
  it('does not share resource selections or histories across browsers', () => {
    const first = createDetails(),
      second = createDetails();
    first.select(file());
    second.select(file('/project/b.md'));
    first.select(file('/project/c.md'));
    expect(second.selected()).toEqual(file('/project/b.md'));
    expect(first.entries()).toHaveLength(2);
    expect(second.entries()).toHaveLength(1);
  });
  it('preserves history objects when reopening a selected resource', () => {
    const state = createDetails();
    state.select(file());
    const original = state.selected();
    state.select(file('/project/b.md'));
    state.select(file());
    expect(state.selected()).toBe(original);
    state.select(file(undefined, 42));
    expect(state.entries()).toHaveLength(2);
    expect(state.selected()).toEqual(file(undefined, 42));
  });
});
