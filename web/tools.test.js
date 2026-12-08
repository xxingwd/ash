import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

// Real production ToolDetail; only the Item-detail read boundary is deterministic.
const entry = fileURLToPath(new URL('./tool-items-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'tool-items-test',
      resolveId: (id) => (id === 'virtual:tool-items.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { render } from 'solid-js/web';
import { createSignal, For } from 'solid-js';
import { Router, Route } from '@solidjs/router';
import { ToolDetail } from '/src/components/tool-call';
import { facts, itemContent } from '/src/store';
import { subscriptions } from '/src/subscriptions';
import { bindActions } from '/src/actions';
import '/src/theme';
import '/src/styles.css';
const [items, setItems] = createSignal([
  ['bash','bash','printf 参数中🙂', null],
  ['grep','grep','needle · *.rs', null],
  ['glob','glob','**/*.rs', null],
  ['mcp','mcp__fixture__query','query: project notes', null],
  ['read','read','/fixture/README.md', {kind:'file',path:'/fixture/README.md',line:10,limit:3,read:true}],
  ['web','webfetch','https://example.org', {kind:'url',url:'https://example.org'}],
  ['failed','bash','false', null],
  ['retry','bash','pwd', null],
  ['null','custom','null input', null],
  ['image','custom','image output', null],
  ['unsafe','webfetch','javascript:alert(1)', null],
  ['delay-fast','custom','fast request', null],
  ['delay-slow','custom','slow request', null],
].map(([id,name,description,resource]) => ({id,turn_id:'turn',position:0,durability:'confirmed',body:{kind:'tool',call_id:id,name,description,resource,phase:id==='bash'?'preparing':id==='failed'?'failed':'finished',waiting_for_agent:false}})));
const details = new Map(items().map(item => [item.id, {id:item.id,turn_id:'turn',position:0,durability:item.id==='bash'?'temporary':'confirmed',body:{kind:'tool',call_id:item.id,name:item.body.name,input:item.id==='bash'?null:{pattern:'full private parameter'},result:item.id==='bash'?null:item.id==='failed'?{Err:'command exited with 1'}:{Ok:{text:item.id==='web'?'# Retrieved page':'Historical tool output',attachments:[]}}}}]));
details.get('web').body.result = {Ok:{text:'# Retrieved page\\n\\n~~~text\\n' + Array.from({length:50},(_,i)=>'code line '+i).join('\\n') + '\\n~~~',attachments:[]}};
details.get('mcp').body.input = {query:'project notes',large:'private '.repeat(200000)};
details.get('null').body.input = null;
details.get('image').body.result = {Ok:{text:'',attachments:[{Text:'Image caption'},{Image:{media_type:'image/png',data:[]}}]}};
window.toolReads = [];
window.toolReleases = [];
window.releaseTool = {};
const attempts = new Map();
facts.sessions.set('session', {selected_branch_id:'branch'});
subscriptions.identity = () => 'fixture';
subscriptions.retainDetail = (_observed, _session, id) => ({
  load: async () => {
    window.toolReads.push(id);
    const attempt = (attempts.get(id) ?? 0) + 1;
    attempts.set(id, attempt);
    if (id === 'retry' && attempt === 1) throw new Error('Temporary detail failure');
    if (id.startsWith('delay-')) await new Promise(resolve => { window.releaseTool[id] = resolve; });
    facts.content('session').details.put('branch', details.get(id));
    itemContent.publish();
  },
  release: () => window.toolReleases.push(id),
});
window.advanceTool = (phase) => {
  setItems(items => items.map(item => item.id === 'bash' ? {...item,durability:phase==='finished'?'confirmed':'temporary',body:{...item.body,phase}} : item));
  const detail = details.get('bash');
  details.set('bash', {...detail,durability:phase==='finished'?'confirmed':'temporary',body:{...detail.body,input:{command:'printf 参数中🙂'},result:phase==='finished'?{Ok:{text:'Tool finished 中🙂',attachments:[]}}:null}});
  facts.content('session').details.put('branch', details.get('bash'));
  itemContent.publish();
};
bindActions({copyText: async text => {window.copiedToolText=text; return true;}});
function Fixture() {
  return <main style={{width:'100%',padding:'16px'}}><For each={items().map(item => item.id)}>{id =>
    <div data-tool-id={id}><ToolDetail observed="session" sessionId="session" item={items().find(item => item.id===id)} visible={true} directory="/fixture" expanded={new Set()} /></div>
  }</For></main>;
}
render(() => <Router><Route path="*all" component={Fixture} /></Router>, document.getElementById('root'));
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__tool-items', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><body><div id="root"></div><script type="module" src="/@id/virtual:tool-items.tsx"></script></body></html>',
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
  for (const width of [1440, 375, 320, 812])
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      await page.route('**/api/session/attachment?**', (route) => {
        const url = new URL(route.request().url());
        assert.equal(url.searchParams.get('item_id'), 'image');
        assert.equal(url.searchParams.get('content_index'), '1');
        return route.fulfill({
          contentType: 'image/png',
          body: Buffer.from(
            'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jL1sAAAAASUVORK5CYII=',
            'base64',
          ),
        });
      });
      await page.goto(`${server.resolvedUrls.local[0]}__tool-items`);
      await page.evaluate((theme) => {
        document.documentElement.dataset.theme = theme;
        window.dispatchEvent(new Event('ash-theme-change'));
      }, colorScheme);
      const bash = page.locator('[data-tool-id="bash"]');
      await bash.locator('.tool-summary-text').getByText('printf 参数中🙂', { exact: true }).waitFor();
      for (const [id, preview] of [
        ['grep', 'needle · *.rs'],
        ['glob', '**/*.rs'],
        ['mcp', 'query: project notes'],
      ])
        assert.equal(await page.locator(`[data-tool-id="${id}"] .tool-summary-text`).innerText(), preview);
      assert.equal(await page.locator('[data-tool-id="read"] .tool-file').innerText(), 'README.md:10–12');
      assert.equal(
        await page.locator('[data-tool-id="unsafe"] a').count(),
        0,
        'a non-resource summary never becomes a URL',
      );
      assert.deepEqual(
        await page.evaluate(() => window.toolReads),
        [],
        'collapsed previews never read full arguments',
      );
      if (width === 1440 && colorScheme === 'light') {
        const fast = page.locator('[data-tool-id="delay-fast"]');
        await fast.locator('.tool-name').click();
        await page.waitForFunction(() => !!window.releaseTool['delay-fast']);
        assert.equal(
          await fast.locator('.loading-spinner').count(),
          0,
          'fast detail read starts without a spinner',
        );
        await page.evaluate(() => window.releaseTool['delay-fast']());
        await fast.locator('.tool-input pre').waitFor();
        assert.equal(
          await fast.locator('.loading-spinner').count(),
          0,
          'fast detail read completes without a spinner',
        );

        const slow = page.locator('[data-tool-id="delay-slow"]');
        await slow.locator('.tool-name').click();
        await page.waitForFunction(() => !!window.releaseTool['delay-slow']);
        assert.equal(
          await slow.locator('.loading-spinner').count(),
          0,
          'slow detail has no immediate spinner',
        );
        await slow.locator('.loading-spinner').waitFor();
        await page.evaluate(() => window.releaseTool['delay-slow']());
        await slow.locator('.tool-input pre').waitFor();
        assert.equal(await slow.locator('.loading-spinner').count(), 0, 'spinner clears when detail arrives');
      }
      await bash.locator('.tool-name').click();
      await bash.getByRole('status').getByText('等待执行…').waitFor();
      assert.equal(await bash.locator('.tool-input').count(), 0, 'preparing has no invented input');
      await page.evaluate(() => window.advanceTool('running'));
      const input = bash.locator('.tool-input pre');
      await input.getByText('printf 参数中🙂', { exact: false }).waitFor();
      const inputNode = await input.elementHandle();
      const control = bash.getByRole('button', { name: '复制输入', exact: true });
      await control.focus();
      await input.evaluate((node) => {
        const text = node.firstChild;
        getSelection().setBaseAndExtent(text, 2, text, Math.min(text.length, 18));
        window.savedToolSelection = {
          anchor: getSelection().anchorNode,
          focus: getSelection().focusNode,
          start: getSelection().anchorOffset,
          end: getSelection().focusOffset,
          text: getSelection().toString(),
        };
        window.toolInputDisconnected = false;
        window.toolObserver = new MutationObserver((records) => {
          if (records.some((record) => [...record.removedNodes].some((removed) => removed.contains(node))))
            window.toolInputDisconnected = true;
        });
        window.toolObserver.observe(document.querySelector('#root'), { childList: true, subtree: true });
      });
      await page.evaluate(() => window.advanceTool('finished'));
      await bash.locator('.tool-output pre').getByText('Tool finished 中🙂', { exact: true }).waitFor();
      assert.equal(await inputNode.evaluate((node) => node.isConnected), true);
      assert.deepEqual(
        await page.evaluate(() => {
          window.toolObserver.disconnect();
          const saved = window.savedToolSelection,
            selection = getSelection();
          return {
            same:
              saved.anchor === selection.anchorNode &&
              saved.focus === selection.focusNode &&
              saved.start === selection.anchorOffset &&
              saved.end === selection.focusOffset &&
              saved.text === selection.toString(),
            disconnected: window.toolInputDisconnected,
          };
        }),
        { same: true, disconnected: false },
        'tool completion keeps the input DOM and exact selection',
      );
      assert.equal(
        await control.evaluate((node) => node === document.activeElement),
        true,
        'completion keeps focus',
      );
      await page.evaluate(() => getSelection().removeAllRanges());
      await control.click();
      assert.equal(
        await page.evaluate(() => window.copiedToolText),
        JSON.stringify({ command: 'printf 参数中🙂' }, null, 2),
      );
      await bash.getByRole('button', { name: '复制输出', exact: true }).click();
      assert.equal(await page.evaluate(() => window.copiedToolText), 'Tool finished 中🙂');
      const mcp = page.locator('[data-tool-id="mcp"]');
      await mcp.locator('.tool-name').click();
      await mcp.locator('.tool-input pre').waitFor();
      assert.ok(
        (await mcp.locator('.tool-input pre').innerText()).length > 1000000,
        'expanded arguments remain complete',
      );
      await mcp.getByRole('button', { name: '复制输入', exact: true }).click();
      assert.equal(
        await page.evaluate(() => window.copiedToolText),
        JSON.stringify({ query: 'project notes', large: 'private '.repeat(200000) }, null, 2),
      );
      await mcp.locator('.tool-name').click();
      const scalar = page.locator('[data-tool-id="null"]');
      await scalar.locator('.tool-name').click();
      await scalar.locator('.tool-input pre').getByText('null', { exact: true }).waitFor();
      const image = page.locator('[data-tool-id="image"]');
      await image.locator('.tool-name').click();
      await image.getByText('Image caption', { exact: true }).waitFor();
      await image.locator('img').scrollIntoViewIfNeeded();
      await page.waitForFunction(
        () => document.querySelector('[data-tool-id="image"] img')?.naturalWidth === 1,
      );
      const failed = page.locator('[data-tool-id="failed"]');
      await failed.locator('.tool-name').click();
      await failed.getByRole('alert').getByText('command exited with 1', { exact: true }).waitFor();
      const web = page.locator('[data-tool-id="web"]');
      await web.locator('.tool-name').click();
      await web
        .locator('.tool-output .markdown')
        .getByRole('heading', { name: 'Retrieved page', exact: true })
        .waitFor();
      const code = web.locator('.code-block');
      await code.waitFor();
      assert.deepEqual(
        await code.evaluate((node) => ({
          height: getComputedStyle(node).maxHeight,
          padding: getComputedStyle(node).padding,
        })),
        { height: 'none', padding: '8px 10px' },
        'Markdown detail owns natural-height compact code without ancestor overrides',
      );
      const retry = page.locator('[data-tool-id="retry"]');
      await retry.locator('.tool-name').click();
      await retry.getByRole('alert').getByText('Temporary detail failure', { exact: false }).waitFor();
      assert.equal(await page.evaluate(() => window.toolReads.filter((id) => id === 'retry').length), 1);
      await retry.getByRole('button', { name: '重试', exact: true }).click();
      await retry.locator('.tool-output pre').getByText('Historical tool output', { exact: true }).waitFor();
      assert.equal(await page.evaluate(() => window.toolReads.filter((id) => id === 'retry').length), 2);
      await bash.locator('.tool-name').click();
      await bash.locator('.tool-card-body').waitFor({ state: 'hidden' });
      assert.ok(
        (await page.evaluate(() => window.toolReleases)).includes('bash'),
        'collapse releases detail demand',
      );
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth);
      assert.equal(overflow, false, 'tool headers and details fit the viewport');
      assert.deepEqual(errors, []);
      await page.screenshot({ path: `/tmp/ash-tool-items-${width}-${colorScheme}.png`, fullPage: true });
      await page.close();
      console.log(`Tool Items: ${width}px ${colorScheme} passed`);
    }
} finally {
  await browser?.close();
  await server.close();
}
