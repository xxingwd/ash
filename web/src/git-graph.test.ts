import { describe, expect, it } from 'vite-plus/test';
import { commitGraph, graphWidth, laneX } from './git-graph';
import type { GitCommit } from './workspace-api';

const commit = (hash: string, parents: string[] = []): GitCommit => ({
  hash,
  parents,
  author: 'Fixture',
  committed_at: 0,
  subject: hash,
  refs: [],
});

describe('commit graph', () => {
  it('keeps a linear history in one lane', () => {
    const graph = commitGraph([commit('c3', ['c2']), commit('c2', ['c1']), commit('c1', [])]);
    expect(graph.lanes).toBe(1);
    expect(graph.rows.map((row) => row.lane)).toEqual([0, 0, 0]);
    expect(graph.rows.map((row) => row.parents)).toEqual([[0], [0], []]);
    expect(graph.rows[2].after).toEqual([null]);
  });
  it('opens a second lane for a merge parent and closes it at the ancestor', () => {
    const graph = commitGraph([
      commit('merge', ['main', 'side']),
      commit('main', ['root']),
      commit('side', ['root']),
      commit('root'),
    ]);
    expect(graph.lanes).toBe(2);
    expect(graph.rows.map((row) => row.lane)).toEqual([0, 0, 1, 0]);
    expect(graph.rows.map((row) => row.parents)).toEqual([[0, 1], [0], [0], []]);
    expect(graph.rows[1].before).toEqual(['main', 'side']);
    expect(graph.rows[2].before).toEqual(['root', 'side']);
    expect(graph.rows[2].after).toEqual(['root', null]);
    expect(graph.rows[3].before).toEqual(['root', null]);
  });
  it('reuses a freed lane for an unrelated branch', () => {
    const graph = commitGraph([
      commit('first', ['first-root']),
      commit('first-root'),
      commit('second', ['second-root']),
      commit('second-root'),
    ]);
    expect(graph.rows.map((row) => row.lane)).toEqual([0, 0, 0, 0]);
    expect(graph.rows[1].after).toEqual([null]);
    expect(graph.rows[2].before).toEqual([null]);
  });
  it('keeps every row the same width as lanes appear', () => {
    const graph = commitGraph([
      commit('merge', ['main', 'side']),
      commit('main', ['root']),
      commit('side', ['root']),
      commit('root'),
    ]);
    expect(graph.rows.every((row) => row.before.length === graph.lanes)).toBe(true);
    expect(graph.rows.every((row) => row.after.length === graph.lanes)).toBe(true);
  });
  it('handles an empty history', () => {
    expect(commitGraph([])).toEqual({ rows: [], lanes: 1 });
  });
});

describe('graph geometry', () => {
  it('centers lanes inside the column and compresses large graphs', () => {
    expect(graphWidth(1)).toBe(20);
    expect(laneX(0, 1)).toBe(10);
    expect(graphWidth(12)).toBe(152);
    expect(graphWidth(30)).toBe(152);
    expect(laneX(0, 30)).toBeLessThan(laneX(29, 30));
    expect(laneX(29, 30)).toBeLessThan(graphWidth(30));
  });
});
