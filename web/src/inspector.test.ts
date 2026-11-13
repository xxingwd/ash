import { describe, expect, it, vi } from 'vite-plus/test';
import { inspect } from './inspector';
import { createWorkspace } from './panels';

vi.mock('./layout', () => ({ revealRight: vi.fn() }));

const edit = (path: string) => ({ kind: 'edit' as const, directory: '/workspace', path, edits: [] });

describe('resource selection', () => {
  it('cancels older async selections across cards but isolates workspaces', () => {
    const workspace = createWorkspace(() => 'session', '/workspace');
    const other = createWorkspace(() => 'other', '/workspace');
    const a = workspace.beginInspection();
    const independent = other.beginInspection();
    const b = workspace.beginInspection();
    expect(a.aborted).toBe(true);
    expect(independent.aborted).toBe(false);
    expect(b.aborted).toBe(false);
    expect(inspect(workspace, edit('b.txt'))).toBeTruthy();
    expect(workspace.panels().at(-1)?.spec).toEqual({ kind: 'diff', target: edit('b.txt') });
  });

  it('invalidates an async resource when selecting an existing tab', () => {
    const workspace = createWorkspace(() => 'session', '/workspace');
    const pending = workspace.beginInspection();
    workspace.select('files');
    expect(pending.aborted).toBe(true);
    expect(workspace.active()).toBe('files');
  });

  it.each([
    { kind: 'file' as const, directory: '/workspace', path: 'file.txt' },
    { kind: 'url' as const, url: 'https://example.invalid/' },
  ])('synchronous $kind selections invalidate an earlier async resource', (target) => {
    const workspace = createWorkspace(() => 'session', '/workspace');
    const pending = workspace.beginInspection();
    inspect(workspace, target);
    expect(pending.aborted).toBe(true);
    expect(workspace.panels().some((panel) => panel.spec.kind === 'diff')).toBe(false);
  });
});
