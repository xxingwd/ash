import { describe, expect, it } from 'vitest';
import type { Json, Message, Part } from './protocol';
import type { ToolCall } from './tool-display';
import {
  displayPath,
  displayToolName,
  displayUrl,
  editChanges,
  headerLabel,
  readGroups,
  readRange,
  toolOutputText,
  toolOf,
} from './tool-display';
const read = (id: string, path = `${id}.rs`): ToolCall => ({
  id,
  name: 'read',
  arguments: { path },
  inputText: JSON.stringify({ path }, null, 2),
  result: { kind: 'ok', text: '', attachments: [], messages: [] },
});
const item = (call: ToolCall): Part => ({
  id: call.id,
  body: {
    kind: 'tool',
    call_id: call.id,
    name: call.name,
    progress: { kind: 'finished', input: call.arguments, result: call.result! },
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
describe('preparing tool input', () => {
  const preparing = (input_text: string): Part => ({
    id: 'tool-part',
    body: {
      kind: 'tool',
      call_id: 'call',
      name: 'bash',
      progress: { kind: 'preparing', input_text },
    },
  });

  it('shows the complete arguments before execution starts', () => {
    const part = preparing('{ "command": "cargo test", "cwd": "web" }');
    const call = toolOf(part)!;
    expect(headerLabel(call)?.text).toBe('cargo test');
    expect(call.inputText).toBe('{ "command": "cargo test", "cwd": "web" }');
    expect(toolOf(part)).toBe(call);
    expect(call.result).toBeUndefined();
  });

  it.each(['{ "command": "unfinished', '', 'null', '[]', '"text"', '42'])(
    'retains raw input %j without inventing a summary',
    (raw) => {
      const call = toolOf(preparing(raw))!;
      expect(headerLabel(call)).toBeUndefined();
      expect(call.inputText).toBe(raw);
    },
  );

  it('uses structured input after execution starts', () => {
    const part = preparing('unused');
    if (part.body.kind !== 'tool') throw new Error('Expected tool');
    part.body.progress = { kind: 'running', input: { command: 'cargo test' } };
    const call = toolOf(part)!;
    expect(headerLabel(call)?.text).toBe('cargo test');
    expect(call.inputText).toBe('{\n  "command": "cargo test"\n}');
    expect(call.result).toBeUndefined();
  });

  it.each(([null, [], ['value'], 'text', 42, true] satisfies Json[]).map((input) => [input] as const))(
    'retains non-object input %j through running and finished states',
    (input) => {
      for (const kind of ['running', 'finished'] as const) {
        const part = preparing('unused');
        if (part.body.kind !== 'tool') throw new Error('Expected tool');
        const result = { kind: 'error' as const, error: 'Expected an object' };
        part.body.progress = kind === 'running' ? { kind, input } : { kind, input, result };
        const call = toolOf(part)!;
        expect(headerLabel(call)).toBeUndefined();
        expect(call.inputText).toBe(JSON.stringify(input, null, 2));
        expect(call.result).toEqual(kind === 'finished' ? result : undefined);
      }
    },
  );
});

describe('plain tool output', () => {
  it('preserves ordinary output and errors verbatim', () => {
    expect(toolOutputText({ kind: 'ok', text: 'first\n  second\n', attachments: [], messages: [] })).toBe(
      'first\n  second\n',
    );
    expect(toolOutputText({ kind: 'error', error: 'Failed\nDetails' })).toBe('Failed\nDetails');
  });

  it('includes received Agent messages as raw, copyable JSON', () => {
    const messages = [
      {
        message_id: 'reply',
        session_id: 'child',
        input: { content: [{ kind: 'text' as const, text: '**Keep this raw**' }] },
      },
    ];
    expect(toolOutputText({ kind: 'ok', text: '', attachments: [], messages })).toBe(
      JSON.stringify(messages, null, 2),
    );
    expect(toolOutputText({ kind: 'ok', text: 'Results:', attachments: [], messages })).toBe(
      `Results:\n\n${JSON.stringify(messages, null, 2)}`,
    );
  });
});

describe('tool display names', () => {
  it.each([
    ['wait_agent', 'Wait Agent'],
    ['remove_agent', 'Remove Agent'],
    ['agent_status', 'Agent Status'],
    ['read', 'Read'],
    ['webfetch', 'Webfetch'],
    ['mcp__fixture__query', 'Mcp Fixture Query'],
    ['', ''],
  ])('formats %j as %j', (name, label) => {
    expect(displayToolName(name)).toBe(label);
  });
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
      {
        id: 'summary',
        body: {
          kind: 'summary',
          progress: { kind: 'finished', text: 'Context', covered_through: 'earlier', elapsed_seconds: 0 },
        },
      },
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
  const directory = '/home/user/ash';
  const labeled = (name: string, args: ToolCall['arguments']) =>
    headerLabel({ name, arguments: args }, directory);

  it('shows only the core parameter and keeps the full value for the tooltip', () => {
    expect(labeled('bash', { command: 'cargo test', cwd: 'web' })).toEqual({
      text: 'cargo test',
      title: 'cargo test',
    });
    expect(labeled('grep', { pattern: 'fade', path: `${directory}/web/src`, include: '*.css' })).toEqual({
      text: 'fade web/src *.css',
      title: `fade ${directory}/web/src *.css`,
    });
    expect(labeled('glob', { pattern: '**/*.ts', path: 'web' })).toEqual({
      text: '**/*.ts web',
      title: '**/*.ts web',
    });
    expect(labeled('read', { path: `${directory}/src/main.rs`, offset: 12, limit: 4 })).toEqual({
      text: 'src/main.rs:12–15',
      title: `${directory}/src/main.rs`,
    });
    expect(labeled('write', { path: `${directory}/notes.md`, content: 'secret' })).toEqual({
      text: 'notes.md',
      title: `${directory}/notes.md`,
    });
    expect(labeled('write', { path: '/tmp/outside.txt', content: 'secret' })).toEqual({
      text: '/tmp/outside.txt',
      title: '/tmp/outside.txt',
    });
    expect(
      labeled('edit', { path: `${directory}/src/main.rs`, edits: [{ oldText: 'old', newText: 'new' }] }),
    ).toEqual({
      text: 'src/main.rs',
      title: `${directory}/src/main.rs`,
      changes: { deletions: 1, additions: 1 },
    });
    expect(labeled('webfetch', { url: 'https://example.org/%E4%B8%AD%E6%96%87' })).toEqual({
      text: 'https://example.org/中文',
      title: 'https://example.org/%E4%B8%AD%E6%96%87',
    });
    expect(labeled('agent', { message: '任务：检查标题。不要修改。\n第二行' })).toEqual({
      text: '任务：检查标题。不要修改。\n第二行',
      title: '任务：检查标题。不要修改。\n第二行',
    });
    expect(labeled('create_agent', { message: '任务：检查标题。不要修改。', profile: 'review' })).toEqual({
      text: '任务：检查标题。不要修改。',
      title: '任务：检查标题。不要修改。',
    });
    expect(labeled('mcp__fixture__query', { query: 'notes', limit: 3 })).toEqual({
      text: 'query: notes · limit: 3',
      title: 'query: notes · limit: 3',
    });
    expect(labeled('bash', {})).toBeUndefined();
  });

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
});
