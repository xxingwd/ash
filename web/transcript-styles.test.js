import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  expandProcesses,
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  textPart,
  toolPreview,
  waitForApp,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const markdown =
  '# Shared heading\n\nShared paragraph **emphasis**.\n\n> Quoted paragraph with **emphasis**.\n>\n> | Quoted | table |\n> | --- | --- |\n> | Quoted **cell** | value |\n\n```text\nshared code\n```';

function tool(id, resource = null) {
  return {
    id,
    body: {
      kind: 'tool',
      call_id: id,
      name: resource ? 'webfetch' : 'bash',
      progress: {
        kind: 'finished',
        preview: toolPreview(resource ? resource.url : 'printf raw', resource),
        result: { success: true },
      },
    },
  };
}

async function fixture(page) {
  const project = { id: 'styles-project', directory: '/fixture/styles', name: 'Styles', archived: false };
  const session = makeSession('styles-session', project.id);
  const output = makeMessage('styles-output', session.id, [
    {
      id: 'thought',
      body: { kind: 'reasoning', text: markdown, elapsed_seconds: 1, finished: true },
    },
    {
      id: 'summary',
      body: {
        kind: 'summary',
        progress: {
          kind: 'finished',
          elapsed_seconds: 1,
          text: markdown,
          covered_through: null,
          covered_part: null,
        },
      },
    },
    textPart('process-text', markdown),
    tool('raw'),
    tool('url', { kind: 'url', url: 'https://example.com/styles' }),
    { id: 'receipt', body: { kind: 'received', input_ids: ['report'] } },
    textPart('answer', markdown),
  ]);
  const report = makeMessage('report', session.id, [textPart('report-text', 'Recovered Agent report')], {
    role: 'user',
    mode: 'inject',
    execution: null,
    queue_order: '1',
    origin: {
      kind: 'agent_finished',
      execution: { session_id: 'child', message_id: 'child-output', part_id: null },
      result: { kind: 'stopped', reason: 'end_turn' },
    },
    queue: {
      kind: 'consumed',
      by: { session_id: session.id, message_id: output.id, part_id: 'receipt' },
    },
  });
  const attempts = new Map();
  let serial = 0;
  await page.addInitScript(
    ({ project, session }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id }));
    },
    { project, session },
  );
  const sockets = await mockRpc(page, (call, socket) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 10, instance_id: 'transcript-styles' };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        return {
          subscription_id: String(++serial),
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : [session],
            messages: scope.kind === 'session' ? [output] : [],
            branches: scope.kind === 'session' ? [makeBranch(session.id, output.id)] : [],
          },
        };
      }
      case 'session/inputs':
        assert.deepEqual(call.params.input_ids, [report.id]);
        return [sockets.messageView(report)];
      case 'session/toolInput':
      case 'session/toolResult':
      case 'session/detail': {
        const key = `${call.method}/${call.params.part_id ?? call.params.message_id}`;
        const attempt = (attempts.get(key) ?? 0) + 1;
        attempts.set(key, attempt);
        if (call.params.part_id !== 'url' && attempt === 1) throw new Error(`${call.method} fixture failure`);
        if (call.method === 'session/detail') {
          assert.equal(call.params.message_id, report.id);
          socket.send(
            JSON.stringify({
              jsonrpc: '2.0',
              method: 'page',
              params: {
                subscription_id: call.params.subscription_id,
                request_id: call.params.request_id,
                page: { kind: 'message', range_id: 'report-detail', message: sockets.messageView(report) },
              },
            }),
          );
          return null;
        }
        return {
          kind: 'available',
          part_id: call.params.part_id,
          durability: 'confirmed',
          content:
            call.method === 'session/toolInput'
              ? { command: 'printf raw' }
              : {
                  kind: 'ok',
                  text: call.params.part_id === 'url' ? markdown : 'Recovered raw output',
                  attachments: [],
                },
        };
      }
      default:
        throw new Error(`Unexpected fixture RPC: ${call.method}`);
    }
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

