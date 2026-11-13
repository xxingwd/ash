import { describe, expect, it } from 'vite-plus/test';
import type { Message, Part } from './protocol';
import type { ToolCall } from './tool-display';
import {
  displayPath,
  displayToolName,
  displayUrl,
  headerLabel,
  readGroups,
  toolOutputText,
  toolOf,
} from './tool-display';
import { visiblePart } from './message-parts';
const read = (id: string, path = `${id}.rs`): ToolCall => ({
  id,
  partId: id,
  name: 'read',
  inputReadable: true,
  preview: {
    description: path,
    resource: { kind: 'file', path, line: null, limit: null, read: true },
    changes: null,
  },
  summary: { success: true },
});
const running = (id: string, path = `${id}.rs`): ToolCall => ({
  ...read(id, path),
  summary: undefined,
});
const item = (
  call: ToolCall,
  progress: 'preparing' | 'running' | 'finished' = call.summary ? 'finished' : 'running',
): Part => ({
  id: call.id,
  position: 0,
  durability: 'confirmed',
  body: {
    kind: 'tool',
    call_id: call.id,
    name: call.name,
    progress:
      progress === 'finished'
        ? { kind: 'finished', preview: call.preview, result: call.summary! }
        : { kind: progress, preview: call.preview },
  },
});
const message = (id: string, parts: Part[]): Message => ({
  id,
  session_id: 's',
  branch_id: 'b',
  parent_id: null,
  role: 'assistant',
  kind: 'normal',
  overview: {
    user_receipts: [],
    outside: [],
    process_count: parts.length,
    tool_count: parts.length,
    copy: null,
    has_output: true,
    phase: 'working',
  },
  parts: parts.map((part, position) => ({ ...part, position })),
  queue: null,
  queue_order: null,
  execution: null,
  mode: 'followup',
  origin: { kind: 'user' },
  reply_to: null,
  created_at: '',
});
describe('public tool preview', () => {
  it('keeps the complete preview while Preparing input remains unreadable', () => {
    const preview = { description: 'cargo test', resource: null, changes: null };
    const part: Part = {
      id: 'p',
      position: 0,
      durability: 'temporary',
      body: { kind: 'tool', call_id: 'c', name: 'bash', progress: { kind: 'preparing', preview } },
    };
    expect(toolOf(part)).toMatchObject({ preview, inputReadable: false });
  });

  it('uses bounded metadata without carrying private arguments', () => {
    const preview = { description: 'cargo test', resource: null, changes: null };
    const part: Part = {
      id: 'p',
      position: 0,
      durability: 'temporary',
      body: { kind: 'tool', call_id: 'c', name: 'bash', progress: { kind: 'running', preview } },
    };
    const call = toolOf(part)!;
    expect(call.preview).toEqual(preview);
    expect(call.inputReadable).toBe(true);
    expect(call).not.toHaveProperty('arguments');
    expect(call).not.toHaveProperty('inputText');
    expect(toolOf(part)).toBe(call);
  });
});

describe('plain tool output', () => {
  it('preserves ordinary output and errors verbatim', () => {
    expect(toolOutputText({ kind: 'ok', text: 'first\n  second\n', attachments: [] })).toBe(
      'first\n  second\n',
    );
    expect(toolOutputText({ kind: 'error', error: 'Failed\nDetails' })).toBe('Failed\nDetails');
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
  it('starts an adjacent read group while members are still running', () => {
    const a = running('a'),
      b = read('b'),
      c = running('c');
    const groups = readGroups([message('1', [item(a), item(b), item(c)])]);
    expect(groups.get('a')).toEqual([a, b, c]);
    expect(groups.get('b')).toEqual([]);
    expect(groups.get('c')).toEqual([]);
    expect(groups.get('a')?.map((call) => !!call.summary)).toEqual([false, true, false]);
    expect(visiblePart(item(a), groups)).toBe(true);
    expect(visiblePart(item(b), groups)).toBe(false);
  });
  it('joins a preparing read only after it starts running', () => {
    const a = read('a'),
      b = running('b'),
      started = item(b);
    const preparing: Part = {
      ...started,
      body: {
        ...started.body,
        progress: { kind: 'preparing', preview: b.preview },
      } as Extract<Part['body'], { kind: 'tool' }>,
    };
    expect(readGroups([message('1', [item(a), preparing])]).get('a')).toEqual([a]);
    expect(readGroups([message('1', [item(a), preparing])]).has('b')).toBe(false);
    expect(readGroups([message('1', [item(a), item(b)])]).get('a')).toEqual([a, b]);
  });
  it('does not merge tools across an unloaded range and joins adjacent pages after loading', () => {
    const a = read('a'),
      b = read('b'),
      c = read('c');
    const partial = message('1', []);
    partial.parts = [
      { ...item(a), position: 0 },
      { ...item(c), position: 2 },
    ];
    expect(readGroups([partial]).get('a')).toEqual([a]);
    expect(readGroups([partial]).get('c')).toEqual([c]);
    partial.parts.splice(1, 0, { ...item(b), position: 1 });
    expect(readGroups([partial]).get('a')).toEqual([a, b, c]);
    expect(readGroups([partial]).get('c')).toEqual([]);
  });
  it('groups adjacent reads inside an execution, retaining repeated paths and failures', () => {
    const first = read('a', 'same.rs'),
      second = read('b', 'same.rs'),
      failed: ToolCall = { ...read('c'), summary: { success: false } };
    const groups = readGroups([message('1', [item(first), item(second), item(failed)])]);
    expect(groups.get('a')).toEqual([first, second, failed]);
    expect(groups.get('b')).toEqual([]);
    expect(groups.get('c')).toEqual([]);
  });
  it('breaks groups at visible content and separate executions', () => {
    const a = read('a'),
      b = read('b');
    const boundaries: Part[] = [
      { id: 'text', position: 0, durability: 'confirmed', body: { kind: 'text', text: 'Next step' } },
      {
        id: 'thought',
        position: 0,
        durability: 'confirmed',
        body: { kind: 'reasoning', text: 'Thinking', elapsed_seconds: 1, finished: true },
      },
      item({
        ...read('shell'),
        name: 'bash',
        preview: { description: 'pwd', resource: null, changes: null },
      }),
      {
        id: 'summary',
        position: 0,
        durability: 'confirmed',
        body: {
          kind: 'summary',
          progress: {
            kind: 'finished',
            text: 'Context',
            covered_through: 'earlier',
            covered_part: null,
            elapsed_seconds: 0,
          },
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

describe('tool previews', () => {
  it('displays resources and precomputed statistics independently of the tool name', () => {
    const call = {
      name: 'custom_editor',
      preview: {
        description: 'file',
        resource: { kind: 'edit' as const, path: '/home/user/ash/file' },
        changes: { additions: 12000, deletions: 5 },
      },
    };
    expect(headerLabel(call, '/home/user/ash')).toEqual({
      text: 'file',
      title: '/home/user/ash/file',
      changes: { additions: 12000, deletions: 5 },
    });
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
    for (const [line, limit, label] of [
      [12, 4, ':12–15'],
      [null, 4, ':1–4'],
      [null, null, ''],
    ] as const) {
      const call = read('a');
      call.preview = { ...call.preview!, resource: { kind: 'file', path: 'a.rs', line, limit, read: true } };
      expect(headerLabel(call)?.text).toBe(`a.rs${label}`);
    }
  });
});
