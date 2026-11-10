import { test } from 'vitest';
import assert from 'node:assert/strict';
import { shortNumber, formatTokensPerSecond, formatDuration, markdown } from './format';

test('formats execution metrics with compact English units', () => {
  assert.equal(shortNumber(999), '999');
  assert.equal(shortNumber(1_200), '1.2k');
  assert.equal(shortNumber(2_400_000), '2.4m');
  assert.equal(shortNumber(1_200_000_000), '1.2b');
  assert.equal(formatTokensPerSecond(40, 2_000), '20.0');
  assert.equal(formatTokensPerSecond(0, 2_000), '—');
});

test('formats wall-clock duration with English time units', () => {
  assert.equal(formatDuration(0), '0s');
  assert.equal(formatDuration(12_900), '12s');
  assert.equal(formatDuration(59_999), '59s');
  assert.equal(formatDuration(60_000), '1m 0s');
  assert.equal(formatDuration(3_723_000), '1h 2m 3s');
  assert.equal(formatDuration(NaN), '');
  assert.equal(formatDuration(-1000), '');
});

test('renders readable headings, lists, quotes and inline code', () => {
  const html = markdown('# Result\n\n**Changed** `app.rs`\n\n- First\n- Second\n\n> Verified');
  assert.ok(html.includes('<h2>Result</h2>'));
  assert.ok(
    html.includes(
      '<strong>Changed</strong> <a href="#" data-resource-path="app.rs" title="在侧栏查看 app.rs"><code>app.rs</code></a>',
    ),
  );
  assert.match(html, /<ul>\s*<li>First<\/li>\s*<li>Second<\/li>\s*<\/ul>/);
  assert.match(html, /<blockquote>\s*<p>Verified<\/p>\s*<\/blockquote>/);
});
test('keeps model HTML inert and blocks script links', () => {
  const html = markdown(
    '<img src=x onerror=alert(1)>\n\n[run](javascript:alert) [ok](https://example.com/"x)',
  );
  assert.ok(html.includes('&lt;img'));
  assert.ok(!html.includes('<img'));
  assert.ok(!html.includes('href="javascript:'));
  assert.ok(html.includes('href="https://example.com/&quot;x"'));
});
test('open streaming code fences preserve literal code and expose a toolbar mount', () => {
  const html = markdown('```rust\nlet name = "<script>";\n**literal**');
  assert.ok(html.includes('data-code-actions'));
  assert.ok(html.includes('&lt;script&gt;'));
  assert.ok(html.includes('**literal**'));
  assert.ok(!html.includes('<strong>'));
});
test('marks Mermaid previews while keeping escaped source and normal code toolbars', () => {
  const html = markdown('```MeRmAiD\nflowchart LR\nA["<script>"] --> B\n```\n\n```rust\nfn main() {}\n```');
  assert.equal((html.match(/data-mermaid-preview/g) ?? []).length, 1);
  assert.ok(html.includes('data-language="mermaid"'));
  assert.ok(html.includes('&lt;script&gt;'));
  assert.ok(html.includes('data-language="rust"'));
  assert.equal((html.match(/data-code-actions/g) ?? []).length, 2);
});

test('preserves soft line breaks in streamed replies', () => {
  assert.match(markdown('first line\nsecond line'), /first line<br>second line/);
});
test('renders tables, nested lists, task lists and inline emphasis', () => {
  const html = markdown(
    '| 项目 | 状态 |\n| --- | ---: |\n| `ash` | **完成** |\n\n3. Parent\n   - Child\n\n- [x] Done\n- [ ] Next\n\n*emphasis* and ~~old~~',
  );
  assert.ok(html.includes('class="table-scroll"'));
  assert.ok(html.includes('<th>项目</th>'));
  assert.match(html, /<ol start="3">[\s\S]*<ul>[\s\S]*<li>Child<\/li>/);
  assert.ok(html.includes('aria-label="已完成"'));
  assert.ok(html.includes('aria-label="未完成"'));
  assert.ok(html.includes('<em>emphasis</em>'));
  assert.ok(html.includes('<del>old</del>'));
});
test('model content cannot inject HTML, active URLs or remote images', () => {
  const html = markdown(
    '<script>alert(1)</script>\n\n<img src="https://remote.invalid/pixel" onerror="alert(1)">\n\n![pixel](https://remote.invalid/pixel)\n\n[run](javascript:alert%281%29)\n\n[entity](&#106;avascript:alert)\n\n[data](data:text/html,evil)\n\n```html" onclick="evil\n<script>bad()</script>\n```',
  );
  assert.ok(!/<script|<img|href="(?:javascript|data|&#106;)/i.test(html));
  assert.ok(!html.includes('onclick="evil"'));
  assert.ok(html.includes('&lt;script&gt;'));
});

test('incomplete streamed formatting is repaired only for display', () => {
  const source = '**正在生成';
  assert.match(markdown(source, true), /<strong>正在生成<\/strong>/);
  assert.ok(!markdown(source).includes('<strong>'));
  assert.equal(source, '**正在生成');
  assert.ok(!markdown('[还没写完](https://exa', true).includes('href='));
});

test('renders a complete million-character Unicode paragraph', () => {
  const text = '中🙂文🌏'.repeat(250_000);
  const started = performance.now();
  assert.ok(markdown(text).includes(text));
  console.info('million Unicode markdown ms', performance.now() - started);
});
