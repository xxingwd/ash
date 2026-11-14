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
        return { protocol_version: 12, instance_id: 'transcript-styles' };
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
      const entry = page.locator('#message-styles-output');
      const raw = entry.locator('[data-part="raw"]');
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

      assert.equal(await entry.locator('.transcript-current').count(), 0, 'No split current region');
      assert.equal(await entry.locator('.process-window').count(), 1);
      assert.ok(
        await entry
          .locator('.process-window')
          .evaluate((window) =>
            [...window.querySelectorAll(':scope > .conversation-step')].every(
              (step) => step.querySelector('[data-part]') && step.parentElement === window,
            ),
          ),
        'Every Step shares the single timeline parent',
      );
      await entry.locator('[data-part="thought"] .disclosure-trigger').click();
      await entry.locator('[data-part="summary"] .disclosure-trigger').click();
      await entry.locator('[data-part="url"] .tool-name').click();
      for (const id of ['thought', 'summary', 'url'])
        await entry.locator(`[data-part="${id}"] .markdown p`).first().waitFor();

      const answer = entry.locator('[data-part="answer"]');
      const processText = entry.locator('[data-part="process-text"]');
      const answerStyle = await fingerprint(answer);
      const processStyle = await fingerprint(processText);
      assert.equal(answerStyle.section, 'text');
      assert.equal(
        await answer.evaluate((node) => node.closest('.conversation-step').hasAttribute('data-retained')),
        true,
      );
      assert.equal(processStyle.section, 'text');
      assert.equal(
        await processText.evaluate((node) => node.closest('.conversation-step').hasAttribute('data-process')),
        true,
      );
      assert.deepEqual(
        processStyle,
        answerStyle,
        'Text keeps identical body, heading, quote and code style inside the folded prefix',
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

      // data-process is only placement metadata; removing it must not change Text computation.
      const processStep = await processText.evaluateHandle((node) => node.closest('.conversation-step'));
      await processStep.evaluate((node) => node.removeAttribute('data-process'));
      assert.deepEqual(
        await fingerprint(processText),
        processStyle,
        'data-process does not contribute any Text typography',
      );
      await processStep.evaluate((node) => node.setAttribute('data-process', ''));

      const thoughtStyle = await fingerprint(entry.locator('[data-part="thought"]'));
      assert.equal(thoughtStyle.paragraph.color, colors.thinking);
      assert.equal(thoughtStyle.paragraph.size, '13px');
      assert.equal(thoughtStyle.paragraph.weight, '400');
      assert.equal(thoughtStyle.quote.color, colors.thinking);
      assert.equal(thoughtStyle.code.padding, '8px 10px', 'Reasoning details keep compact code padding');
      assert.equal(thoughtStyle.card.margin, '4px 0px');

      for (const [id, expectedColor] of [
        ['summary', colors.tool],
        ['url', colors.tool],
      ]) {
        const style = await fingerprint(entry.locator(`[data-part="${id}"]`));
        assert.equal(style.paragraph.color, expectedColor, `${id} preserves its semantic color`);
        assert.equal(style.quote.color, expectedColor, `${id} quote preserves its semantic color`);
        assert.equal(style.paragraph.size, '13px');
        assert.equal(style.paragraph.weight, '500');
        assert.equal(style.code.padding, '8px 10px', `${id} code keeps one compact padding layer`);
        assert.equal(style.card.padding, '0px', `${id} card does not double code padding`);
        assert.equal(style.card.margin, '4px 0px', `${id} card keeps compact vertical spacing`);
        assert.equal(style.codeHeading.weight, '400', `${id} heading does not inherit emphasis`);
        assert.equal(style.code.size, '12px');
        assert.equal(style.code.color, colors.text);
      }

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
}
