import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  setTheme,
  toolItem,
  waitForApp,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const end = (turn) => ({ kind: 'end_of_turn', turn_id: turn.id });
const answerText =
  '# Heading\n\n正文 **bold** `inline`\n\n| Column | Value |\n|---|---|\n| one | two |\n\n```rust\nfn main() { println!("Ash"); }\n```\n\n<script>window.ashXss=true</script>';

async function staticTranscript(page) {
  const turn = conversationTurn('before-summary');
  const input = messageItem(turn.id, 'user-input', 0, '检查渲染效果', {
    source: { kind: 'user' },
    submission: {
      original_branch_id: turn.branch_id,
      original_mode: 'followup',
      queue_order: '1',
      created_at: turn.created_at,
    },
  });
  const thought = conversationItem(turn.id, 'thought', 1, {
    kind: 'reasoning',
    text: 'Thinking **carefully**',
    elapsed_seconds: 1,
    finished: true,
  });
  const tool = toolItem(turn.id, 'tool', 2, {
    name: 'bash',
    description: 'pwd',
    input: { command: 'pwd' },
    result: { Ok: { text: 'done', attachments: [] } },
  });
  const answer = messageItem(turn.id, 'answer', 3, answerText);
  const compaction = conversationTurn('summary-turn', { parent: end(turn), execution: 'compaction' });
  const summary = conversationItem(compaction.id, 'summary', 0, {
    kind: 'summary',
    phase: 'finished',
    text: 'Previous context',
  });
  await mockTurnConversation(page, {
    turns: [turn, compaction],
    items: [input, thought, tool.item, answer, summary],
    details: [
      tool.detail,
      {
        ...summary,
        body: {
          kind: 'summary',
          progress: { kind: 'finished', text: summary.body.text, covered: end(turn), elapsed_seconds: 1 },
        },
      },
    ],
  });
  await page.addInitScript(() =>
    Object.defineProperty(navigator, 'clipboard', {
      value: {
        writeText: async (value) => {
          window.copiedStep = value;
        },
      },
      configurable: true,
    }),
  );
  await page.goto(base);
  await waitForApp(page);
  const replyRow = page.locator('[data-turn="before-summary"]');
  const summaryRow = page.locator('[data-turn="summary-turn"]');
  const openProcess = async (row) => {
    await row.getByRole('button', { name: '展开执行过程', exact: true }).click();
    await row.getByRole('button', { name: '展开过程分组', exact: true }).click();
  };
  await openProcess(replyRow);
  await openProcess(summaryRow);
  await summaryRow.getByRole('button', { name: '上下文摘要', exact: true }).click();
  await summaryRow.getByText('Previous context', { exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelector('.code-block span[style]'));
  const code = await page.locator('.code-block code').elementHandle();
  assert.equal(await page.evaluate(() => window.ashXss), undefined);
  assert.deepEqual(
    await replyRow
      .locator('.conversation-step')
      .evaluateAll((nodes) => nodes.map((node) => node.dataset.step)),
    ['input', 'thought', 'tool', 'text'],
  );
  const answerOutside = await replyRow
    .locator('[data-item="answer"]')
    .evaluate((node) => !node.closest('.process-window'));
  assert.equal(answerOutside, true, 'The final answer stays outside the process');
  await replyRow.locator('.assistant-message').hover();
  await replyRow
    .locator('.message-actions')
    .getByRole('button', { name: '复制', exact: true })
    .press('Enter');
  await page.waitForFunction((expected) => window.copiedStep === expected, answerText);
  await replyRow.locator('.user-step').getByRole('button', { name: '复制', exact: true }).press('Enter');
  await page.waitForFunction(() => window.copiedStep === '检查渲染效果');
  await setTheme(page, 'dark');
  assert.ok(await code.evaluate((node) => node.isConnected), 'Theme changes retain code nodes');
  await replyRow.locator('[data-item="tool"] button.tool-name').click();
  assert.equal(await replyRow.locator('.tool-output pre').innerText(), 'done');
  assert.match(await replyRow.locator('.tool-input pre').innerText(), /pwd/);
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    assert.ok(
      await replyRow.locator('.conversation-step:not(.user-step) > .step-content').evaluateAll((nodes) =>
        nodes.every((node) => {
          const style = getComputedStyle(node);
          return style.backgroundColor === 'rgba(0, 0, 0, 0)' && style.padding === '0px';
        }),
      ),
      'Assistant steps remain flat',
    );
    const user = await replyRow.locator('.user-step').evaluate((node) => {
      const box = node.getBoundingClientRect();
      const bubble = node.querySelector('.step-content').getBoundingClientRect();
      const actions = node.querySelector('.step-actions').getBoundingClientRect();
      return {
        right: Math.abs(box.right - bubble.right),
        width: bubble.width / box.width,
        actionsBelow: actions.top >= bubble.bottom,
      };
    });
    assert.ok(
      user.right <= 1 && user.width <= 0.901 && user.actionsBelow,
      'User actions sit below a right-aligned bubble',
    );
  }
}

async function runningStatus(page) {
  const turn = conversationTurn('live-turn', { running: true, hasOutput: false });
  await page.clock.install({ time: new Date(turn.state.started_at) });
  await page.clock.setFixedTime(new Date(turn.state.started_at));
  const items = [];
  const fixture = await mockTurnConversation(page, { turns: [turn], items });
  await page.goto(base);
  await waitForApp(page);
  const row = page.locator('[data-turn="live-turn"]');
  const phase = row.locator('.message-result');
  const timer = row.getByRole('timer');
  await phase.getByText('Working', { exact: true }).waitFor();
  const node = await phase.elementHandle();
  assert.equal(
    await row.locator('[data-step="text"]').count(),
    0,
    'Empty execution has no placeholder message',
  );
  await page.clock.setFixedTime(new Date(Date.parse(turn.state.started_at) + 12000));
  await page.clock.runFor(1000);
  await timer.getByText('12s', { exact: true }).waitFor();
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await phase.evaluate((element) => getComputedStyle(element).animationName), 'none');
  await page.emulateMedia({ forcedColors: 'active' });
  assert.notEqual(await phase.evaluate((element) => getComputedStyle(element).color), 'rgba(0, 0, 0, 0)');
  const finished = {
    ...turn.state,
    kind: 'finished',
    finished_at: '2026-10-16T00:00:12.000Z',
    result: { kind: 'stopped', reason: 'end_turn' },
  };
  fixture.event({
    kind: 'turn_update',
    update: { session_id: turn.session_id, turn_id: turn.id, state: finished, has_output: false },
  });
  await phase.getByText('Worked', { exact: true }).waitFor();
  assert.ok(
    await node.evaluate((element) => element.isConnected),
    'Timer and completion retain the status node',
  );
  await page.clock.setFixedTime(new Date(Date.parse(turn.state.started_at) + 120000));
  await page.clock.runFor(1000);
  assert.equal(await timer.innerText(), '12s', 'Completed duration stops ticking');
  assert.equal(await row.getAttribute('aria-busy'), 'false');
}

try {
  for (const run of [staticTranscript, runningStatus]) {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    try {
      await run(page);
      assert.deepEqual(errors, []);
    } finally {
      await page.close();
    }
  }
  console.log('Native transcript layout, copy, tool and summary details, and running status pass');
} finally {
  await browser.close();
}
