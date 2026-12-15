import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { visibleSessionIds } from './store';
afterEach(() => vi.unstubAllGlobals());
describe('directory windows', () => {
  it('retains the selected item outside the initial recent window', () => {
    const ids = Array.from({ length: 12 }, (_, n) => String(n));
    expect(visibleSessionIds(ids, 8, '11')).toEqual([...ids.slice(0, 8), '11']);
    expect(visibleSessionIds(ids, 8, 'missing')).toEqual(ids.slice(0, 8));
  });

  it('retains focus only in the list that owns the focused row', () => {
    const ids = Array.from({ length: 12 }, (_, n) => String(n));
    const active = { closest: () => ({ dataset: { session: '11' } }) };
    const ownList = { contains: (node: unknown) => node === active } as HTMLElement;
    const otherList = { contains: () => false } as unknown as HTMLElement;
    vi.stubGlobal('document', { activeElement: active });
    expect(visibleSessionIds(ids, 6, null, ownList)).toEqual([...ids.slice(0, 6), '11']);
    expect(visibleSessionIds(ids, 6, null, otherList)).toEqual(ids.slice(0, 6));
    expect(visibleSessionIds(ids, 6, '10', otherList)).toEqual([...ids.slice(0, 6), '10']);
  });
});
