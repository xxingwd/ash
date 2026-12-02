import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  conversationTurn,
  expandProcesses,
  makeTurnSession,
  messageItem,
  mockTurnConversation,
  toolItem,
  waitForApp,
} from './test-helpers.js';

const ok = (text = '') => ({ Ok: { text, attachments: [] } });
const agentMessage = '**Raw agent instruction**\n' + 'unbroken-agent-message-'.repeat(30) + ' end';
const childResource = { kind: 'session', session_id: 'child' };
const tools = [
  {
    name: 'spawn_agent',
    description: agentMessage.slice(0, 160),
    resource: childResource,
    input: { name: 'reviewer', message: agentMessage, profile: 'review' },
    result: ok('{"agent_id":"child","input_item_id":"task"}'),
  },
  {
    name: 'send_message',
    description: '**Raw message**',
    resource: childResource,
    input: { agent_id: 'child', message: '**Raw message**' },
    result: ok('{"agent_id":"child","input_item_id":"message"}'),
  },
  {
    name: 'followup_task',
    description: 'Continue the review',
    resource: childResource,
    input: { agent_id: 'child', message: 'Continue the review' },
    result: ok('{"agent_id":"child","input_item_id":"followup"}'),
  },
  {
    name: 'list_agents',
    description: '',
    input: {},
    result: ok('[{"id":"child","name":"reviewer"}]'),
  },
  {
    name: 'wait_agent',
    description: 'child',
    input: { agent_ids: ['child'], timeout: 30 },
    result: ok('{"reason":"input_available","agents":[{"agent_id":"child","state":"idle"}]}'),
  },
  {
    name: 'interrupt_agent',
    resource: childResource,
    input: { agent_id: 'child' },
    phase: 'failed',
    result: { Err: 'Cannot interrupt child' },
  },
].map((tool) => ({ ...tool, id: tool.name }));

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const turn = conversationTurn('agent-tools');
      const entries = tools.map((tool, position) => toolItem(turn.id, tool.id, position, tool));
      entries.push(
        toolItem(turn.id, 'failed-spawn', entries.length, {
          name: 'spawn_agent',
          description: agentMessage.slice(0, 160),
          phase: 'failed',
        }),
      );
      const answer = messageItem(turn.id, 'agent-tools-answer', entries.length, 'Agent tools');
      const fixture = await mockTurnConversation(page, {
        turns: [turn],
        items: [...entries.map(({ item }) => item), answer],
        details: entries.map(({ detail }) => detail),
      });
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      await expandProcesses(page);
      await page.getByRole('button', { name: '展开过程分组', exact: true }).click();
      await page.evaluate(() =>
        Object.defineProperty(navigator, 'clipboard', {
          configurable: true,
          value: {
            writeText: async (value) => {
              window.copiedAgentTool = value;
            },
          },
        }),
      );
      const publishChild = (name) => {
        const view = makeTurnSession('child', 'render-project', {
          parent_id: 'render-session',
          root_id: 'render-session',
          name,
          title: name === 'reviewer' ? '检查工具展示' : '更新后的工具主题',
          profile: 'review',
          revision: name === 'reviewer' ? '1' : '2',
        });
        fixture.sockets.metadata.sessions.set(view.id, view);
        fixture.event({ kind: 'session_changed', session_id: view.id }, 'project');
        fixture.event({ kind: 'session_changed', session_id: view.id });
      };
      const spawnCard = page.locator('.tool-card[data-tool="spawn_agent"]:not(.failed)');
      const spawnLink = spawnCard.locator('a.tool-file');
      await spawnCard.getByRole('link', { name: 'child', exact: true }).waitFor();
      assert.equal(await spawnLink.getAttribute('href'), '/sessions/child');
      const originalLink = await spawnLink.elementHandle();
      publishChild('reviewer');
      const childToggle = page
        .locator('.session-node')
        .filter({ has: page.locator('.session-row[data-session="render-session"]') })
        .first()
        .locator('.agent-expand')
        .first();
      await childToggle.waitFor({ state: 'attached' });
      await childToggle.evaluate((node) => node.click());
      const childRow = page.locator('.session-row[data-session="child"]');
      await childRow.getByText('reviewer', { exact: true }).waitFor({ state: 'attached' });
      await spawnCard.getByRole('link', { name: 'reviewer', exact: true }).waitFor();
      assert.ok(await originalLink.evaluate((node) => node.isConnected));
      const preview = page.locator('.tool-card[data-tool="spawn_agent"].failed .tool-hint');
      await preview.waitFor();
      assert.equal(
        await preview.textContent(),
        agentMessage.slice(0, 160),
        'Agent summary retains the complete raw sent message',
      );
      assert.equal(
        await preview.locator('summary, button, a, strong').count(),
        0,
        'Agent summary is raw text without Markdown or separate controls',
      );
      assert.ok(
        await preview.evaluate((node) => {
          const name = node.closest('.tool-card-header').querySelector('.tool-name').getBoundingClientRect();
          const hint = node.getBoundingClientRect();
          const summary = node.closest('.tool-summary-text');
          const style = getComputedStyle(summary);
          const code = document.createElement('span');
          code.style.fontFamily = 'var(--font-code)';
          document.body.append(code);
          const codeFont = getComputedStyle(code).fontFamily;
          code.remove();
          return (
            name.right <= hint.left + 1 &&
            name.top < hint.bottom &&
            hint.top < name.bottom &&
            style.fontFamily === codeFont &&
            style.maskImage.includes('gradient') &&
            (node.scrollWidth > node.clientWidth || summary.scrollWidth > summary.clientWidth)
          );
        }),
        'Long agent message uses the code-font faded summary on the same row',
      );

      for (const tool of tools) {
        const card =
          tool.name === 'spawn_agent' ? spawnCard : page.locator(`.tool-card[data-tool="${tool.name}"]`);
        if (tool.resource) {
          const target = card.locator('.tool-file');
          const label = tool.name === 'spawn_agent' ? 'reviewer' : 'renamed-reviewer';
          await target.and(card.getByText(label, { exact: true })).waitFor();
          if (tool.phase === 'failed') {
            assert.equal(await target.getAttribute('aria-disabled'), 'true');
            assert.equal(await target.getAttribute('href'), null);
          } else assert.equal(await target.getAttribute('href'), '/sessions/child');
        }
        const control = card.locator('button.tool-name');
        await control.waitFor();
        await control.focus();
        await page.keyboard.press('Enter');
        const body = card.locator('.tool-card-body');
        await body.locator('.tool-input pre').waitFor();
        assert.equal(
          await body.locator('.tool-input pre').textContent(),
          JSON.stringify(tool.input, null, 2),
        );
        const expected = tool.result.Err ?? tool.result.Ok.text;
        assert.equal(
          await body.locator(tool.result.Err ? '[role="alert"]' : '.tool-output pre').textContent(),
          expected,
        );
        assert.equal(
          await body.locator('blockquote, .markdown, details').count(),
          0,
          'Expanded Agent tools only show raw input and output',
        );
        await body.getByRole('button', { name: '复制输出', exact: true }).click();
        assert.equal(await page.evaluate(() => window.copiedAgentTool), expected);
        await body.getByRole('button', { name: '复制输入', exact: true }).click();
        assert.equal(await page.evaluate(() => window.copiedAgentTool), JSON.stringify(tool.input, null, 2));
        if (tool.name === 'spawn_agent') {
          const originalBody = await body.elementHandle();
          await spawnLink.focus();
          publishChild('renamed-reviewer');
          await childRow.getByText('renamed-reviewer', { exact: true }).waitFor({ state: 'attached' });
          await spawnCard.getByRole('link', { name: 'renamed-reviewer', exact: true }).waitFor();
          assert.ok(
            await originalLink.evaluate((node) => node.isConnected && document.activeElement === node),
            'Renaming retains the focused session link',
          );
          assert.equal(await spawnLink.getAttribute('href'), '/sessions/child');
          assert.ok(
            await originalBody.evaluate((node) => node.isConnected),
            'Session updates retain raw expanded details',
          );
        }
        await control.focus();
        await page.keyboard.press('Enter');
        await body.waitFor({ state: 'hidden' });
        assert.equal(await body.count(), 0, 'Collapsing releases detail observers and leases');
        assert.ok(
          await control.evaluate((node) => node === document.activeElement),
          'Toggling keeps keyboard focus',
        );
      }
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log(
    'Agent tool raw details, copy, status updates and keyboard toggles passed (desktop/mobile, light/dark)',
  );
} finally {
  await browser.close();
}
