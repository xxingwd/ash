import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite-plus';
import { waitForApp, expandProcesses } from './test-helpers.js';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  toolItem,
} from './test-fixtures/conversation.js';
import { notify } from './test-fixtures/rpc.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});

const markdown =
  '# Shared heading\n\nShared paragraph **emphasis**.\n\n> Quoted paragraph with **emphasis**.\n>\n> | Quoted | table |\n> | --- | --- |\n> | Quoted **cell** | value |\n\n```text\nshared code\n```';

async function fixture(page) {
  const id = 'styles-session';
  const turn = conversationTurn('styles-turn', { sessionId: id });
  const thought = conversationItem(turn.id, 'thought', 0, {
    kind: 'reasoning',
    text: markdown,
    elapsed_seconds: 1,
    finished: true,
  });
  const summary = conversationItem(turn.id, 'summary', 1, {
    kind: 'summary',
    phase: 'finished',
    text: markdown,
  });
  const raw = toolItem(turn.id, 'raw', 2, {
    name: 'bash',
    description: 'printf raw',
    input: { command: 'printf raw' },
    result: { Ok: { text: 'Recovered raw output', attachments: [] } },
  });
  const url = toolItem(turn.id, 'url', 3, {
    name: 'webfetch',
    description: 'https://example.com/styles',
    resource: { kind: 'url', url: 'https://example.com/styles' },
    input: { url: 'https://example.com/styles' },
    result: { Ok: { text: markdown, attachments: [] } },
  });
  const report = messageItem(turn.id, 'report', 5, 'Recovered Agent report', {
    source: {
      kind: 'agent_finished',
      execution: { session_id: 'child', turn_id: 'child-output' },
      result: { kind: 'stopped', reason: 'end_turn' },
    },
    submission: {
      original_branch_id: `${id}-branch`,
      original_mode: 'inject',
      queue_order: '1',
      created_at: turn.created_at,
    },
  });
  const details = [
    { ...thought, body: { kind: 'reasoning', text: markdown, elapsed_seconds: 1 } },
    {
      ...summary,
      body: {
        kind: 'summary',
        progress: {
          kind: 'finished',
          text: markdown,
          elapsed_seconds: 1,
          covered: { kind: 'end_of_turn', turn_id: turn.id },
        },
      },
    },
    raw.detail,
    url.detail,
  ];
  const attempts = new Map();
  await mockTurnConversation(page, {
    id,
    directory: '/fixture/styles',
    turns: [turn],
    items: [
      thought,
      summary,
      raw.item,
      url.item,
      messageItem(turn.id, 'process-text', 4, markdown),
      report,
      messageItem(turn.id, 'answer', 6, markdown),
    ],
    details,
    handle: (call, socket) => {
      if (call.method !== 'session/itemDetail' || call.params.item_id !== 'raw') return undefined;
      const count = (attempts.get('raw') ?? 0) + 1;
      attempts.set('raw', count);
      if (attempts.get('allow')) return undefined;
      notify(socket, 'page', {
        subscription_id: call.params.subscription_id,
        request_id: call.params.request_id,
        page: {
          kind: 'error',
          error: { kind: 'Conflict', message: 'tool detail fixture failure', item_id: 'raw' },
        },
      });
      return null;
    },
  });
  return attempts;
}

async function assertReadError(alert, narrow) {
  await alert.waitFor();
  const styles = await alert.evaluate((node) => {
    const style = getComputedStyle(node);
    const button = node.querySelector('button');
    const control = getComputedStyle(button);
    const probe = document.createElement('span');
    probe.style.color = 'var(--danger)';
    node.append(probe);
    const danger = getComputedStyle(probe).color;
    probe.remove();
    return {
      tag: node.tagName,
      color: style.color,
      danger,
      size: style.fontSize,
      margin: style.margin,
      padding: style.padding,
      button: {
        class: button.className,
        width: button.getBoundingClientRect().width,
        height: button.getBoundingClientRect().height,
        border: control.borderWidth,
        background: control.backgroundColor,
        size: control.fontSize,
        shadow: control.boxShadow,
        padding: control.padding,
      },
    };
  });
  assert.equal(styles.tag, 'DIV', 'Read failures must not inherit paragraph spacing');
  assert.equal(styles.color, styles.danger, 'Read failures use the semantic error color');
  assert.equal(styles.size, '13px');
  assert.equal(styles.margin, '0px');
  assert.equal(styles.padding, '0px');
  assert.match(styles.button.class, /\btext-button\b/);
  assert.equal(styles.button.border, '0px', 'Retry must not retain the browser button border');
  assert.equal(styles.button.background, 'rgba(0, 0, 0, 0)');
  assert.equal(styles.button.shadow, 'none');
  assert.equal(styles.button.size, '13px');
  assert.equal(styles.button.padding, '4px 0px');
  if (narrow) {
    assert.ok(styles.button.width >= 44, 'Narrow retry target is at least 44px wide');
    assert.ok(styles.button.height >= 44, 'Narrow retry target is at least 44px tall');
  }
}

