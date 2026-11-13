import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';

describe('board filter preferences', () => {
  beforeEach(() => vi.resetModules());
  afterEach(() => vi.unstubAllGlobals());

  it.each([null, 'null', '{', '{}', '{"showChildren":"true"}', '{"showChildren":1}'])(
    'keeps child Agents hidden without an explicit saved true value: %s',
    async (saved) => {
      vi.stubGlobal('localStorage', { getItem: () => saved });
      const { boardFilters } = await import('./pane-state');
      expect(boardFilters()).toEqual({ projectId: null, query: '', status: 'all', showChildren: false });
    },
  );

  it('restores the saved filters and persists later changes', async () => {
    const saved = { projectId: 'p', query: 'worker', status: 'running', showChildren: true };
    let stored = JSON.stringify(saved);
    const setItem = vi.fn((_key: string, value: string) => {
      stored = value;
    });
    vi.stubGlobal('localStorage', { getItem: () => stored, setItem });
    const { boardFilters, saveBoardFilters } = await import('./pane-state');
    expect(boardFilters()).toEqual(saved);
    const next = { ...boardFilters(), showChildren: false };
    saveBoardFilters(next);
    expect(boardFilters()).toEqual(next);
    expect(setItem).toHaveBeenCalledWith('ash.board.filters', JSON.stringify(next));
  });

  it('keeps all filter changes usable when browser storage is unavailable', async () => {
    const denied = () => {
      throw new Error('Storage unavailable');
    };
    vi.stubGlobal('localStorage', { getItem: denied, setItem: denied });
    const { boardFilters, saveBoardFilters } = await import('./pane-state');
    expect(boardFilters().showChildren).toBe(false);
    saveBoardFilters({ ...boardFilters(), showChildren: true });
    saveBoardFilters({ ...boardFilters(), query: 'worker', status: 'running', projectId: 'p' });
    expect(boardFilters()).toEqual({
      projectId: 'p',
      query: 'worker',
      status: 'running',
      showChildren: true,
    });
  });
});
