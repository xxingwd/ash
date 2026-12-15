import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { inspect } from './inspector';
import { createWorkspace, type Workspace } from './panels';
import { createDetails } from './detail-state';

let workspace: Workspace;
beforeEach(() => {
  vi.stubGlobal('innerWidth', 1440);
  workspace = createWorkspace(() => 'session', '/project');
});
afterEach(() => {
  vi.unstubAllGlobals();
});
const file = (path = '/project/a.md', line?: number) => ({
  kind: 'file' as const,
  directory: '/project',
  path,
  line,
});

describe('panel instances', () => {
  it('keeps the fixed information tab for a project draft without opening legacy resource tabs', () => {
    let session: string | null = null;
    const rail = createWorkspace(() => session);
    const info = rail.find('info');
    expect(rail.panels().map(({ id }) => id)).toEqual(['info']);
    expect(rail.active()).toBe('info');
    expect(info?.spec).toMatchObject({ sessionId: null });
    session = 'created';
    rail.close('info');
    expect(rail.find('info')).toBe(info);
    expect(info?.spec).toMatchObject({ sessionId: 'created' });
  });
  it('exposes resource tabs and previews only for the authorized workspace', () => {
    const limited = createWorkspace(() => 'session');
    const trusted = createWorkspace(() => 'session', '/project');
    expect(limited.panels().map(({ id }) => id)).toEqual(['info']);
    expect(trusted.panels().map(({ id }) => id)).toEqual(['info', 'files', 'git']);
    expect(inspect(limited, file())).toBeUndefined();
    expect(inspect(limited, { kind: 'url', url: 'https://example.invalid' })).toBeUndefined();
    expect(limited.open({ kind: 'agent', sessionId: 'other', name: 'Other' })).toBeDefined();
    expect(inspect(trusted, { ...file(), directory: '/other' })).toBeUndefined();
    expect(inspect(trusted, file())).toBeDefined();
  });
  it('keeps fixed panels open and opens links as independent browsers', async () => {
    const id = inspect(workspace, file())!;
    await Promise.resolve();
    expect(workspace.active()).toBe(id);
    workspace.close('files');
    expect(workspace.panels()).toHaveLength(4);
    expect(workspace.panels().filter((panel) => panel.fixed)).toHaveLength(3);
    expect(workspace.find(id)?.spec).toEqual({
      kind: 'explorer',
      directory: '/project',
      path: '/project/a.md',
      line: undefined,
    });
  });
  it('reuses relative and absolute file links and updates the requested line', () => {
    const id = inspect(workspace, file('a.md', 2))!;
    expect(inspect(workspace, file('/project/a.md', 42))).toBe(id);
    expect(workspace.panels()).toHaveLength(4);
    expect(workspace.find(id)?.spec).toMatchObject({ line: 42 });
  });
  it('binds independent agent instances to explicit session ids', () => {
    const spec = {
      kind: 'agent' as const,
      sessionId: 'child',
      name: 'worker',
    };
    const id = workspace.open(spec)!;
    expect(workspace.open({ ...spec, name: 'renamed' })).toBe(id);
    expect(workspace.open({ ...spec, sessionId: 'other' })).not.toBe(id);
    expect(workspace.find('info')?.spec).toEqual({ kind: 'agent', sessionId: 'session', name: '信息' });
  });
  it('keys commit diffs by hash and keeps them out of change diffs', () => {
    const target = { kind: 'commit' as const, directory: '/project', hash: 'abc1234', subject: 'first' };
    const other = inspect(workspace, { ...target, hash: 'def5678' });
    expect(other).not.toBe(inspect(workspace, target));
    const state = createDetails();
    state.select(target);
    const original = state.selected();
    state.select({ ...target, subject: 'renamed' });
    expect(state.selected()).toBe(original);
    expect(state.hash()).toBe('abc1234');
    expect(state.path()).toBeUndefined();
  });
  it('clears retained commit diffs when leaving history', () => {
    const state = createDetails();
    state.select({ kind: 'commit', directory: '/project', hash: 'abc1234', subject: 'first' });
    state.select(file());
    state.clear();
    expect(state.entries()).toEqual([]);
    expect(state.selected()).toBeUndefined();
  });
  it('keeps staged diffs and working-tree diffs distinct', () => {
    const target = { kind: 'git' as const, directory: '/project', path: '/project/a.md', staged: false };
    expect(inspect(workspace, target)).not.toBe(inspect(workspace, { ...target, staged: true }));
  });
  it('closes the active instance and selects a surviving tab', async () => {
    const id = inspect(workspace, file())!;
    await Promise.resolve();
    workspace.close(id);
    expect(workspace.find(id)).toBeUndefined();
    expect(workspace.active()).toBe('git');
  });
  it('bounds retained instances without evicting fixed panels', () => {
    for (let i = 0; i < 20; i++) inspect(workspace, file(`/project/${i}.txt`));
    expect(workspace.panels().filter((panel) => !panel.fixed)).toHaveLength(8);
    expect(
      workspace
        .panels()
        .filter((panel) => panel.fixed)
        .map((panel) => panel.id),
    ).toEqual(['info', 'files', 'git']);
    expect(workspace.find(inspect(workspace, file('/project/19.txt'))!)).toBeDefined();
  });
  it('rejects unsafe and malformed web links', () => {
    inspect(workspace, { kind: 'url', url: 'https://example.invalid' });
    inspect(workspace, { kind: 'url', url: 'javascript:alert(1)' });
    inspect(workspace, { kind: 'url', url: 'invalid' });
    expect(workspace.panels()).toHaveLength(4);
  });
  it('isolates targets, active tabs and panel lifetime between sessions', async () => {
    const other = createWorkspace(() => 'other', '/other');
    const id = inspect(workspace, file())!;
    await Promise.resolve();
    expect(other.panels()).toHaveLength(3);
    expect(other.active()).toBe('info');
    expect(other.find('files')?.spec).toEqual({ kind: 'explorer', directory: '/other' });
    other.close(id);
    expect(workspace.find(id)).toBeDefined();
    expect(workspace.active()).toBe(id);
  });
  it('does not share resource selections or histories across browsers', () => {
    const first = createDetails(),
      second = createDetails();
    first.select(file());
    first.view(first.selected()!).ready[1](true);
    second.select(file('/project/b.md'));
    first.select(file('/project/c.md'));
    expect(second.selected()).toEqual(file('/project/b.md'));
    expect(first.entries()).toHaveLength(2);
    expect(second.entries()).toHaveLength(1);
  });
  it('preserves history objects when reopening a selected resource', () => {
    const state = createDetails();
    state.select(file());
    const original = state.selected()!;
    state.view(original).ready[1](true);
    state.select(file('/project/b.md'));
    state.view(state.selected()!).ready[1](true);
    state.select(file());
    expect(state.selected()).toBe(original);
    state.select(file(undefined, 42));
    expect(state.entries()).toHaveLength(2);
    expect(state.selected()).toEqual(file(undefined, 42));
  });
  it('preserves resource reading state when reopening at another line', () => {
    const details = createDetails();
    const target = file(undefined, 2);
    details.select(target);
    const view = details.view(target);
    view.reading[1](false);
    view.scroll.top = 300;
    details.select(file(undefined, 42));
    expect(details.view(details.selected()!)).toBe(view);
    expect(details.view(details.selected()!).scroll.top).toBe(300);
  });
});
