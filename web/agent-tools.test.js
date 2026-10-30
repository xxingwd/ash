import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { expandProcesses, makeSession, mockConversation, waitForApp } from './test-helpers.js';

const ok = (text = '', messages = []) => ({ kind: 'ok', text, attachments: [], messages });
const messages = [{
  message_id: 'child-reply', session_id: 'child',
  input: { content: [{ kind: 'text', text: '**Keep this raw**\n# Not a heading' }] },
}];
const agentMessage = '**Raw agent instruction**\n' + 'unbroken-agent-message-'.repeat(30) + ' end';
const tools = [
  { name: 'create_agent', arguments: { message: agentMessage, profile: 'review' }, result: ok('{"session_id":"child"}') },
  { name: 'message', arguments: { session_id: 'child', message: '**Raw message**' }, result: ok() },
  { name: 'agent_status', arguments: {}, result: ok('[{"session_id":"child"}]') },
  { name: 'wait_agent', arguments: { session_ids: ['child'] }, result: ok('', messages) },
  { name: 'remove_agent', arguments: { session_id: 'child' }, result: { kind: 'error', error: 'Cannot remove child' } },
].map(tool => ({ ...tool, id: tool.name }));

const browser = await chromium.launch({ executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', error => errors.push(error.message));
      const fixture = await mockConversation(page, 'Agent tools', { tools });
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      await expandProcesses(page);
      await page.evaluate(() => Object.defineProperty(navigator, 'clipboard', {
        configurable: true, value: { writeText: async value => { window.copiedAgentTool = value; } },
      }));
      const publishChild = name => {
        const view = makeSession('child', 'render-project', {
          parent_id: 'render-session', root_id: 'render-session', name,
          title: name === 'reviewer' ? '检查工具展示' : '更新后的工具主题', profile: 'review',
          revision: name === 'reviewer' ? '1' : '2',
        });
        for (const socket of fixture.sockets) socket.send(JSON.stringify({
          jsonrpc: '2.0', method: 'event',
          params: { subscription_id: '2', event: { kind: 'session', view } },
        }));
      };
      publishChild('reviewer');
      const childToggle = page.locator('.session-node').filter({ has: page.locator('.session-row[data-session="render-session"]') }).first().locator('.agent-expand').first();
      await childToggle.waitFor({ state: 'attached' });
      await childToggle.evaluate(node => node.click());
      const childRow = page.locator('.session-row[data-session="child"]');
      await childRow.getByText('reviewer', { exact: true }).waitFor({ state: 'attached' });
      const preview = page.locator('.tool-card[data-tool="create_agent"] .tool-hint');
      await preview.waitFor();
      assert.equal(await preview.textContent(), agentMessage, 'Agent summary retains the complete raw sent message');
      assert.equal(await preview.locator('summary, button, a, strong').count(), 0, 'Agent summary is raw text without Markdown or separate controls');
      assert.ok(await preview.evaluate(node => {
        const name = node.closest('.tool-block').querySelector('.tool-name').getBoundingClientRect();
        const hint = node.getBoundingClientRect();
        const summary = node.closest('.tool-summary-text');
        const style = getComputedStyle(summary);
        const code = document.createElement('span');
        code.style.fontFamily = 'var(--font-code)';
        document.body.append(code);
        const codeFont = getComputedStyle(code).fontFamily;
        code.remove();
        return name.right <= hint.left + 1 && name.top < hint.bottom && hint.top < name.bottom
          && style.fontFamily === codeFont && style.maskImage.includes('gradient')
          && (node.scrollWidth > node.clientWidth || summary.scrollWidth > summary.clientWidth);
      }), 'Long agent message uses the code-font faded summary on the same row');

      for (const tool of tools) {
        const card = page.locator(`.tool-card[data-tool="${tool.name}"]`);
        const control = card.locator('.tool-block');
        await control.focus();
        await page.keyboard.press('Enter');
        const body = card.locator('.tool-card-body');
        await body.waitFor();
        assert.equal(await body.locator('.tool-input pre').textContent(), JSON.stringify(tool.arguments, null, 2));
        const expected = tool.name === 'wait_agent' ? JSON.stringify(messages, null, 2)
          : tool.result.kind === 'error' ? tool.result.error : tool.result.text;
        assert.equal(await body.locator(tool.result.kind === 'error' ? '[role="alert"]' : '.tool-output pre').textContent(), expected);
        assert.equal(await body.locator('blockquote, .markdown, details').count(), 0, 'Expanded Agent tools only show raw input and output');
        await body.getByRole('button', { name: '复制结果', exact: true }).click();
        assert.equal(await page.evaluate(() => window.copiedAgentTool), expected);
        await body.getByRole('button', { name: '复制参数', exact: true }).click();
        assert.equal(await page.evaluate(() => window.copiedAgentTool), JSON.stringify(tool.arguments, null, 2));
        if (tool.name === 'create_agent') {
          const originalBody = await body.elementHandle();
          publishChild('renamed-reviewer');
          await childRow.getByText('renamed-reviewer', { exact: true }).waitFor({ state: 'attached' });
          assert.equal(await preview.textContent(), agentMessage, 'Agent summary stays on the sent message when the child title changes');
          assert.ok(await originalBody.evaluate(node => node.isConnected), 'Session updates retain raw expanded details');
        }
        await control.focus();
        await page.keyboard.press('Enter');
        await body.waitFor({ state: 'hidden' });
        assert.ok(await body.evaluate((node) => node.isConnected && node.hidden), 'Collapsing retains hidden tool details');
        assert.ok(await control.evaluate(node => node === document.activeElement), 'Toggling keeps keyboard focus');
      }
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log('Agent tool raw details, copy, status updates and keyboard toggles passed (desktop/mobile, light/dark)');
} finally {
  await browser.close();
}
