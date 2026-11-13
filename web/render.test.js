import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  textPart,
  toolPart,
  zeroUsage,
  mockConversation,
  waitForApp,
  setTheme,
  toolPreview,
} from './test-helpers.js';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } }),
  errors = [];
page.on('pageerror', (e) => errors.push(e.message));
page.on('console', (event) => {
  if (event.type() === 'warning' && /created outside a `createRoot` or `render`/.test(event.text()))
    errors.push(event.text());
});
async function checkSteps() {
  const layout = await page.evaluate(() => {
    const boxOf = (node) => {
      const box = node.getBoundingClientRect();
      return { left: box.left, top: box.top, bottom: box.bottom };
    };
    const steps = [...document.querySelectorAll('.conversation-step')]
      .filter((node) => !node.closest('[hidden]'))
      .map((node) => {
        const style = getComputedStyle(node);
        return {
          ...boxOf(node),
          kind: node.dataset.step,
          background: style.backgroundColor,
          border: style.borderWidth,
          padding: style.padding,
        };
      });
    const flow = [...document.querySelectorAll('.conversation-step, .process-window')].flatMap((node) => {
      if (node.classList.contains('conversation-step') && node.closest('.process-window')) return [];
      if (node.hidden || node.closest('[hidden]')) return [];
      return [boxOf(node)];
    });
    const expected = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--step-gap'));
    return { steps, flow, expected };
  });
  assert.ok(layout.steps.length >= 4);
  for (const step of layout.steps) {
    assert.equal(step.left, layout.steps[0].left, 'Step containers keep the same reading column');
    assert.equal(step.background, 'rgba(0, 0, 0, 0)', 'Step containers add no card surface');
    assert.equal(step.border, '0px');
    assert.equal(step.padding, '0px');
  }
  for (let index = 1; index < layout.flow.length; index++)
    assert.ok(
      layout.flow[index].top >= layout.flow[index - 1].bottom + layout.expected - 1,
      'Steps retain compact spacing without overlap',
    );
  assert.equal(
    await page.locator('#conversation :is(.message-label,.message-body,.ash-logo,article)').count(),
    0,
    'The transcript has no message headers, avatars or cards',
  );
  assert.ok(
    await page.locator('.user-step > .step-content > .prose').count(),
    'User input keeps its original plain text presentation',
  );
  const user = await page.locator('.user-step').evaluate((node) => {
    const box = node.getBoundingClientRect(),
      content = node.querySelector('.step-content'),
      bubble = content.getBoundingClientRect(),
      actions = node.querySelector('.step-actions').getBoundingClientRect(),
      style = getComputedStyle(content);
    return {
      right: Math.abs(box.right - bubble.right),
      width: bubble.width / box.width,
      background: style.backgroundColor,
      radius: style.borderRadius,
      actionsBelow: actions.top >= bubble.bottom,
    };
  });
  assert.ok(
    user.right < 1 && user.width <= 0.901,
    'User bubbles align right and stay within 90% of the reading column',
  );
  assert.notEqual(user.background, 'rgba(0, 0, 0, 0)');
  assert.equal(user.radius, '8px');
  assert.equal(user.actionsBelow, true, 'User copy and recall actions sit below the bubble');
  assert.ok(
    await page.locator('.conversation-step:not(.user-step) > .step-content').evaluateAll((nodes) =>
      nodes.every((node) => {
        const style = getComputedStyle(node);
        return style.backgroundColor === 'rgba(0, 0, 0, 0)' && style.padding === '0px';
      }),
    ),
    'Assistant Steps remain flat',
  );
}
try {
  const fixture = await mockConversation(
    page,
    '# Heading\n\n正文 **bold** `inline`\n\n| Column | Value |\n|---|---|\n| one | two |\n\n```rust\nfn main() { println!("Ash"); }\n```\n\n<script>window.ashXss=true</script>',
    {
      thought: 'Thinking **carefully**',
      summary: 'Previous context',
      tools: [
        {
          id: 'tool',
          name: 'bash',
          preview: toolPreview('pwd'),
          input: { command: 'pwd' },
          result: { kind: 'ok', text: 'done', attachments: [] },
        },
      ],
    },
  );
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('#message-output-entry').getByRole('button', { name: '展开过程' }).click();
  await page.locator('#message-summary-entry').getByRole('button', { name: '展开过程' }).click();
  await page.locator('.summary-card').waitFor();
  await page.waitForFunction(() => document.querySelector('.code-block span[style]'));
  assert.deepEqual(
    await page.locator('.conversation-step').evaluateAll((nodes) => nodes.map((node) => node.dataset.step)),
    ['input', 'thought', 'text', 'tool', 'summary'],
  );
  await checkSteps();
  assert.equal(await page.evaluate(() => window.ashXss), undefined);
  await page.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text) => {
          window.copiedStep = text;
        },
      },
    }),
  );
  await page.locator('#message-output-entry .assistant-message').hover();
  await page
    .locator('#message-output-entry .message-actions')
    .getByRole('button', { name: '复制', exact: true })
    .click();
  assert.ok(
    (await page.evaluate(() => window.copiedStep)).startsWith('# Heading'),
    'The AI footer copies the final Text',
  );
  await page.locator('.user-step').hover();
  await page
    .locator('.conversation-step[data-step="input"] > .step-actions')
    .getByRole('button', { name: '复制', exact: true })
    .click();
  assert.equal(
    await page.evaluate(() => window.copiedStep),
    '检查渲染效果',
    'Input actions stay attached to their Step',
  );
  const code = await page.locator('.code-block code').elementHandle();
  await setTheme(page, 'dark');
  assert.ok(await code.evaluate((n) => n.isConnected));
  await page.locator('.tool-block').click();
  assert.equal(await page.locator('.tool-output pre').innerText(), 'done');
  assert.match(await page.locator('.tool-input pre').innerText(), /pwd/);
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    await checkSteps();
  }
  const startedAt = '2026-10-21T10:00:00.000Z';
  await page.clock.install({ time: new Date(startedAt) });
  await page.clock.setFixedTime(new Date(startedAt));
  const message = makeMessage('live-entry', 'render-session', [], {
    parent_id: 'summary-entry',
    execution: { kind: 'running', started_at: startedAt, usage: zeroUsage },
  });
  fixture.emit(message);
  await page.locator('#message-live-entry').waitFor();
  assert.equal(
    await page.locator('#message-live-entry [data-step="text"]').count(),
    0,
    'Empty running content adds no blank Text',
  );
  await page.getByText('Working', { exact: true }).waitFor();
  const phase = page.locator('#message-live-entry .message-result.text-shimmer');
  const statusNode = await phase.elementHandle();
  const timer = page.locator('#message-live-entry [role="timer"]');
  await timer.getByText('0s', { exact: true }).waitFor();
  await page.clock.setFixedTime(new Date(Date.parse(startedAt) + 12000));
  await page.clock.runFor(1000);
  await timer.getByText('12s', { exact: true }).waitFor();
  assert.ok(await statusNode.evaluate((node) => node.isConnected), 'Timer ticks keep the status node');
  assert.match(await phase.evaluate((node) => getComputedStyle(node).animationName), /text-shimmer/);
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await phase.evaluate((node) => getComputedStyle(node).animationName), 'none');
  await page.emulateMedia({ reducedMotion: 'no-preference', forcedColors: 'active' });
  assert.notEqual(await phase.evaluate((node) => getComputedStyle(node).color), 'rgba(0, 0, 0, 0)');
  assert.equal(await phase.evaluate((node) => getComputedStyle(node).backgroundImage), 'none');
  await page.emulateMedia({ forcedColors: 'none' });
  assert.deepEqual(await page.locator('#message-live-entry .message-stats > span').allTextContents(), [
    '12s',
  ]);
  message.execution = { ...message.execution, usage: { ...zeroUsage, input_tokens: 1200 } };
  fixture.emit(message);
  await page.locator('#message-live-entry .message-stats').getByText('1.2k in', { exact: true }).waitFor();
  assert.deepEqual(await page.locator('#message-live-entry .message-stats > span').allTextContents(), [
    '12s',
    '1.2k in',
  ]);
  message.execution = { ...message.execution, usage: { ...zeroUsage, output_tokens: 40 } };
  fixture.emit(message);
  await page.locator('#message-live-entry .message-stats').getByText('40 out', { exact: true }).waitFor();
  assert.deepEqual(await page.locator('#message-live-entry .message-stats > span').allTextContents(), [
    '12s',
    '40 out',
  ]);
  const thought = {
    id: 'live-thought',
    body: { kind: 'reasoning', text: 'Read project first', elapsed_seconds: 1, finished: true },
  };
  message.parts = [thought];
  fixture.emit(message);
  await phase.filter({ hasText: 'Thinking' }).waitFor();
  assert.ok(await statusNode.evaluate((node) => node.isConnected), 'Phase changes keep the status node');
  const text = textPart('live-text', 'Stable prefix');
  message.parts = [text];
  fixture.emit(message);
  await page.locator('#message-live-entry [data-step="text"] .markdown p').waitFor();
  await page
    .locator('#message-live-entry [data-step="text"] .markdown p')
    .evaluate((n) => (window.prefixNode = n));
  text.body.text = 'Stable prefix with suffix';
  message.parts = [
    text,
    {
      id: 'private-continuation',
      body: { kind: 'reasoning', text: '', elapsed_seconds: 0, finished: false },
    },
  ];
  fixture.emit(message);
  await page.getByText('Stable prefix with suffix', { exact: true }).waitFor({ state: 'attached' });
  assert.equal(
    await phase.innerText(),
    'Working',
    'Private-only continuation does not turn visible output back into Thinking',
  );
  assert.ok(
    await page.evaluate(
      () =>
        window.prefixNode === document.querySelector('#message-live-entry [data-step="text"] .markdown p'),
    ),
    'Streaming keeps prefix DOM',
  );
  message.parts = [
    text,
    { ...thought, id: 'later-thought' },
    toolPart({ id: 'live-tool', name: 'bash', preview: toolPreview('pwd'), input: { command: 'pwd' } }),
  ];
  fixture.emit(message);
  await page.locator('#message-live-entry .tool-card-header').waitFor();
  const toolName = page.locator('#message-live-entry .tool-name');
  await toolName.getByText('Bash', { exact: true }).waitFor();
  const toolNameNode = await toolName.elementHandle();
  assert.equal(await page.locator('#message-live-entry .loading-spinner').count(), 0);
  assert.equal(await toolName.getAttribute('aria-label'), 'Bash，执行中');
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    assert.deepEqual(
      await toolName.evaluate((node) => {
        const s = getComputedStyle(node);
        return [s.animationName, s.animationDuration, s.backgroundImage];
      }),
      await phase.evaluate((node) => {
        const s = getComputedStyle(node);
        return [s.animationName, s.animationDuration, s.backgroundImage];
      }),
      'Tool names and Working share the same text sweep in both themes',
    );
  }
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await toolName.evaluate((node) => getComputedStyle(node).animationName), 'none');
  assert.notEqual(await toolName.evaluate((node) => getComputedStyle(node).color), 'rgba(0, 0, 0, 0)');
  await page.emulateMedia({ reducedMotion: 'no-preference', forcedColors: 'active' });
  assert.equal(await toolName.evaluate((node) => getComputedStyle(node).backgroundImage), 'none');
  assert.notEqual(await toolName.evaluate((node) => getComputedStyle(node).color), 'rgba(0, 0, 0, 0)');
  await page.emulateMedia({ forcedColors: 'none' });
  message.parts[2] = toolPart({
    id: 'live-tool',
    name: 'bash',
    preview: toolPreview('pwd'),
    input: { command: 'pwd' },
    result: { kind: 'ok', text: 'done', attachments: [] },
  });
  fixture.emit(message);
  await page.locator('#message-live-entry').getByRole('button', { name: '收起过程', exact: true }).waitFor();
  await toolName.waitFor();
  await page.waitForFunction(
    () => getComputedStyle(document.querySelector('#message-live-entry .tool-name')).animationName === 'none',
  );
  assert.ok(await toolNameNode.evaluate((node) => node.isConnected), 'Completing a tool keeps its name node');
  assert.equal(await toolName.getAttribute('aria-label'), null);
  assert.deepEqual(
    await page
      .locator('#message-live-entry .conversation-step')
      .evaluateAll((nodes) => nodes.map((node) => node.dataset.step)),
    ['text', 'thought', 'tool'],
  );
  message.execution = {
    ...message.execution,
    usage: { input_tokens: 1200, output_tokens: 40, generation_ms: 2000 },
  };
  fixture.emit(message);
  await page.locator('#message-live-entry .message-stats').getByText('1.2k in', { exact: true }).waitFor();
  assert.deepEqual(await page.locator('#message-live-entry .message-stats > span').allTextContents(), [
    '12s',
    '1.2k in',
    '40 out',
    '1 tools',
    '20.0 tok/s',
  ]);
  assert.ok(
    await page
      .locator('#message-live-entry .message-stats > span')
      .evaluateAll((nodes) => nodes.every((node) => getComputedStyle(node, '::before').content === '"·"')),
    'Every visible metric has a separator',
  );
  assert.equal(await page.locator('#message-live-entry .tool-card-body').isVisible(), false);
  assert.ok(
    await page.evaluate(
      () =>
        window.prefixNode === document.querySelector('#message-live-entry [data-step="text"] .markdown p'),
    ),
    'Adding neighboring Parts preserves text',
  );
  text.body.text = 'Confirmed once';
  message.execution = {
    ...message.execution,
    kind: 'finished',
    finished_at: '',
    result: { kind: 'failed', error: 'fixture failure' },
  };
  fixture.emit(message);
  await page.locator('#message-live-entry [role="alert"]').waitFor();
  assert.ok(await statusNode.evaluate((node) => node.isConnected), 'Failure keeps the status node');
  assert.equal(
    await page
      .locator('#message-live-entry .message-result')
      .evaluate((node) => getComputedStyle(node).padding),
    '0px',
  );
  message.parts = [text];
  message.execution = {
    ...message.execution,
    kind: 'finished',
    finished_at: '2026-10-21T10:00:12.000Z',
    result: { kind: 'stopped', reason: 'end_turn' },
  };
  fixture.emit(message);
  await page.getByText('Confirmed once', { exact: true }).waitFor();
  await page.locator('#message-live-entry [data-step="text"] .markdown p').evaluate((node) => {
    window.finalNode = node;
  });
  assert.equal(await page.locator('#message-live-entry').count(), 1);
  assert.equal(await page.locator('#message-live-entry').getAttribute('aria-busy'), 'false');
  await page.locator('#message-live-entry .message-result').getByText('Worked', { exact: true }).waitFor();
  assert.ok(await statusNode.evaluate((node) => node.isConnected), 'Completion keeps the status node');
  assert.equal(
    await page
      .locator('#message-live-entry .message-result')
      .evaluate((node) => getComputedStyle(node).animationName),
    'none',
  );
  const completedColors = await page
    .locator('#message-live-entry')
    .evaluate((node) =>
      [...node.querySelectorAll('.message-result,[role="timer"],.message-stats')].map(
        (item) => getComputedStyle(item).color,
      ),
    );
  assert.equal(
    new Set(completedColors).size,
    1,
    'Worked, final duration and statistics share the quiet color',
  );
  await page.clock.setFixedTime(new Date(Date.parse(startedAt) + 120000));
  await page.clock.runFor(1000);
  assert.equal(await timer.innerText(), '12s', 'Completed duration stops ticking');
  message.execution = { ...message.execution, usage: zeroUsage };
  fixture.emit(message);
  await page
    .locator('#message-live-entry .message-stats')
    .getByText('1.2k in', { exact: true })
    .waitFor({ state: 'detached' });
  assert.deepEqual(await page.locator('#message-live-entry .message-stats > span').allTextContents(), [
    '12s',
  ]);
  assert.equal(
    await page.locator('#message-live-entry .message-status').isVisible(),
    true,
    'Completed messages retain Worked and elapsed time without metrics',
  );
  assert.ok(
    await page.evaluate(
      () => window.finalNode === document.querySelector('#message-live-entry [data-step="text"] .markdown p'),
    ),
    'Hiding empty metrics preserves message content',
  );
  message.execution = { ...message.execution, result: { kind: 'yielded' } };
  fixture.emit(message);
  await page
    .locator('#message-live-entry .message-result.message-complete')
    .getByText('Worked', { exact: true })
    .waitFor();
  assert.equal(
    await timer.innerText(),
    '12s',
    'Yielded executions keep a completed label and final duration',
  );
  message.execution = { ...message.execution, started_at: '' };
  fixture.emit(message);
  await page.locator('#message-live-entry .message-stats').waitFor({ state: 'hidden' });
  assert.equal(
    await page.locator('#message-live-entry .message-status').isVisible(),
    true,
    'Missing timing and metrics hide the statistics without hiding the result',
  );
  message.execution = { ...message.execution, started_at: startedAt };
  fixture.emit(message);
  await timer.getByText('12s', { exact: true }).waitFor();
  const keptAnswer = await page
    .locator('#message-output-entry [data-step="text"] .markdown p')
    .first()
    .elementHandle();
  const keptSummary = await page.locator('#message-summary-entry [data-step="summary"]').elementHandle();
  await page.setViewportSize({ width: 1440, height: 960 });
  const finished = page.locator('#message-output-entry');
  await finished.getByRole('button', { name: '收起过程' }).click();
  await finished.getByRole('button', { name: '展开过程' }).waitFor();
  assert.equal(
    await finished.locator('.process-window:visible').count(),
    0,
    'A finished reply keeps its process folded',
  );
  assert.equal(
    await keptAnswer.evaluate((node) => node.isConnected),
    false,
    'Text before a trailing tool is unmounted when the process folds',
  );
  assert.ok(
    await keptSummary.evaluate((node) => node.isConnected && node.closest('.process-window') !== null),
    'A finished compaction keeps its summary inside its process',
  );
  await page.locator('#message-summary-entry').getByRole('button', { name: '收起过程' }).click();
  assert.equal(
    await page.locator('#message-summary-entry .summary-card').count(),
    0,
    'A folded compaction releases its summary',
  );
  const compacted = makeMessage(
    'compacted-entry',
    'render-session',
    [
      {
        id: 'compacted-thought',
        body: { kind: 'reasoning', text: 'Compacting', elapsed_seconds: 1, finished: true },
      },
      {
        id: 'compacted-summary',
        body: {
          kind: 'summary',
          progress: {
            kind: 'finished',
            elapsed_seconds: 0,
            text: 'Folded history',
            covered_through: 'input-entry',
          },
        },
      },
      textPart('compacted-answer', 'Answer after compaction'),
    ],
    { parent_id: 'live-entry' },
  );
  fixture.emit(compacted);
  const compactedEntry = page.locator('#message-compacted-entry');
  await compactedEntry.locator('[data-step="text"]').waitFor();
  assert.equal(
    await compactedEntry.locator('[data-step="text"]').evaluate((node) => !!node.closest('.process-window')),
    false,
    'The final Text stays outside the fold',
  );
  assert.equal(
    await compactedEntry.locator('.summary-card').isVisible(),
    false,
    'Folding the reply folds its context summary',
  );
  await compactedEntry.getByRole('button', { name: '展开过程' }).click();
  await compactedEntry.locator('.summary-card').waitFor();
  assert.ok(
    await compactedEntry.locator('.summary-card').evaluate((node) => !!node.closest('.process-window')),
    'A context summary belongs to the reply process',
  );
  assert.equal(
    await compactedEntry.locator('.summary-card').isVisible(),
    true,
    'Expanding the process reveals the context summary',
  );
  await compactedEntry.getByRole('button', { name: '收起过程' }).click();
  await compactedEntry.locator('.summary-card').waitFor({ state: 'hidden' });
  await finished.getByRole('button', { name: '展开过程' }).click();
  await finished.locator('.thought-block').waitFor();
  assert.equal(
    await finished
      .locator('.process-window')
      .first()
      .evaluate((node) => getComputedStyle(node).paddingLeft),
    '0px',
  );
  await finished.getByRole('button', { name: '收起过程' }).click();
  await finished.locator('.thought-block').waitFor({ state: 'hidden' });
  const denseText = Array.from({ length: 24 }, (_, index) => `Dense line ${index}`).join('\n\n');
  const denseThought = {
    id: 'dense-thought',
    body: { kind: 'reasoning', text: 'Planning the dense reply', elapsed_seconds: 1, finished: true },
  };
  const dense = makeMessage(
    'dense-entry',
    'render-session',
    [denseThought, textPart('dense-middle', denseText), textPart('dense-text', 'Visible answer')],
    { parent_id: 'live-entry', execution: { kind: 'running', started_at: startedAt, usage: zeroUsage } },
  );
  fixture.emit(dense);
  const running = page.locator('#message-dense-entry');
  const windowBox = running.locator('.process-window');
  await running.getByRole('button', { name: '收起过程', exact: true }).waitFor();
  await windowBox.waitFor();
  await page.waitForFunction(() => {
    const node = document.querySelector('#message-dense-entry .process-window');
    return node.scrollHeight > node.clientHeight && node.scrollTop > 0;
  });
  const cap = await windowBox.evaluate((node) => {
    const style = getComputedStyle(node);
    const line = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.2;
    return {
      max: parseFloat(style.maxHeight),
      expected: Math.min(18 * line, innerHeight * 0.54),
      overflow: style.overflowY,
    };
  });
  assert.equal(cap.overflow, 'auto');
  assert.ok(
    Math.abs(cap.max - cap.expected) <= 1,
    'Process cap matches eighteen lines or 54% of the viewport',
  );
  assert.equal(
    await running.locator('.process-window [data-step="text"]').count(),
    1,
    'A running reply keeps completed text inside the scroller',
  );
  assert.equal(await running.locator('.process-window > :not(.conversation-step):visible').count(), 0);
  const gaps = await running.locator('.process-window').evaluate((node) => {
    const rows = [...node.querySelectorAll('.conversation-step')].map((item) => item.getBoundingClientRect());
    return rows.slice(1).map((box, index) => box.top - rows[index].bottom);
  });
  assert.ok(
    gaps.length >= 1 && gaps.every((gap) => Math.abs(gap - 8) <= 1),
    'Hidden parts do not insert an extra process gap',
  );
  const statusAbove = await running.evaluate((node) => {
    const status = node.querySelector('.message-status').getBoundingClientRect();
    const body = node.querySelector('.process-window').getBoundingClientRect();
    return status.bottom <= body.top + 1;
  });
  assert.equal(statusAbove, true, 'Concise puts the status above the process');
  const middle = await running.locator('.process-window .markdown p').first().elementHandle();
  const answer = await running.locator('[data-part="dense-text"] .markdown p').elementHandle();
  await windowBox.evaluate((node) => {
    node.scrollTop = 0;
    node.dispatchEvent(new Event('scroll'));
  });
  dense.parts = [
    denseThought,
    textPart('dense-middle', `${denseText}\n\nPaused tail`),
    textPart('dense-text', 'Visible answer'),
  ];
  fixture.emit(dense);
  await page.getByText('Paused tail', { exact: true }).waitFor();
  assert.equal(await windowBox.evaluate((node) => node.scrollTop), 0, 'Reading upward pauses following');
  assert.ok(await middle.evaluate((node) => node.isConnected));
  const selected = await running.locator('.process-window .markdown p').nth(2).elementHandle();
  await windowBox.evaluate((node) => {
    node.scrollTop = 48;
    node.dispatchEvent(new Event('scroll'));
  });
  await selected.evaluate((node) => {
    const range = document.createRange();
    range.selectNodeContents(node);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
  });
  const pausedAt = await windowBox.evaluate((node) => node.scrollTop);
  dense.parts = [
    denseThought,
    textPart('dense-middle', `${denseText}\n\nPaused tail\n\nSelected tail`),
    textPart('dense-text', 'Visible answer'),
  ];
  fixture.emit(dense);
  await page.getByText('Selected tail', { exact: true }).waitFor();
  assert.equal(
    await windowBox.evaluate((node) => node.scrollTop),
    pausedAt,
    'A selection inside the process is not scrolled away',
  );
  await page.evaluate(() => getSelection().removeAllRanges());
  await windowBox.evaluate((node) => {
    node.dispatchEvent(new WheelEvent('wheel', { deltaY: 1 }));
    node.scrollTop = node.scrollHeight;
    node.dispatchEvent(new Event('scroll'));
  });
  dense.parts = [
    denseThought,
    textPart('dense-middle', `${denseText}\n\nPaused tail\n\nSelected tail\n\nFollowed tail`),
    textPart('dense-text', 'Visible answer'),
  ];
  fixture.emit(dense);
  await page.getByText('Followed tail', { exact: true }).waitFor();
  await page.waitForFunction(() => {
    const node = document.querySelector('#message-dense-entry .process-window');
    return node.scrollHeight - node.clientHeight - node.scrollTop <= 24;
  });
  await running.getByRole('button', { name: '收起过程', exact: true }).click();
  dense.execution = {
    ...dense.execution,
    kind: 'finished',
    finished_at: startedAt,
    result: { kind: 'stopped', reason: 'end_turn' },
  };
  fixture.emit(dense);
  await running.getByRole('button', { name: '展开过程' }).waitFor();
  assert.equal(await windowBox.isHidden(), true, 'Completion folds the process');
  assert.ok(
    await answer.evaluate((node) => node.isConnected && node.closest('.process-window') === null),
    'Completion keeps the final text outside',
  );
  await running.getByRole('button', { name: '展开过程' }).click();
  await windowBox.waitFor({ state: 'visible' });
  await page.waitForFunction(() => {
    const host = document.querySelector('#conversation');
    return host.scrollHeight - host.clientHeight - host.scrollTop <= 24;
  });
  assert.equal(
    await middle.evaluate((node) => node.isConnected),
    false,
    'Collapsing releases the process body',
  );
  assert.equal(
    await running.locator('[data-part="dense-middle"]').count(),
    1,
    'Reopening restores the process once',
  );
  assert.ok(await answer.evaluate((node) => node.isConnected), 'Reopening keeps the final text node');
  await finished.getByRole('button', { name: '展开过程' }).click();
  await checkSteps();
  const revealPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  revealPage.on('pageerror', (error) => errors.push(error.message));
  revealPage.on('console', (event) => {
    if (event.type() === 'warning' && /created outside a `createRoot` or `render`/.test(event.text()))
      errors.push(event.text());
  });
  const revealFixture = await mockConversation(
    revealPage,
    Array.from({ length: 40 }, (_, index) => `Context ${index}`).join('\n\n'),
  );
  await revealPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(revealPage);
  const revealMessage = makeMessage(
    'reveal-tool-entry',
    'render-session',
    [
      toolPart({
        id: 'reveal-tool',
        name: 'bash',
        preview: toolPreview('pwd'),
        input: { command: 'pwd' },
        result: { kind: 'ok', text: 'Tool result\nSecond line\nThird line', attachments: [] },
      }),
      textPart('reveal-answer', Array.from({ length: 30 }, (_, index) => `Answer ${index}`).join('\n\n')),
    ],
    { parent_id: 'output-entry' },
  );
  revealFixture.emit(revealMessage);
  await revealPage.locator('#message-reveal-tool-entry').getByRole('button', { name: '展开过程' }).click();
  const revealControl = revealPage.locator('#message-reveal-tool-entry .tool-block');
  await revealControl.waitFor();
  await revealPage.locator('#conversation').evaluate((host) => {
    const control = document.querySelector('#message-reveal-tool-entry .tool-block');
    host.scrollTop += control.getBoundingClientRect().top - host.getBoundingClientRect().bottom + 60;
    host.dispatchEvent(new Event('scroll'));
  });
  const beforeReveal = await revealPage.locator('#conversation').evaluate((host) => host.scrollTop);
  await revealControl.click();
  await revealPage.locator('#message-reveal-tool-entry .tool-card-body').waitFor();
  await revealPage.waitForFunction(() => {
    // Tool output can exceed the capped process viewport; reveal that viewport, not clipped content.
    const process = document
      .querySelector('#message-reveal-tool-entry .process-window')
      .getBoundingClientRect();
    const host = document.querySelector('#conversation').getBoundingClientRect();
    return process.top >= host.top + 15 && process.bottom <= host.bottom - 15;
  });
  assert.ok(
    await revealPage
      .locator('#conversation')
      .evaluate((host, before) => host.scrollTop > before, beforeReveal),
    'Expanding a tool reveals its content while tail following is paused',
  );
  assert.equal(
    await revealControl.evaluate((node) => node === document.activeElement),
    true,
    'Revealing tool details keeps focus on the clicked control',
  );
  await revealControl.click();
  await revealPage.locator('#conversation').evaluate((host) => {
    host.scrollTop = host.scrollHeight;
    host.dispatchEvent(new Event('scroll'));
  });
  await revealPage.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  await revealPage.evaluate(() => {
    document.querySelector('#message-reveal-tool-entry .tool-block').click();
    const host = document.querySelector('#conversation');
    host.scrollTop = 200;
    host.dispatchEvent(new Event('scroll'));
  });
  await revealPage.locator('#message-reveal-tool-entry .tool-card-body').waitFor();
  await revealPage.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(
    await revealPage.locator('#conversation').evaluate((host) => host.scrollTop),
    200,
    'A pending expansion reveal does not override a newer reading position',
  );
  const flashThought = Array.from({ length: 16 }, (_, index) => `Thinking line ${index}`).join('\n\n');
  fixture.emit(
    makeMessage(
      'flash-entry',
      'render-session',
      [
        {
          id: 'flash-thought',
          body: { kind: 'reasoning', text: flashThought, elapsed_seconds: 1, finished: true },
        },
        toolPart({
          id: 'flash-tool',
          name: 'bash',
          preview: toolPreview('pwd'),
          input: { command: 'pwd' },
          result: { kind: 'ok', text: 'done', attachments: [] },
        }),
        textPart('flash-text', 'Stable answer'),
      ],
      { parent_id: 'output-entry' },
    ),
  );
  const flashEntry = page.locator('#message-flash-entry');
  await flashEntry.getByRole('button', { name: '展开过程' }).click();
  await flashEntry.locator('.thought-block').waitFor();
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  const thinking = await flashEntry.locator('.thought-block').elementHandle();
  const beforeThinking = await page.evaluate(() => {
    const host = document.querySelector('#conversation');
    host.scrollTop = host.scrollHeight;
    host.dispatchEvent(new Event('scroll'));
    return {
      top: host.scrollTop,
      summary: document
        .querySelector('#message-flash-entry .thought-block .disclosure-trigger')
        .getBoundingClientRect().top,
    };
  });
  await flashEntry.locator('.thought-block .disclosure-trigger').click();
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(
    await thinking.evaluate((node) => node.isConnected && node.hasAttribute('data-expanded')),
    true,
  );
  assert.equal(
    await page.evaluate((before) => {
      const host = document.querySelector('#conversation');
      const summary = document
        .querySelector('#message-flash-entry .thought-block .disclosure-trigger')
        .getBoundingClientRect().top;
      return Math.abs(host.scrollTop - before.top) <= 1 && Math.abs(summary - before.summary) <= 1;
    }, beforeThinking),
    true,
    'Expanding Thinking does not snap a tail-following page',
  );
  assert.equal(
    await flashEntry.locator('.process-window').evaluate((win) => {
      const summary = win.querySelector('.thought-block .disclosure-trigger').getBoundingClientRect();
      const frame = win.getBoundingClientRect();
      return summary.top >= frame.top - 1 && summary.bottom <= frame.bottom + 1;
    }),
    true,
    'Expanding Thinking keeps its summary in view',
  );
  await page.evaluate(() => {
    const request = window.requestAnimationFrame.bind(window);
    const pending = [];
    window.requestAnimationFrame = (callback) => {
      pending.push(callback);
      return pending.length;
    };
    window.releaseHeldFrames = () => {
      window.requestAnimationFrame = request;
      for (const callback of pending.splice(0)) request(callback);
    };
  });
  const queued = await page.evaluate(() => document.querySelector('#conversation').scrollTop);
  fixture.emit(
    makeMessage(
      'flash-entry',
      'render-session',
      [
        {
          id: 'flash-thought',
          body: { kind: 'reasoning', text: flashThought, elapsed_seconds: 1, finished: true },
        },
        toolPart({
          id: 'flash-tool',
          name: 'bash',
          preview: toolPreview('pwd'),
          input: { command: 'pwd' },
          result: { kind: 'ok', text: 'done', attachments: [] },
        }),
        textPart('flash-text', `${'Queued follow.'.repeat(40)}\n\nStable answer`),
      ],
      { parent_id: 'output-entry' },
    ),
  );
  await flashEntry.locator('.tool-block').click();
  await page.evaluate(() => window.releaseHeldFrames());
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(
    await page.evaluate(
      (before) => Math.abs(document.querySelector('#conversation').scrollTop - before) <= 1,
      queued,
    ),
    true,
    'A follow frame queued before an expansion does not snap the page',
  );
  const steps = Array.from({ length: 18 }, (_, index) =>
    toolPart({
      id: `flash-step-${index}`,
      name: 'bash',
      preview: toolPreview(`echo ${index}`),
      input: { command: `echo ${index}` },
      result: { kind: 'ok', text: 'ok', attachments: [] },
    }),
  );
  fixture.emit(
    makeMessage(
      'flash-process',
      'render-session',
      [
        {
          id: 'flash-process-thought',
          body: { kind: 'reasoning', text: 'Process start', elapsed_seconds: 1, finished: true },
        },
        ...steps,
        textPart('flash-process-answer', 'Answer below the process'),
      ],
      { parent_id: 'flash-entry' },
    ),
  );
  const processEntry = page.locator('#message-flash-process');
  await processEntry.getByRole('button', { name: '展开过程' }).waitFor();
  const opened = await page.evaluate(async () => {
    const entry = document.querySelector('#message-flash-process');
    const first = {};
    const frame = new Promise((resolve) =>
      requestAnimationFrame(() => {
        const win = entry.querySelector('.process-window');
        const summary = win.querySelector('.thought-block .disclosure-trigger').getBoundingClientRect();
        const view = win.getBoundingClientRect();
        first.top = win.scrollTop;
        first.max = win.scrollHeight - win.clientHeight;
        first.summaryVisible = summary.bottom > view.top && summary.top < view.bottom;
        resolve();
      }),
    );
    entry.querySelector('.message-status').click();
    await frame;
    return first;
  });
  assert.ok(opened.max > 80, 'The opened process is tall enough to scroll');
  assert.ok(
    opened.max - opened.top <= 2 && !opened.summaryVisible,
    'Opening a tall process starts at its tail without flashing the top',
  );
  await revealPage.route('**/api/workspace/tree?**', (route) =>
    route.fulfill({ json: { path: '/fixture/render', entries: [], truncated: false } }),
  );
  await revealPage.getByRole('tab', { name: '文件', exact: true }).click();
  const treeToggle = revealPage.getByRole('button', { name: '显示文件树', exact: true });
  await treeToggle.focus();
  await revealPage.keyboard.press('Control+b');
  assert.equal(
    await treeToggle.getAttribute('aria-pressed'),
    'false',
    'Workspace shortcut toggles the active tree without creating unowned computations',
  );
  await revealPage.close();
  const thinkLines = Array.from({ length: 18 }, (_, index) => `Thought line ${index} keeps streaming.`).join(
    '\n\n',
  );
  const think = makeMessage(
    'think-entry',
    'render-session',
    [
      {
        id: 'think-live',
        body: { kind: 'reasoning', text: thinkLines, elapsed_seconds: 0, finished: false },
      },
    ],
    {
      parent_id: 'flash-entry',
      execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
    },
  );
  fixture.emit(think);
  const liveThought = page.locator('#message-think-entry .thought-block');
  await liveThought.waitFor();
  const thinkingNode = await liveThought.elementHandle();
  assert.equal(
    await liveThought.evaluate((node) => node.hasAttribute('data-expanded')),
    true,
    'Live thinking opens',
  );
  await page.waitForFunction(() => {
    const node = document.querySelector('#message-think-entry .thought-scroll');
    return (
      node &&
      node.scrollHeight > node.clientHeight &&
      node.scrollHeight - node.clientHeight - node.scrollTop <= 2
    );
  });
  const thoughtViewport = await liveThought.locator('.thought-scroll').evaluate((node) => {
    const style = getComputedStyle(node);
    const line = parseFloat(style.lineHeight);
    return {
      max: parseFloat(style.maxHeight),
      expected: 6 * line,
      overflow: style.overflowY,
      scrollbar: style.scrollbarWidth,
      following:
        node.scrollHeight > node.clientHeight && node.scrollHeight - node.clientHeight - node.scrollTop <= 2,
    };
  });
  assert.equal(thoughtViewport.overflow, 'auto');
  assert.equal(thoughtViewport.scrollbar, 'none');
  assert.ok(
    Math.abs(thoughtViewport.max - thoughtViewport.expected) <= 1,
    'Thinking scrolls inside six lines',
  );
  assert.equal(thoughtViewport.following, true, 'Thinking follows its latest line');
  await liveThought.locator('.thought-time').getByText('· 0s', { exact: true }).waitFor();
  const thoughtNow = await page.evaluate(() => Date.now());
  await page.clock.setFixedTime(thoughtNow + 2000);
  await page.clock.runFor(1000);
  await liveThought.locator('.thought-time').getByText('· 2s', { exact: true }).waitFor();
  await liveThought.locator('.thought-scroll').evaluate((node) => {
    node.scrollTop = 0;
    node.dispatchEvent(new Event('scroll'));
  });
  think.parts[0].body.text += '\n\nThought line paused';
  fixture.emit(think);
  await liveThought.getByText('Thought line paused').waitFor();
  assert.equal(
    await liveThought.locator('.thought-scroll').evaluate((node) => node.scrollTop),
    0,
    'Reading earlier thinking pauses tail following',
  );
  await liveThought.locator('.disclosure-trigger').click();
  assert.equal(await liveThought.evaluate((node) => node.hasAttribute('data-expanded')), false);
  think.parts[0].body.text += '\n\nStill thinking';
  fixture.emit(think);
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(await liveThought.locator('.thought-scroll').count(), 0, 'Collapsed thinking has no body');
  assert.equal(
    await liveThought.evaluate((node) => node.hasAttribute('data-expanded')),
    false,
    'A manual collapse stays closed while thinking continues',
  );
  await liveThought.locator('.disclosure-trigger').click();
  await liveThought.getByText('Still thinking', { exact: true }).waitFor();
  assert.equal(await liveThought.evaluate((node) => node.hasAttribute('data-expanded')), true);
  const thinkAnswer = textPart('think-answer', 'Visible after thinking');
  think.parts[0].body.finished = true;
  think.parts = [think.parts[0], thinkAnswer];
  fixture.emit(think);
  await page.locator('#message-think-entry').getByText('Visible after thinking', { exact: true }).waitFor();
  assert.equal(
    await liveThought.evaluate((node) => node.hasAttribute('data-expanded')),
    false,
    'Thinking collapses when the reply starts',
  );
  await page.locator('#message-think-entry').getByRole('button', { name: '收起过程', exact: true }).waitFor();
  await liveThought.locator('.disclosure-trigger').click();
  thinkAnswer.body.text = 'Visible after thinking and more';
  fixture.emit(think);
  await page.getByText('Visible after thinking and more', { exact: true }).waitFor();
  assert.equal(
    await liveThought.evaluate((node) => node.isConnected && node.hasAttribute('data-expanded')),
    true,
  );
  assert.ok(
    await thinkingNode.evaluate((node) => node.isConnected),
    'Thinking updates keep the same disclosure',
  );
  assert.deepEqual(errors, []);
  console.log(
    'Typed entries, safe Markdown, code highlighting, tool details, responsive layout, stable streaming DOM and identity-based commit replacement pass',
  );
} finally {
  await browser.close();
}
