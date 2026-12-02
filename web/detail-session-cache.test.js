import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import {
  conversationTurn,
  makeTurnSession,
  messageItem,
  mockTurnConversation,
  toolItem,
  waitForApp,
} from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const turn = conversationTurn('cached-tool-turn');
  const tool = toolItem(turn.id, 'cached-tool', 0, {
    name: 'bash',
    description: 'Read cached details',
    input: { command: 'printf cached' },
    result: { Ok: { text: 'Cached tool result', attachments: [] } },
  });
  const other = makeTurnSession('cache-other', 'render-project', { title: 'Other session' });
  const fixture = await mockTurnConversation(page, {
    relatedSessions: [other],
    turns: [turn],
    items: [tool.item, messageItem(turn.id, 'cached-answer', 1, 'Answer remains available')],
    details: [tool.detail],
  });
  const reads = () => fixture.sockets.calls.filter((call) => call.method === 'session/itemDetail');
  await page.goto(`${server.resolvedUrls.local[0]}sessions/${fixture.session.id}`);
  await waitForApp(page);
  const entry = page.locator(`[data-turn="${turn.id}"]`);
  async function openTool() {
    const process = entry.getByRole('button', { name: '展开执行过程', exact: true });
    if (await process.count()) await process.click();
    const group = entry.getByRole('button', { name: '展开过程分组', exact: true });
    if (await group.count()) await group.click();
    const button = entry.locator('[data-item="cached-tool"] .tool-name');
    await button.waitFor();
    if ((await button.getAttribute('aria-expanded')) === 'false') await button.click();
  }
  await openTool();
  await entry.getByText('Cached tool result', { exact: true }).waitFor();
  assert.equal(reads().length, 1, 'Initial expansion fetches the confirmed detail once');
  assert.deepEqual(reads()[0].params, {
    observed_session_id: fixture.session.id,
    session_id: fixture.session.id,
    branch_id: fixture.session.selected_branch_id,
    item_id: tool.item.id,
  });
  await page.locator(`[data-sidebar-projects] .session-row[data-session="${other.id}"]`).first().click();
  await page.locator(`.conversation-pane[data-session="${other.id}"][data-ready="true"]`).waitFor();
  await page.evaluate(() => {
    window.detailLoadingFrames = [];
    const inspect = () => {
      const card = document.querySelector('[data-item="cached-tool"] .tool-card');
      if (card?.querySelector('.tool-card-body .loading-spinner')) window.detailLoadingFrames.push('spinner');
    };
    window.detailLoadingObserver = new MutationObserver((records) => {
      for (const record of records) {
        for (const node of record.addedNodes) {
          if (
            node.nodeType === Node.ELEMENT_NODE &&
            node.closest('[data-item="cached-tool"] .tool-card-body') &&
            (node.matches('.loading-spinner') || node.querySelector('.loading-spinner'))
          )
            window.detailLoadingFrames.push('spinner');
        }
      }
      inspect();
    });
    window.detailLoadingObserver.observe(document.body, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
    });
    inspect();
  });
  await page
    .locator(`[data-sidebar-projects] .session-row[data-session="${fixture.session.id}"]`)
    .first()
    .click();
  await page.locator(`.conversation-pane[data-session="${fixture.session.id}"][data-ready="true"]`).waitFor();
  await openTool();
  await entry.getByText('Cached tool result', { exact: true }).waitFor();
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.deepEqual(
    await page.evaluate(() => {
      window.detailLoadingObserver.disconnect();
      return window.detailLoadingFrames;
    }),
    [],
    'Returning to confirmed detail never displays a loading state',
  );
  assert.equal(reads().length, 1, 'Returning to confirmed detail does not repeat the detail RPC');
  assert.deepEqual(errors, []);
  console.log(
    'Confirmed tool detail stays cached without a loading flash or duplicate RPC across session switches',
  );
} finally {
  await browser?.close();
  await server.close();
}
