import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

// Mount the production Item component with native Item overviews and detail leases.
// The process, not each Thinking item, owns vertical scrolling in the current UI.
const entry = fileURLToPath(new URL('./thinking-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'thinking-fixture',
      resolveId: (id) => (id === 'virtual:thinking-fixture.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { render } from 'solid-js/web';
import { createSignal } from 'solid-js';
import { Router, Route } from '@solidjs/router';
import { ItemStep } from '/src/components/step';
import { SessionPaneContext } from '/src/session-context';
import { facts, itemContent } from '/src/store';
import { subscriptions } from '/src/subscriptions';
import '/src/theme';
import '/src/styles.css';
const text = Array.from({length: 60}, (_, i) => 'Thinking line ' + i).join('\\n\\n');
const [item, setItem] = createSignal({id:'thought',turn_id:'turn',position:0,durability:'temporary',body:{kind:'reasoning',text,elapsed_seconds:2,finished:false}});
facts.sessions.set('session', {selected_branch_id:'branch'});
subscriptions.identity = () => 'fixture';
subscriptions.retainDetail = () => ({load: async () => {}, release: () => {}});
const pane = {paneId:'primary', domId: id => id, itemDomId: id => id, target: () => ({kind:'empty'}), reading: () => ({}), readOnly: () => false, refs:{}};
window.updateThought = (value) => setItem(old => ({...old, ...value, body:{...old.body,...value.body}}));
window.publishThoughtDetail = (text) => {facts.content('session').details.put('branch',{...item(),body:{...item().body,text}}); itemContent.publish();};
function Fixture() { return <SessionPaneContext.Provider value={pane}><main class="conversation" id="conversation"><div class="process-window" id="process" style="height: 280px; overflow: auto"><ItemStep observed="session" sessionId="session" item={item()} running={true} expanded={new Set()} process={true} /></div></main></SessionPaneContext.Provider>; }
render(() => <Router><Route path="*all" component={Fixture} /></Router>, document.getElementById('root'));
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__thinking', (_req, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><body><div id="root"></div><script type="module" src="/@id/virtual:thinking-fixture.tsx"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      try {
        await page.goto(`${server.resolvedUrls.local[0]}__thinking`);
        const item = page.locator('[data-item="thought"]');
        const control = item.getByRole('button', { name: 'Thinking · 2s' });
        await control.waitFor();
        assert.equal(await control.getAttribute('aria-expanded'), 'true', 'live Thinking starts expanded');
        await item.getByText('Thinking line 59', { exact: true }).waitFor();
        const process = page.locator('#process');
        assert.ok(
          await process.evaluate((node) => node.scrollHeight > node.clientHeight),
          'process owns the vertical overflow',
        );
        assert.equal(
          await item.locator('.thought-scroll').count(),
          0,
          'Thinking has no nested vertical viewport',
        );
        await process.evaluate((node) => {
          node.scrollTop = 100;
        });
        const before = await process.evaluate((node) => node.scrollTop);
        const paragraph = item.getByText('Thinking line 10', { exact: true });
        const saved = await paragraph.elementHandle();
        await page.evaluate(() =>
          window.updateThought({
            body: {
              text: Array.from({ length: 61 }, (_, i) => 'Thinking line ' + i).join('\n\n'),
              elapsed_seconds: 3,
            },
          }),
        );
        await item.getByText('Thinking line 60', { exact: true }).waitFor();
        assert.ok(
          await saved.evaluate((node) => node.isConnected),
          'streaming retains the existing paragraph',
        );
        assert.equal(
          await process.evaluate((node) => node.scrollTop),
          before,
          'streaming does not move a paused reader',
        );
        const updatedControl = item.getByRole('button', { name: 'Thinking · 3s' });
        await updatedControl.focus();
        await updatedControl.press('Enter');
        assert.equal(await updatedControl.getAttribute('aria-expanded'), 'false');
        await item.getByText('Thinking line 60', { exact: true }).waitFor({ state: 'detached' });
        await page.evaluate(() => window.updateThought({ body: { text: 'Still thinking', finished: true } }));
        assert.equal(
          await updatedControl.getAttribute('aria-expanded'),
          'false',
          'manual collapse survives a reasoning update',
        );
        assert.ok(
          await updatedControl.evaluate((node) => node === document.activeElement),
          'closing retains keyboard focus',
        );
        await updatedControl.press('Space');
        assert.equal(await updatedControl.getAttribute('aria-expanded'), 'true');
        await item.getByText('Still thinking', { exact: true }).waitFor();
        assert.ok(
          await updatedControl.evaluate((node) => node === document.activeElement),
          'reopening retains keyboard focus',
        );
        // Fenced reasoning uses natural vertical height but retains its horizontal
        // code scrollport and text identity while streamed content grows.
        const codeText =
          '```text\n' +
          Array.from({ length: 60 }, (_, i) => `Line ${i}: ${'wide code '.repeat(24)}`).join('\n');
        await page.evaluate((text) => window.updateThought({ body: { text } }), codeText);
        const code = item.locator('.code-block');
        await code.waitFor();
        assert.ok(
          await code.evaluate((node) => node.scrollWidth > node.clientWidth),
          'wide code scrolls horizontally',
        );
        await code.evaluate((node) => {
          node.scrollLeft = 60;
        });
        const codeNode = await code.elementHandle();
        await code.evaluate((node) => {
          const text = node.querySelector('code').firstChild;
          getSelection().setBaseAndExtent(text, 0, text, 6);
          window.thoughtSelection = { text, value: getSelection().toString() };
        });
        const left = await code.evaluate((node) => node.scrollLeft);
        await page.evaluate(
          (text) => window.updateThought({ body: { text: text + '\nLast streamed code line' } }),
          codeText,
        );
        await code.getByText('Last streamed code line', { exact: false }).waitFor();
        assert.ok(
          await codeNode.evaluate((node) => node.isConnected),
          'streaming retains the fenced code node',
        );
        assert.ok(
          await page.evaluate(() => {
            const selection = getSelection(),
              saved = window.thoughtSelection;
            return (
              saved.text.isConnected &&
              selection.anchorNode === saved.text &&
              selection.focusNode === saved.text &&
              selection.anchorOffset === 0 &&
              selection.focusOffset === 6 &&
              selection.toString() === saved.value
            );
          }),
          'streaming preserves the exact code selection',
        );
        assert.equal(
          await code.evaluate((node) => node.scrollLeft),
          left,
          'streaming retains horizontal reading offset',
        );
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  console.log('Native Thinking Item streaming, process scrolling and keyboard disclosure pass');
} finally {
  await browser?.close();
  await server.close();
}
