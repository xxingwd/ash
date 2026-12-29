import { describe, expect, it } from 'vite-plus/test';
import { createDetails } from './detail-state';
import type { PreviewTarget } from './resource-target';

const file = (path: string, line?: number): PreviewTarget => ({
  kind: 'file',
  directory: '/project',
  path,
  ...(line === undefined ? {} : { line }),
});

describe('retained resource owners', () => {
  it('keeps the same pending owner when selecting the same target repeatedly', () => {
    const details = createDetails();
    details.select(file('a.txt'));
    const target = details.selected()!;
    const view = details.view(target);
    details.select(file('a.txt'));
    expect(details.entries()).toEqual([target]);
    expect(details.selected()).toBe(target);
    expect(details.view(details.selected()!)).toBe(view);
  });
  it('removes obsolete pending entries so their mounted request owners clean up', () => {
    const details = createDetails();
    details.select(file('slow.txt'));
    const slow = details.selected()!;
    details.view(slow);
    details.select(file('next.txt'));
    expect(details.entries()).not.toContain(slow);
    expect(details.entries()).toHaveLength(1);
    expect(details.path()).toBe('next.txt');
  });
  it('retains ready content and its view while the next target is pending', () => {
    const details = createDetails();
    details.select(file('ready.txt'));
    const ready = details.selected()!;
    const view = details.view(ready);
    view.ready[1](true);
    view.scroll.top = 140;
    details.select(file('slow.txt'));
    expect(details.entries()).toContain(ready);
    expect(details.view(ready)).toBe(view);
    expect(details.view(ready).scroll.top).toBe(140);
    details.select(file('ready.txt'));
    expect(details.entries()).toEqual([ready]);
    expect(details.selected()).toBe(ready);
  });
  it('preserves the same file view and reading position when only the requested line changes', () => {
    const details = createDetails();
    details.select(file('a.txt', 1));
    const target = details.selected()!;
    const view = details.view(target);
    view.ready[1](true);
    view.reading[1](false);
    view.scroll.top = 80;
    details.select(file('a.txt', 42));
    expect(details.entries()).toEqual([target]);
    expect(details.selected()).toBe(target);
    expect(details.view(details.selected()!)).toBe(view);
    expect(view.line[0]()).toBe(42);
    expect(view.reading[0]()).toBe(false);
    expect(view.scroll.top).toBe(80);
  });
  it('opens explicit lines in source mode and plain links in reading mode', () => {
    const details = createDetails();
    details.select(file('文档.md', 110));
    const view = details.view(details.selected()!);
    expect(view.reading[0]()).toBe(false);
    details.select(file('文档.md'));
    expect(view.reading[0]()).toBe(true);
    expect(view.line[0]()).toBeUndefined();
    details.select(file('文档.md', 42));
    expect(view.reading[0]()).toBe(false);
    expect(view.line[0]()).toBe(42);
  });
  it('does not reuse a file viewer for the same path in another directory', () => {
    const details = createDetails();
    const first = file('note.txt');
    const second = { ...first, directory: '/another-project' };
    details.select(first);
    const firstView = details.view(first);
    firstView.ready[1](true);
    firstView.scroll.top = 140;
    details.select(second);
    expect(details.selected()).toBe(second);
    expect(details.view(second).scroll.top).toBe(0);
    expect(details.view(first)).toBe(firstView);
  });
  it('clears ready and pending owners so every mounted resource can unmount', () => {
    const details = createDetails();
    details.select(file('ready.txt'));
    details.view(details.selected()!).ready[1](true);
    details.select(file('slow.txt'));
    expect(details.entries()).toHaveLength(2);
    details.clear();
    expect(details.entries()).toEqual([]);
    expect(details.selected()).toBeUndefined();
  });
});
