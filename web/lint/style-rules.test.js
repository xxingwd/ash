import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import stylelint from 'stylelint';
import config from '../stylelint.config.js';

const file = (path) => fileURLToPath(new URL(path, new URL('../', import.meta.url)));
const component = file('src/components/lint-fixture.module.css');
async function lint(code, codeFilename = component) {
  const result = await stylelint.lint({ code, codeFilename, config });
  assert.deepEqual(result.results[0].invalidOptionWarnings, []);
  assert.deepEqual(result.results[0].parseErrors, []);
  return result.results[0].warnings;
}
async function rejects(code, rule, filename) {
  const warnings = await lint(code, filename);
  assert.ok(
    warnings.some((warning) => warning.rule === rule),
    JSON.stringify(warnings),
  );
}
async function accepts(code, filename) {
  assert.deepEqual(await lint(code, filename), []);
}

void test('rejects literal colors including functions, names, shorthands and token fallbacks', async () => {
  for (const value of [
    '#123',
    '#12345678',
    'rebeccapurple',
    'AliceBlue',
    'rgb(1 2 3)',
    'RGBA(1, 2, 3, .5)',
    'hsl(90deg 50% 50%)',
    'hsla(90, 50%, 50%, .5)',
    'hwb(0 0% 0%)',
    'lab(50% 0 0)',
    'lch(50% 0 0)',
    'oklab(50% 0 0)',
    'oklch(50% 0 0)',
    'color(display-p3 1 0 0)',
    'light-dark(white, black)',
    'var(--text, red)',
    'color-mix(in srgb, var(--text), blue)',
  ]) {
    await rejects(`.root { color: ${value}; }`, 'ash/theme-colors');
  }
  await rejects('.root { border: 1px solid red; }', 'ash/theme-colors');
  await rejects('.root { box-shadow: 0 0 2px rgb(0 0 0 / 40%); }', 'ash/theme-colors');
  await rejects('.root { --private-color: blue; }', 'ash/theme-colors');
  await rejects('.root { background: linear-gradient(var(--canvas), #fff); }', 'ash/theme-colors');
});

void test('accepts semantic tokens, system colors and non-color words/strings/URLs', async () => {
  await accepts(`.root {
    color: var(--text);
    background: color-mix(in srgb, var(--canvas) 80%, transparent);
    border: 1px solid currentColor;
    outline: 1px solid Highlight;
    box-shadow: 0 0 2px CanvasText;
    --private-size: 2px;
    font-family: 'Black', sans-serif;
    content: 'red #fff rgb(0 0 0)';
    background-image: url('/red.svg');
  }`);
});

void test('literal token definitions belong only to the registered theme boundary', async () => {
  const styles = file('src/styles.css');
  await accepts(':root { --canvas: #fff; --text: rgb(0 0 0); }', styles);
  await accepts(":root[data-theme='dark'] { --canvas: black; }", styles);
  await rejects(':root { color: #fff; }', 'ash/theme-colors', styles);
  await rejects('.root { --canvas: #fff; }', 'ash/theme-colors', styles);
  await rejects(':root { --canvas: #fff; }', 'ash/theme-colors');
  await rejects('@media (min-width: 1px) { :root { --canvas: #fff; } }', 'ash/theme-colors', styles);
});

void test('important is rejected even on an otherwise allowed theme declaration', async () => {
  await rejects('.root { color: var(--text) !important; }', 'ash/no-important');
  await rejects(':root { --canvas: #fff !important; }', 'ash/no-important', file('src/styles.css'));
});

function declaration(entry, important) {
  const rule = `${entry.selector} { ${entry.prop}: ${entry.value}${important ? ' !important' : ''}; }`;
  return entry.within ? `${entry.within} { ${rule} }` : rule;
}
for (const [policy, important] of [
  ['ash/theme-colors', false],
  ['ash/no-important', true],
]) {
  void test(`${policy} exceptions are exact declarations, not file/selector baselines`, async (t) => {
    for (const entry of config.rules[policy][1].exceptions) {
      await t.test(`${entry.selector}: ${entry.prop}`, async () => {
        await accepts(declaration(entry, important), entry.file);
        await rejects(declaration(entry, important), policy, component);
        await rejects(declaration({ ...entry, selector: '.unregistered' }, important), policy, entry.file);
        await rejects(declaration({ ...entry, prop: 'color' }, important), policy, entry.file);
        await rejects(
          declaration({ ...entry, value: important ? 'initial' : 'red' }, important),
          policy,
          entry.file,
        );
        await rejects(
          declaration({ ...entry, within: '@media (min-width: 1px)' }, important),
          policy,
          entry.file,
        );
      });
    }
  });
}

void test('CSS Modules reject IDs including IDs hidden in global and functional selectors', async () => {
  for (const selector of [
    '#root',
    ':global(#root) .root',
    '.root :is(#root, .child)',
    ':where(#root) .root',
  ]) {
    await rejects(`${selector} { color: var(--text); }`, 'selector-max-id');
  }
  await accepts('#root { color: var(--text); }', file('src/styles.css'));
  // Scoped legacy class adapters remain allowed; lint cannot infer component ownership.
  await accepts('.root :global(.legacy-child) { color: var(--text); }');
});

void test('rejects common invalid CSS without enforcing unrelated stylistic rewrites', async () => {
  for (const [code, rule] of [
    ['.root { colro: inherit; }', 'property-no-unknown'],
    ['.root { display: definitely-not-a-display; }', 'declaration-property-value-no-unknown'],
    ['.root { color: #12; }', 'color-no-invalid-hex'],
    ['.root { width: 2pxx; }', 'unit-no-unknown'],
    ['.root { width: unknown-function(2px); }', 'function-no-unknown'],
    ['.root { color: var(--text); color: var(--text); }', 'declaration-block-no-duplicate-properties'],
    ['.root { --size: 1px; --size: 2px; }', 'declaration-block-no-duplicate-custom-properties'],
    ['.root:unknown-pseudo { color: inherit; }', 'selector-pseudo-class-no-unknown'],
    ['@unknown-rule { .root { color: inherit; } }', 'at-rule-no-unknown'],
    ['.root {}', 'block-no-empty'],
  ])
    await rejects(code, rule);
  await accepts(
    '.root { display: -webkit-box; display: flex; width: calc(100% - 1px); color: var(--text); }',
  );
});

void test('disable comments cannot silence policy violations', async () => {
  await rejects(
    '/* stylelint-disable -- not an approved exception */\n.root { color: red !important; }',
    'ash/theme-colors',
  );
  await rejects(
    '/* stylelint-disable ash/no-important -- local workaround */\n.root { display: none !important; }',
    'ash/no-important',
  );
  await rejects(
    '/* stylelint-disable property-no-unknown -- typo workaround */\n.root { colro: inherit; }',
    'property-no-unknown',
  );
});
