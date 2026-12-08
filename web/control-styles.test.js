import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

const entry = fileURLToPath(new URL('./control-styles-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'control-styles-test',
      resolveId: (id) => (id === 'virtual:control-styles.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { render } from 'solid-js/web';
import { createSignal, For } from 'solid-js';
import { Router, Route } from '@solidjs/router';
import { TextField } from '@kobalte/core/text-field';
import { IconButton } from '/src/components/icon-button';
import { Icon } from '/src/components/icon';
import { SelectField } from '/src/components/select-field';
import { FormField } from '/src/components/form-field';
import { CheckField } from '/src/components/check-field';
import { SwitchField } from '/src/components/switch-field';
import { ItemStep } from '/src/components/step';
import { SessionPaneContext } from '/src/session-context';
import { conversationItem, conversationTurn, toolItem } from '/test-fixtures/conversation.js';
import { MessageStatus } from '/src/components/message-status';
import '/src/theme';
import '/src/form-controls.css';
import '/src/styles.css';
import '/src/settings.css';
const pane = {paneId:'primary', domId: id => id, itemDomId: id => id, target: () => ({kind:'empty'}), reading: () => ({}), readOnly: () => false, refs:{}};
const expanded = new Set();
function Fixture() {
  const [live,setLive] = createSignal(true);
  const [disabled,setDisabled] = createSignal(false);
  window.disableControls = setDisabled;
  window.finishControls = () => setLive(false);
  return <SessionPaneContext.Provider value={pane}>
    <For each={['plain','settings']} >{context => <section id={context} class={context === 'settings' ? 'settings-dialog' : ''}>
      <IconButton aria-label={context + ' action'}><Icon name="refresh" /></IconButton>
      <IconButton class="layout-hook" aria-label={context + ' layout action'}><Icon name="refresh" /></IconButton>
      <FormField disabled={disabled()} label={context + ' field'} value="draft"><TextField.Input /></FormField>
      <TextField class="dialog-field" disabled={disabled()}><TextField.Label>{context + ' regular'}</TextField.Label><TextField.Input value="regular draft" /></TextField>
      <SelectField label={context + ' choice'} options={[{value:'a',label:'Alpha'},{value:'b',label:'Beta'}]} value="a" onChange={() => {}} />
      <CheckField label={context + ' checkbox'} checked={true} onChange={() => {}} />
      <SwitchField label={context + ' switch'} checked={true} onChange={() => {}} />
    </section>}</For>
    <input id="explicit-field" class="text-input" disabled={disabled()} aria-label="explicit field" />
    <div class="composer" id="composer-fixture"><textarea disabled={disabled()} aria-label="composer field" /></div>
    <div id="raw"><input disabled aria-label="raw field" /><input disabled type="file" /><input disabled type="checkbox" /></div>
    <div id="status"><MessageStatus turn={conversationTurn('turn', {sessionId:'s', running:live()})} toggle={false} open={false} onToggle={() => {}} /></div>
    <ItemStep observed="s" sessionId="s" running={live()} expanded={expanded} item={toolItem('turn', 'tool', 0, {name:'bash', description:'sleep 100', phase:live() ? 'running' : 'finished'}).item} />
    <ItemStep observed="s" sessionId="s" running={live()} expanded={expanded} item={conversationItem('turn', 'summary', 1, {kind:'summary', phase:live() ? 'running' : 'finished', text:live() ? '' : 'summary'}, live() ? 'temporary' : 'confirmed')} />
  </SessionPaneContext.Provider>;
}
render(() => <Router><Route path="*all" component={Fixture} /></Router>,document.getElementById('root'));
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__control-styles', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><body><div id="root"></div><script type="module" src="/@id/virtual:control-styles.tsx"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});
const metrics = (locator) =>
  locator.evaluate((node) => {
    const css = getComputedStyle(node);
    return {
      width: node.getBoundingClientRect().width,
      height: node.getBoundingClientRect().height,
      padding: css.padding,
      radius: css.borderRadius,
      fontSize: css.fontSize,
      background: css.backgroundColor,
      outline: css.outlineStyle,
      opacity: css.opacity,
      cursor: css.cursor,
    };
  });
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375])
    for (const theme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme: theme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      try {
        await page.goto(`${server.resolvedUrls.local[0]}__control-styles`);
        await page.waitForFunction(() => !!window.finishControls);
        await page.evaluate((theme) => (document.documentElement.dataset.theme = theme), theme);
        const touch = width === 375;
        for (const context of ['plain', 'settings']) {
          const icon = page.getByRole('button', { name: context + ' action', exact: true });
          assert.equal(
            (await metrics(icon)).height,
            touch ? 44 : 30,
            'Default IconButton is complete without a class',
          );
          const layoutAction = page.getByRole('button', { name: context + ' layout action', exact: true });
          assert.deepEqual(
            await metrics(layoutAction),
            await metrics(icon),
            'A caller layout class preserves the complete ordinary skin',
          );
          assert.equal(await layoutAction.evaluate((node) => node.classList.contains('layout-hook')), true);
          const field = page.getByRole('textbox', { name: context + ' field', exact: true });
          const regular = page.getByRole('textbox', { name: context + ' regular', exact: true });
          assert.equal((await metrics(field)).height, touch ? 44 : 30);
          assert.equal((await metrics(regular)).height, touch ? 44 : 36);
          assert.equal((await metrics(regular)).padding, '7px 10px');
          for (const input of [field, regular]) {
            const before = await metrics(input);
            await input.focus();
            const after = await metrics(input);
            assert.equal(after.height, before.height);
            assert.equal(after.padding, before.padding);
            assert.equal(after.radius, before.radius);
            assert.equal(after.outline, 'none');
            assert.notEqual(after.background, before.background, 'Focus changes only the field surface');
            assert.equal(await input.inputValue(), input === field ? 'draft' : 'regular draft');
          }
          const select = page.locator(`button[aria-label="${context} choice"]`);
          assert.equal((await metrics(select)).height, touch ? 44 : 30);
          const before = await metrics(select);
          await select.focus();
          assert.equal((await metrics(select)).height, before.height);
          assert.equal((await metrics(select)).outline, 'solid', 'Keyboard focus remains visible');
          await select.click();
          await page.getByRole('option', { name: 'Beta', exact: true }).click();
          await page.waitForFunction(
            (label) => document.activeElement?.getAttribute('aria-label') === label,
            context + ' choice',
          );
          assert.equal(await page.getByRole('checkbox', { name: context + ' checkbox' }).isChecked(), true);
          assert.equal(await page.getByRole('switch', { name: context + ' switch' }).isChecked(), true);
        }
        const disabledFields = page.locator(
          '#plain .form-field > input, #plain .dialog-field > input, #explicit-field, #composer-fixture textarea',
        );
        const beforeDisabled = await disabledFields.evaluateAll((nodes) =>
          nodes.map((node) => node.getBoundingClientRect().height),
        );
        await page.evaluate(() => window.disableControls(true));
        for (const input of await disabledFields.all()) {
          assert.equal(await input.isDisabled(), true);
          const css = await metrics(input);
          assert.equal(css.opacity, '0.4', 'Text controls retain their owned disabled opacity');
          assert.equal(css.cursor, 'not-allowed', 'Text controls retain their owned disabled cursor');
        }
        assert.deepEqual(
          await disabledFields.evaluateAll((nodes) =>
            nodes.map((node) => node.getBoundingClientRect().height),
          ),
          beforeDisabled,
          'Disabling text controls preserves geometry',
        );
        for (const input of await page.locator('#raw input').all()) {
          const css = await metrics(input);
          assert.equal(
            css.opacity,
            '1',
            'Unowned native/special inputs do not inherit text disabled opacity',
          );
          assert.notEqual(
            css.cursor,
            'not-allowed',
            'Unowned native/special inputs keep their native cursor',
          );
        }
        await page.evaluate(() => window.disableControls(false));
        for (const input of await disabledFields.all()) assert.equal((await metrics(input)).opacity, '1');
        for (const selector of ['#raw input', '#plain input[type="checkbox"]']) {
          for (const input of await page.locator(selector).all()) {
            const css = await metrics(input);
            assert.notEqual(
              css.radius,
              '7px',
              'Native/special inputs do not acquire regular text-field skin',
            );
          }
        }
        for (const reducedMotion of ['no-preference', 'reduce']) {
          await page.emulateMedia({ reducedMotion });
          for (const selector of [
            '#status .message-result',
            '.tool-card-header',
            '[data-item="summary"] > :first-child',
          ]) {
            const css = await page.locator(selector).evaluate((node) => {
              const css = getComputedStyle(node);
              return {
                animation: css.animationName,
                fill: css.webkitTextFillColor,
                color: css.color,
                background: css.backgroundImage,
              };
            });
            assert.equal(css.animation, reducedMotion === 'reduce' ? 'none' : 'ash-text-shimmer', selector);
            assert.equal(css.background === 'none', reducedMotion === 'reduce', selector);
            assert.equal(css.fill, reducedMotion === 'reduce' ? css.color : 'rgba(0, 0, 0, 0)', selector);
          }
        }
        await page.emulateMedia({ forcedColors: 'active', reducedMotion: 'no-preference' });
        const field = page.getByRole('textbox', { name: 'plain field', exact: true });
        await field.focus();
        assert.equal(
          (await metrics(field)).outline,
          'solid',
          'Forced colors restores a system field focus ring',
        );
        for (const selector of [
          '#status .message-result',
          '.tool-name',
          '[data-item="summary"] > :first-child',
        ]) {
          assert.equal(
            await page.locator(selector).evaluate((node) => getComputedStyle(node).animationName),
            'none',
          );
          assert.notEqual(
            await page.locator(selector).evaluate((node) => getComputedStyle(node).webkitTextFillColor),
            'rgba(0, 0, 0, 0)',
          );
        }
        await page.emulateMedia({ forcedColors: 'none' });
        await page.evaluate(() => window.finishControls());
        for (const selector of ['.tool-name', '[data-item="summary"] > :first-child'])
          assert.equal(
            await page.locator(selector).evaluate((node) => getComputedStyle(node).animationName),
            'none',
            'Completed labels stop shimmering',
          );
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  console.log(
    'Shared control ownership: dimensions, focus geometry, settings isolation, special inputs and live tool/summary/status shimmer pass in both themes/sizes, reduced motion and forced colors.',
  );
} finally {
  await browser?.close();
  await server.close();
}
