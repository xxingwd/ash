import { describe, expect, it } from 'vitest';
import {
  changeCounts,
  displayUrl,
  editDiff,
  groupEntries,
  parseGlob,
  parseGrep,
  shortPath,
} from './tool-preview';
import type { Item } from './types';

describe('tool previews', () => {
  it('shortens reads and strips web credentials', () => {
    expect(shortPath('/home/user/work/ash/crates/ash-tui/src/inline.rs')).toBe('inline.rs');
    expect(displayUrl('https://user:secret@example.com/docs?q=token#section')).toBe(
      'https://example.com/docs',
    );
  });

  it('counts only changed edit lines', () => {
    expect(changeCounts([{ oldText: 'keep\nold\n', newText: 'keep\nnew\nextra\n' }])).toEqual({
      added: 2,
      removed: 1,
    });
  });

  it('parses grep and glob results into navigable records', () => {
    expect(parseGrep('Found 1 matching lines\n\nsrc/main.rs:\n  Line 4: fn main() {\n')).toEqual({
      summary: 'Found 1 matching lines',
      matches: [{ path: 'src/main.rs', line: 4, text: 'fn main() {' }],
    });
    expect(parseGlob('Found 2 files\na.rs\nb.rs\n')).toEqual({
      summary: 'Found 2 files',
      paths: ['a.rs', 'b.rs'],
    });
    expect(parseGrep('malformed')).toBeNull();
  });

  it('shows an edit as a line diff and aggregates consecutive reads', () => {
    expect(editDiff([{ oldText: 'keep\nold\n', newText: 'keep\nnew\n' }])).toEqual([
      { kind: 'context', text: 'keep' },
      { kind: 'remove', text: 'old' },
      { kind: 'add', text: 'new' },
    ]);
    const read = (id: string, path: string): { key: string; item: Item } => ({
      key: id,
      item: { ToolCall: { id, name: 'read', arguments: { path }, result: { Ok: 'text' } } },
    });
    const text = (id: string): { key: string; item: Item } => ({ key: id, item: { Text: id } });
    expect(
      groupEntries([read('a', 'a.rs'), read('b', 'b.rs'), text('c'), read('d', 'd.rs')]).map(
        (segment) => segment.id,
      ),
    ).toEqual(['group:a', 'c', 'd']);
  });
});
