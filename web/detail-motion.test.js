import assert from 'node:assert/strict';
import { launchBrowser } from './test-fixtures/browser.js';
import { mockTextConversation } from './test-fixtures/conversation.js';

for (const reducedMotion of ['reduce', 'no-preference']) {
  const { page, browser, serve } = await launchBrowser('src/main.tsx', { reducedMotion });
  try {
    await serve();
    const calls = await mockTextConversation(page, 'Final answer', {
      tool: {
        id: 'detail',
        name: 'bash',
        preview: 'pwd',
        input: { command: 'pwd' },
        output: 'Stable detail paragraph.',
      },
    });
    await page.goto('https://flat.test/sessions/render-session');
    const group = page.locator('[data-process-group]');
    await group.getByRole('button').first().click();
    const trigger = group.locator('[data-item="detail"] button').first();
    await trigger.click();
    const content = group.getByText('Stable detail paragraph.', { exact: true });
    await content.waitFor();
    const handle = await content.elementHandle();
    const state = await trigger.evaluate((node) => {
      const panel = document.getElementById(node.getAttribute('aria-controls'));
      const animations = panel.getAnimations();
      node.click();
      node.click();
      return { animations: animations.length, expanded: node.getAttribute('aria-expanded') };
    });
    assert.equal(state.expanded, 'true');
    if (reducedMotion === 'reduce') assert.equal(state.animations, 0);
    await content.waitFor();
    if (reducedMotion !== 'reduce') assert.ok(await handle.evaluate((node) => node.isConnected));
    assert.equal(calls.filter(({ method }) => method === 'session/itemDetail').length, 1);
  } finally {
    await browser.close();
  }
}
