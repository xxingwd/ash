import { describe, expect, it } from 'vite-plus/test';
import { changedTree, flattenTree } from './file-tree';

describe('changed file tree', () => {
  it('keeps files with shared names in separate directories and sorts directories first', () => {
    const tree = changedTree(['src/lib/a.ts', 'src/a.ts', 'README.md', 'src/lib/b.ts']);
    const rows = flattenTree('', (path) => tree.children.get(path) ?? [], new Set(tree.directories));
    expect(rows.map((row) => [row.path, row.depth])).toEqual([
      ['src', 0],
      ['src/lib', 1],
      ['src/lib/a.ts', 2],
      ['src/lib/b.ts', 2],
      ['src/a.ts', 1],
      ['README.md', 0],
    ]);
  });
  it('collapses one branch without losing its files or another branches expansion', () => {
    const tree = changedTree(['src/lib/a.ts', 'tests/a.ts']);
    const expanded = new Set(['src', 'tests']);
    const rows = () => flattenTree('', (path) => tree.children.get(path) ?? [], expanded);
    expect(rows().map((row) => row.path)).toEqual(['src', 'src/lib', 'tests', 'tests/a.ts']);
    expanded.add('src/lib');
    expect(rows().map((row) => row.path)).toContain('src/lib/a.ts');
  });
  it('preserves backslashes, whitespace and non-ASCII names from Git on Unix', () => {
    const tree = changedTree(['src/中文 file.ts', 'literal\\name.txt']);
    const rows = flattenTree('', (path) => tree.children.get(path) ?? [], new Set(tree.directories));
    expect(rows.map((row) => row.path)).toEqual(['src', 'src/中文 file.ts', 'literal\\name.txt']);
  });
});
