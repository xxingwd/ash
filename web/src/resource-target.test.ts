import { test, expect } from 'vite-plus/test';
import { fileReference } from './resource-target';
import { markdown } from './format';

test('recognizes source references with line and column numbers', () => {
  expect(fileReference('src/main.rs:42:7')).toEqual({ path: 'src/main.rs', line: 42 });
  expect(fileReference('/tmp/demo/README.md')).toEqual({ path: '/tmp/demo/README.md' });
  expect(fileReference('model.yaml:3')).toEqual({ path: 'model.yaml', line: 3 });
});
test('keeps commands, identifiers and unsafe URLs out of file references', () => {
  for (const value of [
    'App::new',
    'cargo run',
    'https://example.com',
    'javascript:alert(1)',
    '//example.com',
    'a\nb.rs',
  ])
    expect(fileReference(value)).toBeUndefined();
});
test('makes paths keyboard accessible without activating embedded content', () => {
  const html = markdown('`src/main.rs:42` [file](./model.yaml) [bad](data:text/html,demo)');
  expect(html).toContain('data-resource-path="src/main.rs" data-resource-line="42"');
  expect(html).toContain('data-resource-path="./model.yaml"');
  expect(html).not.toContain('href="data:');
});

test('links bare files in prose, lists and tables without including punctuation', () => {
  const html = markdown(
    '查看src/main.rs:42:7，然后 README.md。\n\n- (./src/lib.rs), /tmp/demo/README.md.\n\n| 文件 |\n| --- |\n| **model.yaml:3** |',
  );
  expect([...html.matchAll(/data-resource-path="([^"]+)"/g)].map((match) => match[1])).toEqual([
    'src/main.rs',
    'README.md',
    './src/lib.rs',
    '/tmp/demo/README.md',
    'model.yaml',
  ]);
  expect(html).toContain('data-resource-line="42"');
  expect(html).toContain('data-resource-line="3"');
  expect(html).toContain('</a>，然后');
  expect(html).toContain('</a>。');
  expect(html).toContain('</a>.');
});

test('keeps slash-separated prose, URLs and code blocks out of file previews', () => {
  const html = markdown(
    'and/or 1/2 text/html example.com App::new javascript:src/main.rs //example.com\n\n```text\nsrc/main.rs https://example.com\n```',
  );
  expect(html).not.toContain('data-resource-path');
  expect(html).not.toContain('<a ');
});

test('does not nest file previews inside Markdown link labels', () => {
  const html = markdown(
    '[**src/main.rs**](https://example.com) [`README.md`](./src/lib.rs:12) [section](#docs/file)',
  );
  expect((html.match(/<a /g) ?? []).length).toBe(2);
  expect(html).toContain('<strong>src/main.rs</strong></a>');
  expect(html).toContain('data-resource-path="./src/lib.rs" data-resource-line="12"');
  expect(html).not.toContain('data-resource-path="README.md"');
  expect(html).not.toContain('data-resource-path="#docs/file"');
});

test('links bare and inline-code URLs while keeping following Chinese prose separate', () => {
  const html = markdown(
    'https://example.com/docs，查看 README.md。\n\n`https://example.com/code` [网站](https://example.com/中文，路径)',
  );
  expect(html).toContain('href="https://example.com/docs"');
  expect(html).toContain('</a>，查看 <a');
  expect(html).toContain('href="https://example.com/code"');
  expect(html).toContain('href="https://example.com/中文，路径"');
  expect((html.match(/data-resource-path/g) ?? []).length).toBe(1);
});

test('file recognition preserves escaped text and incomplete streaming links', () => {
  const html = markdown('文件 src/main.rs &amp; "README.md"');
  expect(html).toContain('&amp;');
  expect(html).not.toContain('&amp;amp;');
  expect(html).toContain('&quot;<a');
  expect(markdown('查看src/main.rs', true)).toContain('data-resource-path="src/main.rs"');
  expect(markdown('[README.md](https://exa', true)).not.toContain('href="https:');
});

test('keeps Chinese directories, filenames and line numbers together in prose and explicit links', () => {
  const path = 'docs/01-接口文档/IoT设备周月统计接口文档.md';
  for (const source of ['查看' + path + ':110。', '`' + path + ':110`', '[文档](' + path + ':110)']) {
    const html = markdown(source);
    expect(html).toContain(`data-resource-path="${path}" data-resource-line="110"`);
    expect(html.match(/data-resource-path/g)).toHaveLength(1);
  }
  const html = markdown(
    '接口文档/统计表.md:12:4，详情.md、设备API.md。查看src/main.rs:42以及 docs/接口.md中的说明。',
  );
  expect([...html.matchAll(/data-resource-path="([^"]+)"/g)].map((match) => match[1])).toEqual([
    '接口文档/统计表.md',
    '详情.md',
    '设备API.md',
    'src/main.rs',
    'docs/接口.md',
  ]);
  expect(html).toContain('data-resource-line="12"');
  expect(markdown('中文/英文、比例 1/2，https://example.com/接口/说明.md')).not.toContain(
    'data-resource-path',
  );
});
