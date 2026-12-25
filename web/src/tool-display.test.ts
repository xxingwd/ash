import { describe, expect, it } from 'vite-plus/test';
import {
  displayPath,
  displayToolName,
  displayUrl,
  toolDescription,
  toolResourceText,
  toolResult,
} from './tool-display';

describe('tool item results', () => {
  it('unwraps successful output instead of displaying the Result envelope', () => {
    expect(toolResult({ Ok: { text: 'Hello 中🙂', attachments: [] } })).toEqual({
      text: 'Hello 中🙂',
      failed: false,
      attachments: [],
    });
  });
  it('renders a failed tool as an error rather than raw JSON', () => {
    expect(toolResult({ Err: 'command exited with 1' })).toEqual({
      text: 'command exited with 1',
      failed: true,
      attachments: [],
    });
  });
  it('keeps attachment indexes for the separate resource endpoint', () => {
    expect(
      toolResult({
        Ok: {
          text: '',
          attachments: [{ Text: 'caption' }, { Image: { media_type: 'image/png', data: [] } }],
        },
      }),
    ).toEqual({
      text: '',
      failed: false,
      attachments: [
        { kind: 'text', text: 'caption', truncated: false },
        { kind: 'image', content_index: 1, media_type: 'image/png', alt: null },
      ],
    });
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
  ])('formats %j as %j', (name, label) => expect(displayToolName(name)).toBe(label));
});

it('formats tool summaries without treating shell commands as paths or repeating the tool name', () => {
  expect(toolDescription({ name: 'read', preview: '/project/src/main.rs' }, '/project')).toBe('src/main.rs');
  expect(toolDescription({ name: 'exec_command', preview: '/project/test.sh -v' }, '/project')).toBe(
    '/project/test.sh -v',
  );
  expect(toolDescription({ name: 'skill', preview: 'frontend-review' })).toBe('frontend-review');
  expect(toolDescription({ name: 'read', preview: 'read' })).toBe('');
});

describe('tool path labels', () => {
  const directory = '/home/user/ash';
  it('shows workspace files relative to the working directory', () => {
    expect(displayPath('/home/user/ash/src/main.rs', directory)).toBe('src/main.rs');
    expect(displayPath('./src/main.rs', `${directory}/`)).toBe('src/main.rs');
    expect(displayPath('src/../README.md', directory)).toBe('README.md');
    expect(displayPath(directory, directory)).toBe('.');
  });
  it('keeps outside paths absolute, including siblings with a shared prefix', () => {
    expect(displayPath('/home/user/ash-other/main.rs', directory)).toBe('/home/user/ash-other/main.rs');
    expect(displayPath('../notes.md', directory)).toBe('/home/user/notes.md');
    expect(displayPath('/home/user/ash/../notes.md', directory)).toBe('/home/user/notes.md');
    expect(displayPath('../../../../notes.md', directory)).toBe('/notes.md');
  });
  it('preserves literal Unicode and handles root and missing context', () => {
    expect(displayPath('/home/user/ash/文档/a%20b?#.md', directory)).toBe('文档/a%20b?#.md');
    expect(displayPath('/etc/hosts', '/')).toBe('etc/hosts');
    expect(displayPath('/tmp/a.txt')).toBe('/tmp/a.txt');
    expect(displayPath('../a.txt')).toBe('../a.txt');
    expect(displayPath('', directory)).toBe('');
  });
});

describe('tool resource labels', () => {
  it('shows line ranges and a limit without an offset', () => {
    for (const [line, limit, suffix] of [
      [12, 4, ':12–15'],
      [null, 4, ':1–4'],
      [null, null, ''],
    ] as const)
      expect(toolResourceText({ kind: 'file', path: 'a.rs', line, limit, read: true })).toBe(`a.rs${suffix}`);
  });
  it('displays encoded Unicode without changing delimiters, spaces or malformed escapes', () => {
    expect(displayUrl('https://example.org/%E4%B8%AD%E6%96%87?q=%E6%B5%8B%E8%AF%95%2F%26%20')).toBe(
      'https://example.org/中文?q=测试%2F%26%20',
    );
    expect(displayUrl('https://example.org/中文/%E4%B8%AD/%FF/%E4%B8')).toBe(
      'https://example.org/中文/中/%FF/%E4%B8',
    );
  });
});
