import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  waitForApp,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const turn = conversationTurn('prompt-entry');
  const section = conversationItem(turn.id, 'section', 0, {
    kind: 'context',
    text: 'Recorded paragraph\n\n<verbatim> & body',
  });
  const environment = conversationItem(turn.id, 'environment', 1, {
    kind: 'context',
    text: '/historical/workspace\n\n2025-01-02 · UTC -05:00',
  });
  const answer = messageItem(turn.id, 'prompt-answer', 2, 'Current answer');
  const turns = [turn];
  const items = [section, environment, answer];
  const details = [
    {
      ...section,
      body: {
        kind: 'context',
        update: { kind: 'section', source: 'custom-source', key: 'rules', text: section.body.text },
      },
    },
    {
      ...environment,
      body: {
        kind: 'context',
        update: {
          kind: 'environment',
          environment: {
            cwd: '/historical/workspace',
            date: '2025-01-02',
            utc_offset: '-05:00',
            os: 'linux',
            arch: 'aarch64',
          },
        },
      },
    },
  ];
  const fixture = await mockTurnConversation(page, { turns, items, details });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const row = page.locator('[data-turn="prompt-entry"]');
  await row.getByRole('button', { name: '展开执行过程', exact: true }).click();
  await row.getByRole('button', { name: '展开过程分组', exact: true }).click();
  const savedSection = row.locator('[data-item="section"]');
  const savedEnvironment = row.locator('[data-item="environment"]');
  const sectionToggle = savedSection.getByRole('button', { name: '上下文更新' });
  await sectionToggle.click();
  await savedEnvironment.getByRole('button', { name: '上下文更新' }).click();
  await savedSection.getByText('Recorded paragraph').waitFor();
  await savedSection.getByText('<verbatim> & body', { exact: true }).waitFor();
  await savedEnvironment.getByText('/historical/workspace', { exact: true }).waitFor();
  await savedEnvironment.getByText('2025-01-02 · UTC -05:00', { exact: true }).waitFor();
  const sectionNode = await savedSection.elementHandle();
  await sectionToggle.focus();
  const later = conversationTurn('later-entry', { parent: { kind: 'end_of_turn', turn_id: turn.id } });
  const running = conversationTurn(later.id, { parent: later.state.parent, running: true });
  const reply = messageItem(later.id, 'later-answer', 0, 'Later answer');
  turns.push(later);
  items.push(reply);
  const range_id = 'later-live';
  fixture.event({ kind: 'turn_baseline', turn: running, range_id });
  fixture.event({ kind: 'item_baseline', item: reply, range_id });
  fixture.event({
    kind: 'turn_update',
    update: { session_id: later.session_id, turn_id: later.id, state: later.state, has_output: true },
  });
  fixture.event({
    kind: 'branch',
    branch: {
      id: later.branch_id,
      session_id: later.session_id,
      fork: null,
      head: { kind: 'fixed', cursor: { kind: 'end_of_turn', turn_id: later.id } },
    },
  });
  await page.getByText('Later answer', { exact: true }).waitFor();
  assert.ok(await sectionNode.evaluate((node) => node.isConnected), 'Unrelated replies retain context DOM');
  assert.equal(await sectionToggle.getAttribute('aria-expanded'), 'true');
  assert.ok(await sectionToggle.evaluate((node) => node === document.activeElement));
  assert.deepEqual(errors, []);
  console.log('Prompt context browser regression passed');
} finally {
  await browser.close();
}
