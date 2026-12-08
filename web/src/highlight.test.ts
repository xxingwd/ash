import { test } from 'vite-plus/test';
import assert from 'node:assert/strict';
import { createCodeHighlighter, type CodeHighlighter } from './highlight';

async function highlighter(language: string) {
  const render = await createCodeHighlighter(language);
  assert.ok(render);
  return async (text: string, { generation = 0, accept = true } = {}) => {
    let update: Parameters<Parameters<CodeHighlighter>[2]>[0] | undefined;
    await render(text, generation, (patch) => {
      update = patch;
      return accept;
    });
    assert.ok(update);
    return update;
  };
}

test('highlighting emits only newly stable lines and the latest unfinished line', async () => {
  const render = await highlighter('rust');
  const prefix = 'fn main() {\n';
  const first = await render(prefix);
  assert.equal(first.reset, true);
  assert.match(first.stable, /main/);
  assert.equal(first.tail, '');
  const partial = await render(`${prefix}    println!("<Ash>");`);
  assert.equal(partial.reset, false);
  assert.equal(partial.stable, '');
  assert.match(partial.tail, /&lt;Ash&gt;/);
  assert.match(partial.tail, /--shiki-light:/);
  assert.match(partial.tail, /--shiki-dark:/);
  const finished = await render(`${prefix}    println!("<Ash>");\n}`);
  assert.equal(finished.stable, `${partial.tail}\n`);
  assert.doesNotMatch(finished.stable, /main/);
  assert.match(finished.tail, /}/);
});

test('incremental highlighting preserves multiline grammar state and rolls it back on a retry', async () => {
  const render = await highlighter('ts');
  const initial = 'const value = 1;\n/* opened\n';
  const first = await render(initial);
  const incomplete = await render(`${initial}const disguised = '<Ash>';`);
  const continued = `${initial}const disguised = '<Ash>';\n*/\nconst actual = 2;`;
  const next = await render(continued);
  const fresh = await highlighter('typescript');
  const whole = await fresh(continued);
  assert.equal(incomplete.stable, '');
  assert.equal(first.stable + next.stable + next.tail, whole.stable + whole.tail);
  const replacement = 'const fresh = 3;';
  const expected = await fresh(replacement);
  assert.deepEqual(await render(replacement), expected);
  assert.equal(expected.reset, true);
  assert.doesNotMatch(expected.tail, /disguised|actual/);
});

test('unapplied stable tokens reach the next accepted patch unless the source resets', async () => {
  const render = await highlighter('javascript');
  const prefix = 'const first = 0;\n';
  await render(prefix);
  const skipped = await render(`${prefix}const skipped = 1;\n`, { accept: false });
  const next = await render(`${prefix}const skipped = 1;\nconst latest = 2;\n`);
  assert.equal(next.reset, false);
  assert.ok(next.stable.startsWith(skipped.stable));
  assert.match(next.stable, /latest/);
  assert.doesNotMatch(next.stable, /first/);

  // The raw renderer may replace the prefix and then restore the same text
  // before we run. Its generation still invalidates the old highlight cursor.
  const restored = `${prefix}const skipped = 1;\nconst latest = 2;\n`;
  await render(`${restored}const notApplied = 3;\n`, { accept: false });
  const fresh = await highlighter('javascript');
  const latest = `${restored}const notApplied = 3;\nconst restored = 4;`;
  assert.deepEqual(await render(latest, { generation: 1 }), await fresh(latest));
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
    const render = await highlighter(language);
    const { stable, tail } = await render(source);
    assert.match(stable + tail, /<span/, language);
  }
});

test('unknown languages leave the literal code supplied by Markdown unchanged', async () => {
  for (const language of ['unknown-language', '__proto__', 'constructor']) {
    assert.equal(await createCodeHighlighter(language), undefined);
  }
});
