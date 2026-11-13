import { test } from 'vite-plus/test';
import assert from 'node:assert/strict';
import { createCodeHighlighter } from './highlight';

test('streamed code keeps completed lines and can reset after a retry', async () => {
  const render = await createCodeHighlighter('rust');
  const first = await render('fn main() {\n');
  const next = await render('fn main() {\n    println!("<Ash>");\n}');
  assert.ok(next.startsWith(first));
  assert.ok(next.includes('&lt;Ash&gt;'));
  assert.ok(next.includes('--shiki-light:') && next.includes('--shiki-dark:'));
  const reset = await render('let x = 1;');
  assert.ok(!reset.includes('println'));
  assert.equal(await render('let x = 1;'), reset);
});

test('selected bundled languages load without a remote resolver', async () => {
  for (const [language, source] of [
    ['javascript', 'const x = "Ash";'],
    ['typescript', 'const x: string = "Ash";'],
    ['tsx', 'const x = <div>Hello</div>;'],
    ['jsx', 'const x = <div>Hello</div>;'],
    ['bash', 'echo "Ash"'],
    ['python', 'print("Ash")'],
    ['json', '{"name":"Ash"}'],
    ['html', '<div>Hello</div>'],
    ['css', 'body { color: red; }'],
    ['markdown', '# Hello'],
    ['toml', 'name = "Ash"'],
    ['yaml', 'name: Ash'],
    ['diff', '+added\n-removed'],
  ]) {
    const render = await createCodeHighlighter(language);
    assert.ok((await render(source)).includes('<span'), language);
  }
});

test('unknown language names fall back to literal escaped code', async () => {
  for (const language of ['unknown-language', '__proto__', 'constructor']) {
    const render = await createCodeHighlighter(language);
    assert.equal(await render('<script>'), '&lt;script&gt;');
  }
});
