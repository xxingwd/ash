import { describe, expect, it } from 'vitest';
import type { Message, Part } from './protocol';
import type { ToolCall } from './tool-display';
import { displayPath, displayUrl, editChanges, previewTool, readGroups, readRange } from './tool-display';
const read = (id: string, path = `${id}.rs`): ToolCall => ({
  id,
  name: 'read',
  arguments: { path },
  result: { kind: 'ok', text: '', attachments: [], messages: [] },
});
const item = (call: ToolCall): Part => ({
  id: call.id,
  body: {
    kind: 'tool',
    call_id: call.id,
    name: call.name,
    progress: { kind: 'finished', input: call.arguments, result: call.result },
  },
});
const message = (id: string, parts: Part[]): Message => ({
  id,
  session_id: 's',
  branch_id: 'b',
  parent_id: null,
  role: 'assistant',
  kind: 'normal',
  parts,
  queue: null,
  queue_order: null,
  execution: null,
  source: null,
  reply_to: null,
  created_at: '',
});
describe('read aggregation', () => {
  it('groups adjacent reads inside an execution, retaining repeated paths and failures', () => {
    const first = read('a', 'same.rs'),
      second = read('b', 'same.rs'),
      failed: ToolCall = { ...read('c'), result: { kind: 'error', error: 'missing' } };
    const groups = readGroups([message('1', [item(first), item(second), item(failed)])]);
    expect(groups.get('a')).toEqual([first, second, failed]);
    expect(groups.get('b')).toEqual([]);
    expect(groups.get('c')).toEqual([]);
  });
  it('breaks groups at visible content and separate executions', () => {
    const a = read('a'),
      b = read('b');
    const boundaries: Part[] = [
      { id: 'text', body: { kind: 'text', text: 'Next step' } },
      { id: 'thought', body: { kind: 'reasoning', text: 'Thinking', elapsed_seconds: 1 } },
      item({ ...read('shell'), name: 'bash' }),
      { id: 'summary', body: { kind: 'summary', text: 'Context', covered_through: 'earlier' } },
    ];
    for (const boundary of boundaries)
      expect(readGroups([message('1', [item(a), boundary, item(b)])]).get('b')).toEqual([b]);
    expect(readGroups([message('1', [item(a)]), message('2', [item(b)])]).get('b')).toEqual([b]);
  });
});

describe('tool path labels', () => {
  const directory = '/home/user/ash';

  it('shows nested workspace files relative to the working directory', () => {
    expect(displayPath('/home/user/ash/src/main.rs', directory)).toBe('src/main.rs');
    expect(displayPath('./src/main.rs', `${directory}/`)).toBe('src/main.rs');
    expect(displayPath('src/../README.md', directory)).toBe('README.md');
    expect(displayPath(directory, directory)).toBe('.');
  });

  it('shows outside paths as absolute, including sibling directories with a shared prefix', () => {
    expect(displayPath('/home/user/ash-other/main.rs', directory)).toBe('/home/user/ash-other/main.rs');
    expect(displayPath('../notes.md', directory)).toBe('/home/user/notes.md');
    expect(displayPath('/home/user/ash/../notes.md', directory)).toBe('/home/user/notes.md');
    expect(displayPath('../../../../notes.md', directory)).toBe('/notes.md');
  });

  it('preserves literal Unicode and URL characters and handles root or missing context', () => {
    expect(displayPath('/home/user/ash/文档/a%20b?#.md', directory)).toBe('文档/a%20b?#.md');
    expect(displayPath('/etc/hosts', '/')).toBe('etc/hosts');
    expect(displayPath('/tmp/a.txt')).toBe('/tmp/a.txt');
    expect(displayPath('../a.txt')).toBe('../a.txt');
    expect(displayPath('', directory)).toBe('');
  });
});

describe('edit line counts', () => {
  it('sums replacements without counting their unchanged context', () => {
    expect(
      editChanges([
        { oldText: 'before\nold\nafter\n', newText: 'before\nnew\nextra\nafter\n' },
        { oldText: 'removed\n', newText: '' },
      ]),
    ).toEqual({ deletions: 2, additions: 2 });
  });

  it('counts inserted and removed blank lines without inventing trailing lines', () => {
    expect(editChanges([{ oldText: '', newText: 'first\n\nlast\n' }])).toEqual({
      deletions: 0,
      additions: 3,
    });
    expect(editChanges([{ oldText: 'first\n\nlast', newText: '' }])).toEqual({ deletions: 3, additions: 0 });
  });

  it('handles unchanged text, CRLF lines and missing final newlines', () => {
    expect(editChanges([])).toEqual({ deletions: 0, additions: 0 });
    expect(editChanges([{ oldText: 'same\n', newText: 'same\n' }])).toEqual({ deletions: 0, additions: 0 });
    expect(editChanges([{ oldText: 'same\r\nold', newText: 'same\r\nnew' }])).toEqual({
      deletions: 1,
      additions: 1,
    });
    expect(editChanges([{ oldText: 'last', newText: 'last\n' }])).toEqual({ deletions: 1, additions: 1 });
  });
});

describe('tool previews', () => {
  it('displays encoded Unicode without changing URL delimiters, spaces or malformed escapes', () => {
    expect(displayUrl('https://example.org/%E4%B8%AD%E6%96%87?q=%E6%B5%8B%E8%AF%95%2F%26%20')).toBe(
      'https://example.org/中文?q=测试%2F%26%20',
    );
    expect(displayUrl('https://example.org/中文/%E4%B8%AD/%FF/%E4%B8')).toBe(
      'https://example.org/中文/中/%FF/%E4%B8',
    );
  });
  it('shows requested line ranges and uses the first line for a limit without an offset', () => {
    expect(readRange({ ...read('a'), arguments: { offset: 12, limit: 4 } })).toBe(':12–15');
    expect(readRange({ ...read('a'), arguments: { limit: 4 } })).toBe(':1–4');
    expect(readRange(read('a'))).toBe('');
  });

  it('accepts incomplete live payloads without treating arrays as argument maps', () => {
    expect(previewTool({ name: 'bash', arguments: { command: 'pwd' } })).toEqual({
      name: 'bash',
      arguments: { command: 'pwd' },
    });
    expect(previewTool({ truncated: true }).name).toBe('工具执行');
    expect(previewTool(null).arguments).toEqual({ value: null });
  });
});