async function fingerprint(root) {
  return root.evaluate((node) => {
    const style = (element) => {
      if (!element) return null;
      const computed = getComputedStyle(element);
      return {
        size: computed.fontSize,
        weight: computed.fontWeight,
        lineHeight: computed.lineHeight,
        family: computed.fontFamily,
        color: computed.color,
        margin: computed.margin,
        padding: computed.padding,
      };
    };
    const step = node.closest('.conversation-step');
    return {
      section: step.dataset.step,
      paragraph: style(node.querySelector('.markdown p')),
      heading: style(node.querySelector('.markdown :is(h1, h2, h3, h4, h5, h6)')),
      strong: style(node.querySelector('.markdown strong')),
      quote: style(node.querySelector('.markdown blockquote')),
      code: style(node.querySelector('.markdown .code-block')),
      card: style(node.querySelector('.markdown .code-card')),
      codeHeading: style(node.querySelector('.markdown .code-heading')),
      toolText: style(node.querySelector('.tool-text')),
    };
  });
}

async function semanticColors(root) {
  return root.evaluate((node) => {
    const probe = document.createElement('span');
    node.append(probe);
    const colors = Object.fromEntries(
      ['text', 'thinking', 'tool', 'muted'].map((name) => {
        probe.style.color = `var(--${name})`;
        return [name, getComputedStyle(probe).color];
      }),
    );
    probe.remove();
    return colors;
  });
}

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  await server.listen();
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({
        viewport: { width, height: width === 375 ? 812 : 960 },
        colorScheme,
      });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const attempts = await fixture(page);
      await page.goto(server.resolvedUrls.local[0]);
      await waitForApp(page);
      await expandProcesses(page);
      const entry = page.locator('[data-turn="styles-turn"]');
      const answerNode = await entry.locator('[data-item="answer"] .markdown').elementHandle();
      assert.ok(answerNode);
      const group = entry.locator('[data-process-group]').first();
      await group.getByRole('button', { name: /过程分组/ }).click();
      const raw = entry.locator('[data-item="raw"]');
      await raw.locator('.tool-name').click();
      const alert = raw.locator('.read-error').filter({ hasText: 'tool detail fixture failure' });
      await assertReadError(alert, width === 375);
      const previousAttempts = attempts.get('raw');
      attempts.set('allow', true);
      await alert.getByRole('button', { name: '重试', exact: true }).dispatchEvent('click');
      await alert.waitFor({ state: 'detached' });
      assert.equal(attempts.get('raw'), previousAttempts + 1, 'Retry requests the Item detail exactly once');
      await raw
        .locator('.tool-output .tool-text')
        .getByText('Recovered raw output', { exact: true })
        .waitFor();
      const reportBody = page.locator('[data-item="report"] .prose');
      await reportBody.filter({ hasText: 'Recovered Agent report' }).waitFor();
      assert.match(await reportBody.innerText(), /Recovered Agent report/);
      assert.equal(
        await entry.locator('[data-item="report"] a.input-source').getAttribute('href'),
        '/sessions/child',
        'The recovered report keeps its source session link separate from its message body',
      );
      assert.equal(await page.locator('.read-error').count(), 0, 'Successful retries remove all errors');

      assert.equal(await entry.locator('.transcript-current').count(), 0, 'No split current region');
      assert.equal(await entry.locator('.process-window').count(), 1);
      await entry.locator('[data-item="thought"] .disclosure-trigger').click();
      await entry.locator('[data-item="summary"] .disclosure-trigger').click();
      await entry.locator('[data-item="url"] .tool-name').click();
      for (const id of ['thought', 'summary', 'url'])
        await entry.locator(`[data-item="${id}"] .markdown p`).first().waitFor();

      const answer = entry.locator('[data-item="answer"]');
      const processText = entry.locator('[data-item="process-text"]');
      const answerStyle = await fingerprint(answer);
      const processStyle = await fingerprint(processText);
      assert.equal(answerStyle.section, 'text');
      assert.equal(processStyle.section, 'text');
      assert.deepEqual(
        processStyle,
        answerStyle,
        'Separate text Items keep identical body, heading, quote and code styles',
      );
      assert.equal(answerStyle.code.size, '12px');
      assert.equal(answerStyle.code.weight, '400');
      assert.ok(Math.abs(parseFloat(answerStyle.code.lineHeight) - 12 * 1.8) < 0.01);
      assert.equal(
        answerStyle.code.padding,
        width === 375 ? '10px' : '14px',
        'Text code uses responsive body padding',
      );
      assert.equal(answerStyle.card.padding, '0px', 'The code card does not double the code padding');
      assert.equal(answerStyle.card.margin, width === 375 ? '10px 0px 0px' : '16px 0px 0px');
      assert.equal(answerStyle.codeHeading.weight, '400', 'The code heading does not inherit emphasis');

      const colors = await semanticColors(answer);
      assert.equal(answerStyle.paragraph.color, colors.text);
      assert.equal(answerStyle.quote.color, colors.muted, 'Text quotes keep the muted markdown color');

      const thoughtStyle = await fingerprint(entry.locator('[data-item="thought"]'));
      assert.equal(thoughtStyle.paragraph.color, colors.tool);
      assert.equal(thoughtStyle.paragraph.size, '13px');
      assert.equal(thoughtStyle.paragraph.weight, '500');
      assert.equal(thoughtStyle.quote.color, colors.tool);
      assert.equal(thoughtStyle.code.padding, '8px 10px', 'Reasoning details keep compact code padding');
      assert.equal(thoughtStyle.card.margin, width === 375 ? '10px 0px 0px' : '4px 0px 0px');

      for (const [id, expectedColor] of [
        ['summary', colors.tool],
        ['url', colors.tool],
      ]) {
        const style = await fingerprint(entry.locator(`[data-item="${id}"]`));
        assert.equal(style.paragraph.color, expectedColor, `${id} preserves its semantic color`);
        assert.equal(style.quote.color, expectedColor, `${id} quote preserves its semantic color`);
        assert.equal(style.paragraph.size, '13px');
        assert.equal(style.paragraph.weight, '500');
        assert.equal(style.code.padding, '8px 10px', `${id} code keeps one compact padding layer`);
        assert.equal(style.card.padding, '0px', `${id} card does not double code padding`);
        assert.equal(
          style.card.margin,
          width === 375 ? '10px 0px 0px' : '4px 0px 0px',
          `${id} card keeps compact vertical spacing`,
        );
        assert.equal(style.codeHeading.weight, '400', `${id} heading does not inherit emphasis`);
        assert.equal(style.code.size, '12px');
        assert.equal(style.code.color, colors.text);
      }

      assert.ok(
        await answerNode.evaluate(
          (node) => node.isConnected && node === document.querySelector('[data-item="answer"] .markdown'),
        ),
        'Expanding and retrying process details preserves the answer node',
      );
      const rawStyle = await fingerprint(raw);
      assert.deepEqual(rawStyle.toolText, {
        size: '13px',
        weight: '400',
        lineHeight: '23.4px',
        family: '"Cascadia Code", SFMono-Regular, Consolas, "Liberation Mono", monospace',
        color: colors.text,
        margin: '0px',
        padding: '8px 10px',
      });
      assert.equal(
        await raw.locator('.code-block').count(),
        0,
        'Raw tool output is not a Markdown code block',
      );
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.deepEqual(errors, []);
      await page.close();
      console.log(`Transcript styles and read retries passed: ${width}px ${colorScheme}`);
    }
  }
} finally {
  await browser.close();
  await server.close();
}
