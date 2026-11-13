import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { makeSession } from './test-helpers.js';

const project = { id: 'tree-project', directory: '/fixture/tree', name: 'Tree', archived: false };
const sessions = [
  makeSession('root', project.id, { name: 'Root' }),
  makeSession('child', project.id, { parent_id: 'root', root_id: 'root', name: 'Child' }),
  makeSession('leaf', project.id, { parent_id: 'child', root_id: 'root', name: 'Leaf' }),
];
const communications = Array.from({ length: 8 }, (_, index) => ({
  id: `communication-${index}`,
  session_id: 'root',
  source: { session_id: 'child', message_id: `source-${index}`, part_id: null },
  queue: { kind: 'queued' },
  text: `Message ${index}`,
  created_at: '2026-11-10T00:00:00Z',
}));
const entry = fileURLToPath(new URL('./agent-tree-motion-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'agent-tree-motion-test',
      resolveId: (id) => (id === 'virtual:agent-tree-motion-test.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { render } from 'solid-js/web';
import { Sidebar } from '/src/components/sidebar.tsx';
import { AgentPanel } from '/src/components/agent-panel.tsx';
import { facts, projectRegistry, agents, projects } from '/src/store';
import { openDrawer, closeDrawer } from '/src/overlays';
import '/src/theme';
import '/src/styles.css';
import '/src/workspace.css';
projectRegistry.set(${JSON.stringify(project.id)}, ${JSON.stringify(project)});
for (const session of ${JSON.stringify(sessions)}) facts.sessions.set(session.id, session);
for (const message of ${JSON.stringify(communications)}) facts.communications.set(message.id, message);
window.treeFixture = {
  openSidebar: () => openDrawer('projects'),
  closeSidebar: closeDrawer,
  update: () => {
    const view = facts.sessions.get('child');
    facts.sessions.set('child', { ...view, name: 'Updated Child', revision: '2' });
    agents.publish();
    projects.publish();
  },
};
render(() => <><Sidebar /><main><AgentPanel sessionId="root" /></main></>, document.getElementById('fixture'));
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__agent-tree-motion', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><head><style>#fixture { display:flex; height:100dvh; } main { width:min(360px,100%); min-width:0; margin-left:auto; } .left-rail { width:260px; } </style></head><body><div id="fixture"></div><script type="module" src="/@id/virtual:agent-tree-motion-test.tsx"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});

const finishAnimations = (locator) =>
  locator.evaluate((node) => node.getAnimations().forEach((animation) => animation.finish()));
const animationName = (locator) => locator.evaluate((node) => getComputedStyle(node).animationName);
const enteringChild = (content) => content.locator(':scope > *').first();

async function checkDisclosure(page, trigger, content, reducedMotion, initiallyOpen) {
  const icon = trigger.locator('svg');
  assert.equal(
    await icon.evaluate((node) => getComputedStyle(node).transitionDuration),
    reducedMotion ? '0s' : '0.18s',
  );
  const triggerNode = await trigger.elementHandle();
  await trigger.focus();
  await page.keyboard.press('Enter');
  assert.equal(await trigger.getAttribute('aria-expanded'), String(!initiallyOpen));
  assert.equal(await content.evaluate((node) => node.hidden), initiallyOpen, 'Hidden changes immediately');
  assert.ok(await triggerNode.evaluate((node) => node === document.activeElement));
  if (initiallyOpen) {
    await page.keyboard.press('Enter');
    assert.equal(await content.evaluate((node) => node.hidden), false);
  }
  assert.equal(await animationName(enteringChild(content)), reducedMotion ? 'none' : 'ash-fade-in');
  await finishAnimations(enteringChild(content));
  await finishAnimations(icon);
  assert.equal(await icon.evaluate((node) => getComputedStyle(node).transform), 'matrix(0, 1, -1, 0, 0, 0)');
  const contentNode = await content.elementHandle();
  const descendant = await content.locator('button').first().elementHandle();
  // Record removals, not just final identity: an intermediate detach would still be a regression.
  await content.evaluate((node) => {
    window.treeRemovals = [];
    window.treeObserver?.disconnect();
    window.treeObserver = new MutationObserver((records) => {
      for (const record of records) {
        for (const removed of record.removedNodes) {
          if (removed === node || removed.contains?.(node) || node.contains(removed))
            window.treeRemovals.push(removed.nodeName);
        }
      }
    });
    window.treeObserver.observe(document.getElementById('fixture'), { childList: true, subtree: true });
  });
  await page.keyboard.press('Enter');
  assert.equal(await content.evaluate((node) => node.hidden), true);
  await page.keyboard.press('Enter');
  assert.equal(await content.evaluate((node) => node.hidden), false);
  assert.ok(await contentNode.evaluate((node) => node.isConnected));
  assert.ok(await descendant.evaluate((node) => node.isConnected));
  assert.ok(await triggerNode.evaluate((node) => node === document.activeElement));
  assert.deepEqual(await page.evaluate(() => window.treeRemovals), []);
  await page.evaluate(() => window.treeObserver.disconnect());
  await finishAnimations(enteringChild(content));
  await finishAnimations(icon);
}

await server.listen();
let browser;
try {
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const address = server.httpServer.address();
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      for (const reducedMotion of [false, true]) {
        const page = await browser.newPage({
          viewport: { width, height: 960 },
          colorScheme,
          reducedMotion: reducedMotion ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        await page.goto(`http://127.0.0.1:${address.port}/__agent-tree-motion`);
        await page.locator('[data-collaboration="root"]').waitFor();
        if (width < 700) await page.evaluate(() => window.treeFixture.openSidebar());
        const left = page.locator('.project-group .session-row[data-session="root"]').locator('..');
        await checkDisclosure(
          page,
          left.locator('.agent-expand'),
          page.locator('#session-agents-root'),
          reducedMotion,
          false,
        );
        // Local child expansion survives closing its ancestor.
        const childToggle = page
          .locator('.project-group .session-row[data-session="child"]')
          .locator('..')
          .locator('.agent-expand');
        await childToggle.click();
        await left.locator('.agent-expand').click();
        await left.locator('.agent-expand').click();
        assert.equal(await childToggle.getAttribute('aria-expanded'), 'true');
        if (width < 700) await page.evaluate(() => window.treeFixture.closeSidebar());
        const tree = page.locator('[data-collaboration="root"]');
        await checkDisclosure(
          page,
          tree.locator('> .agent-member .agent-fold-toggle'),
          tree.locator('> .agent-tree'),
          reducedMotion,
          true,
        );
        const sender = page.locator('[data-sent="child"]');
        const senderContent = sender
          .locator('> [data-expanded], > [data-closed]')
          .filter({ has: page.locator('.agent-sent-messages') });
        await checkDisclosure(page, sender.locator('> .agent-sent-row'), senderContent, reducedMotion, true);
        const list = sender.locator('.agent-sent-messages');
        const scrollTop = await list.evaluate((node) => (node.scrollTop = 20));
        assert.ok(scrollTop > 0, 'Sender fixture actually scrolls');
        const senderTrigger = sender.locator('> .agent-sent-row');
        await senderTrigger.click();
        await senderTrigger.click();
        assert.equal(await list.evaluate((node) => node.scrollTop), scrollTop);
        const child = page.locator('[data-collaboration="child"] > .agent-member .agent-row');
        const childNode = await child.elementHandle();
        const messageNode = await list.locator('.agent-message').first().elementHandle();
        await senderTrigger.focus();
        await page.evaluate(() => window.treeFixture.update());
        await child.getByText('Updated Child', { exact: true }).waitFor();
        assert.ok(await childNode.evaluate((node) => node.isConnected));
        assert.ok(await messageNode.evaluate((node) => node.isConnected));
        assert.ok(await senderTrigger.evaluate((node) => node === document.activeElement));
        assert.equal(await list.evaluate((node) => node.scrollTop), scrollTop);
        assert.equal(await list.evaluate((node) => node.getAnimations().length), 0);
        assert.deepEqual(errors, []);
        console.log(`Agent tree motion: ${width}px ${colorScheme} reduced=${reducedMotion} passed`);
        await page.close();
      }
    }
  }
} finally {
  await browser?.close();
  await server.close();
}