async function codeStyle(block) {
  await block.waitFor();
  return block.evaluate((node) => {
    const style = getComputedStyle(node);
    const card = getComputedStyle(node.closest('.code-card'));
    const heading = getComputedStyle(node.closest('.code-card').querySelector('.code-heading'));
    return {
      size: style.fontSize,
      weight: style.fontWeight,
      lineHeight: style.lineHeight,
      family: style.fontFamily,
      color: style.color,
      margin: style.margin,
      padding: style.padding,
      cardPadding: card.padding,
      cardMargin: card.margin,
      headingWeight: heading.fontWeight,
    };
  });
}

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({
        viewport: { width, height: width === 375 ? 812 : 960 },
        colorScheme,
      });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const attempts = await fixture(page);
      await page.goto(base);
      await waitForApp(page);
      await expandProcesses(page);
      const raw = page.locator('[data-part="raw"]');
      await raw.locator('.tool-name').click();
      for (const method of ['session/toolInput', 'session/toolResult']) {
        const alert = raw.locator('.read-error').filter({ hasText: `${method} fixture failure` });
        await assertReadError(alert, width === 375);
        await alert.getByRole('button', { name: '重试', exact: true }).click();
        await alert.waitFor({ state: 'detached' });
        assert.equal(attempts.get(`${method}/raw`), 2, `${method} retries exactly once`);
      }
      await raw
        .locator('.tool-output .tool-text')
        .getByText('Recovered raw output', { exact: true })
        .waitFor();
      const reportBody = page.locator('[data-input="report"] .prose');
      await reportBody.filter({ hasText: 'Recovered Agent report' }).waitFor();
      assert.match(await reportBody.innerText(), /Recovered Agent report/);
      assert.equal(
        await reportBody.getByRole('link').getAttribute('href'),
        '/sessions/child',
        'The recovered report keeps its source session link separate from its message body',
      );
      assert.equal(await page.locator('.read-error').count(), 0, 'Successful retries remove all errors');

      await page.locator('[data-part="thought"] .disclosure-trigger').click();
      await page.locator('[data-part="summary"] .disclosure-trigger').click();
      await page.locator('[data-part="url"] .tool-name').click();
      const baseline = await codeStyle(page.locator('[data-part="answer"] .code-block'));
      assert.equal(baseline.size, '12px');
      assert.equal(baseline.weight, '400');
      assert.ok(Math.abs(parseFloat(baseline.lineHeight) - 12 * 1.8) < 0.01);
      const colors = await page.locator('[data-part="answer"]').evaluate((node) => {
        const probe = document.createElement('span');
        node.append(probe);
        const colors = Object.fromEntries(
          ['text', 'thinking', 'tool'].map((name) => {
            probe.style.color = `var(--${name})`;
            return [name, getComputedStyle(probe).color];
          }),
        );
        probe.remove();
        return colors;
      });
      assert.equal(baseline.color, colors.text);
      for (const part of ['thought', 'summary', 'process-text', 'url']) {
        const style = await codeStyle(page.locator(`[data-part="${part}"] .code-block`));
        for (const property of ['size', 'weight', 'lineHeight', 'family', 'color'])
          assert.equal(style[property], baseline[property], `${part} code preserves body ${property}`);
        assert.equal(style.margin, '0px', `${part} pre has no default margin`);
        assert.equal(style.padding, '8px 10px', `${part} code has one compact padding layer`);
        assert.equal(style.cardPadding, '0px', `${part} card does not double the code padding`);
        assert.equal(style.cardMargin, '4px 0px', `${part} code card has compact vertical spacing`);
        assert.equal(style.headingWeight, '400', `${part} heading does not inherit tool emphasis`);
        const expectedColor = part === 'thought' ? colors.thinking : colors.tool;
        const quoteColors = await page
          .locator(
            `[data-part="${part}"] .markdown blockquote, [data-part="${part}"] .markdown blockquote td`,
          )
          .evaluateAll((nodes) => nodes.map((node) => getComputedStyle(node).color));
        assert.ok(quoteColors.length >= 2, `${part} renders a quoted table sample`);
        assert.ok(
          quoteColors.every((color) => color === expectedColor),
          `${part} quote content preserves its semantic color`,
        );
      }
      const rawStyle = await raw.locator('.tool-output .tool-text').evaluate((node) => {
        const style = getComputedStyle(node);
        return { size: style.fontSize, weight: style.fontWeight, color: style.color, padding: style.padding };
      });
      assert.deepEqual(rawStyle, { size: '13px', weight: '500', color: colors.tool, padding: '8px 10px' });
      assert.equal(
        await raw.locator('.code-block').count(),
        0,
        'Raw tool output is not a Markdown code block',
      );
      assert.equal(
        await page
          .locator('[data-part="thought"] .markdown p')
          .first()
          .evaluate((node) => getComputedStyle(node).color),
        colors.thinking,
        'Unifying code styles preserves the thinking paragraph color',
      );
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.deepEqual(errors, []);
      await page.close();
      console.log(`Transcript styles and read retries passed: ${width}px ${colorScheme}`);
    }
  }
} finally {
  await browser.close();
}
