import assert from 'node:assert/strict';
import { test, vi } from 'vite-plus/test';
import * as format from './format';
import { createMarkdownStream } from './markdown-stream';

function projected(stream: ReturnType<typeof createMarkdownStream>, text: string, live: boolean) {
  return `<div class="prose markdown">${stream
    .update(text, live)
    .map((block) => block.html)
    .join('')}</div>`;
}

const documents = [
  '# Heading\n\nText **bold** and _italic_.\n\n- First\n- Second\n\nEnd',
  'a\n2. b\n-->',
  '> - a\n| a | ',
  'Heading\n---\n\n| A | B |\n|---|---|\n| one | two |\n\nEnd',
  '- a\n\n- b\n\n  continuation\n\n  1. nested\n  2. second\n\nEnd',
  '3. [x] [guide][id]\n4. `src/app.ts` and **bold**\n\n   - nested\n\n[id]: https://example.com',
  '> quote\n>\n> - nested\n> - list\n\nEnd',
  '```rust\nlet literal = "**<script>**";\n```\n\nEnd',
  '~~~mermaid\nflowchart LR\n A --> B\n~~~~\n\nAfter\n\nMore',
  '[forward][id]\n\nMiddle\n\n[id]: https://example.com "Title"\n\nEnd',
  '[id][] and [id]\n\n[id]: https://first.invalid\n[id]: https://second.invalid\n\nEnd',
  '[id]\n\n- item\n\n  [id]: https://example.com\n\nEnd',
  '[foo\n\n# H\n\ntail]',
  '*foo\n\n# H\n\ntail',
  'First\r\n\r\nSecond\rThird\r\n\r\nEnd',
  '<div>raw & inert</div>\n\n<script>alert(1)</script>\n\nAfter',
  'First\n\nSecond\n\n[partial](https://exa',
  'First\n\nSecond\n\n**open',
  '    indented code\n\n    more\n\nAfter\n\nLast',
  'p\r-',
  'p\r=',
  'p\n    a\n| - | - |\n',
];

for (const [index, document] of documents.entries()) {
  test(`stream projection matches whole Markdown at every character boundary (${index})`, () => {
    const stream = createMarkdownStream();
    for (let end = 0; end <= document.length; end++) {
      const source = document.slice(0, end);
      assert.equal(
        projected(stream, source, true),
        format.markdown(source, true),
        `prefix ${JSON.stringify(source)}`,
      );
    }
    assert.equal(projected(stream, document, false), format.markdown(document));
  });
}

test('source replacement and restart discard frozen prefix and reference state', () => {
  const stream = createMarkdownStream();
  for (const source of [documents[0], documents[8], documents[4], 'replacement', '', documents[0]]) {
    assert.equal(projected(stream, source, true), format.markdown(source, true));
    assert.equal(projected(stream, source, false), format.markdown(source));
  }
});

test('frozen blocks keep identity and later chunks lex only the remaining tail', () => {
  const stream = createMarkdownStream();
  const prefix = Array.from({ length: 100 }, (_, index) => `Paragraph ${index}.`).join('\n\n');
  const source = `${prefix}\n\nTail\n\nGrowing`;
  const before = stream.update(source, true);
  const lexer = vi.spyOn(format, 'markdownTokens');
  try {
    const after = stream.update(`${source} suffix`, true);
    assert.equal(after[0], before[0]);
    assert.ok(lexer.mock.calls.length > 0);
    assert.ok(
      lexer.mock.calls.every(([text]) => text.length < 100),
      'Stable prose is not passed back to Marked',
    );
  } finally {
    lexer.mockRestore();
  }
});

test('an unrepaired active list reuses its first lexing pass', () => {
  const stream = createMarkdownStream();
  const source = '- **First**\n- Second\n- Third';
  stream.update(source, true);
  const lexer = vi.spyOn(format, 'markdownTokens');
  try {
    const next = `${source} item`;
    assert.equal(lexer.mock.calls.length, 0);
    const rendered = projected(stream, next, true);
    assert.deepEqual(lexer.mock.calls, [[next]]);
    assert.equal(rendered, format.markdown(next, true));
  } finally {
    lexer.mockRestore();
  }
});

test('only real closing fences mark code complete, including nested code', () => {
  for (const source of ['```\n', '```\n\n', '```mermaid\nA --> B', '```mermaid', '````mermaid\nA\n```'])
    assert.match(format.markdown(source, true), /data-code-complete="false"/);
  for (const source of ['```mermaid\nA\n```', '~~~mermaid\nA\n~~~~', '> ```mermaid\n> A\n> ```'])
    assert.match(format.markdown(source, true), /data-code-complete="true"/);
});

// Deterministic grammar-boundary probes catch interactions that isolated examples miss.
test('mixed Markdown append boundaries agree with whole-document parsing', () => {
  const fragments = [
    'a',
    '\n',
    '\n\n',
    '- ',
    '2. b\n',
    '> q\n',
    '# H\n',
    '---\n',
    '| A | B |\n',
    '|---|---|\n',
    '```\n',
    'x\n',
    '[x]',
    '*',
    ' ',
    '-->',
    '[x]: https://example.com\n',
  ];
  let seed = 42;
  const next = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed;
  };
  for (let example = 0; example < 600; example++) {
    const stream = createMarkdownStream();
    let source = '';
    for (let chunk = 0; chunk < 12; chunk++) {
      source += fragments[next() % fragments.length];
      assert.equal(projected(stream, source, true), format.markdown(source, true), JSON.stringify(source));
    }
    assert.equal(projected(stream, source, false), format.markdown(source));
  }
});
