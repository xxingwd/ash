import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mockConversation, waitForApp, setTheme, textPart, zeroUsage, makeMessage } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [],
  external = [];
page.on('pageerror', (error) => errors.push(error.message));
await page.route('**/*', (route) => {
  const url = new URL(route.request().url());
  if (['http:', 'https:'].includes(url.protocol) && !['127.0.0.1', 'localhost'].includes(url.hostname)) {
    external.push(url.href);
    return route.abort();
  }
  return route.continue();
});
const fence = (source) => `\`\`\`mermaid\n${source}\n\`\`\``;
const flow = 'flowchart LR\n  A[开始] --> B[完成]';
const sequence = 'sequenceDiagram\n  Alice->>Bob: Hello';
try {
  const fixture = await mockConversation(
    page,
    `Stable paragraph\n\n${fence(flow)}\n\n${fence(sequence)}\n\n\`\`\`rust\nfn main() {}\n\`\`\``,
  );
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5194');
  await waitForApp(page);
  await page.waitForFunction(() => document.querySelectorAll('img.mermaid-diagram').length === 2);
  await page.waitForFunction(() => document.querySelector('code[data-language="rust"] span[style]'));
  const cards = page.locator('.code-card');
  assert.equal(await cards.nth(0).locator('.code-block').isVisible(), false);
  assert.match(
    await cards
      .nth(0)
      .locator('.mermaid-diagram')
      .evaluate((node) => decodeURIComponent(node.src)),
    /开始/,
  );
  const ids = await page.locator('.mermaid-diagram').evaluateAll((nodes) => nodes.map((node) => node.src));
  assert.equal(new Set(ids).size, 2);
  await cards.nth(0).getByRole('button', { name: '显示 Mermaid 源码' }).click();
  assert.equal(await cards.nth(0).locator('.code-block').isVisible(), true);
  assert.equal(await cards.nth(0).locator('code').textContent(), flow);
  await page.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text) => {
          window.copiedMermaid = text;
        },
      },
    }),
  );
  await cards.nth(0).getByRole('button', { name: '复制代码' }).click();
  assert.equal(await page.evaluate(() => window.copiedMermaid), flow);
  await cards.nth(0).getByRole('button', { name: '显示 Mermaid 图表' }).click();

  // Unrelated text updates must not replace the diagram or its surrounding text selection.
  const svg = await cards.nth(0).locator('.mermaid-diagram').elementHandle();
  await page
    .locator('.markdown p')
    .first()
    .evaluate((node) => {
      const range = document.createRange();
      range.selectNodeContents(node);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      window.mermaidRemoved = false;
      const diagram = document.querySelector('.mermaid-diagram');
      new MutationObserver((records) => {
        if (
          records.some((record) =>
            [...record.removedNodes].some((removed) => removed === diagram || removed.contains(diagram)),
          )
        )
          window.mermaidRemoved = true;
      }).observe(document.querySelector('.markdown-host'), { childList: true, subtree: true });
    });
  const nextMessage = makeMessage(
    'next-entry',
    'render-session',
    [textPart('next-text', 'Additional paragraph')],
    {
      parent_id: 'output-entry',
    },
  );
  fixture.emit(nextMessage);
  await page.getByText('Additional paragraph', { exact: true }).waitFor();
  assert.equal(await svg.evaluate((node) => node.isConnected), true);
  assert.equal(await page.evaluate(() => window.mermaidRemoved), false);
  assert.equal(await page.evaluate(() => window.getSelection().toString()), 'Stable paragraph');
  await page.evaluate(() => window.getSelection().removeAllRanges());

  for (const theme of ['dark', 'light']) {
    const oldSource = await cards.nth(0).locator('.mermaid-diagram').getAttribute('src');
    await setTheme(page, theme);
    await page.waitForFunction((src) => document.querySelector('.mermaid-diagram')?.src !== src, oldSource);
    for (const width of [1440, 375, 320]) {
      await page.setViewportSize({ width, height: 812 });
      await page.mouse.move(0, 0);
      await page.waitForFunction(() => document.documentElement.scrollWidth <= innerWidth);
      const controls = await cards
        .nth(0)
        .locator('.code-actions button')
        .evaluateAll((nodes) => nodes.map((node) => node.getBoundingClientRect().top));
      assert.equal(controls.length, 2);
      assert.ok(
        Math.abs(controls[0] - controls[1]) <= 2,
        'Diagram/source and copy controls stay on one line',
      );
      const box = await cards.nth(0).locator('.mermaid-diagram').boundingBox();
      assert.ok(box.width > 0 && box.height > 0);
    }
  }

  // Render only after the Text finishes; a subsequent Text can still be streaming.
  const message = makeMessage('stream-entry', 'render-session', [textPart('stream-text', fence(flow))], {
    parent_id: 'output-entry',
    execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
  });
  fixture.emit(message);
  const streaming = page.locator('#message-stream-entry');
  await streaming.locator('code[data-language="mermaid"]').waitFor();
  assert.equal(await streaming.locator('.mermaid-diagram').count(), 0);
  message.parts.push(textPart('later-text', 'Streaming next block'));
  fixture.emit(message);
  await streaming.locator('.mermaid-diagram').waitFor();
  const liveSvg = await streaming.locator('.mermaid-diagram').elementHandle();
  message.parts[1].body.text += ' appended';
  fixture.emit(message);
  await page.getByText('Streaming next block appended', { exact: true }).waitFor();
  assert.equal(await liveSvg.evaluate((node) => node.isConnected), true);

  // A broken diagram must retain source and must not poison the global render queue.
  await fixture(`${fence('not a diagram')}\n\n${fence(sequence)}`);
  await page.locator('.mermaid-error').waitFor();
  await page.locator('.mermaid-diagram').waitFor();
  assert.equal(await cards.nth(0).locator('.code-block').isVisible(), true);
  assert.equal(await cards.nth(0).locator('code').textContent(), 'not a diagram');

  // Directives cannot loosen security, add global CSS or enable active HTML/links.
  await fixture(
    fence(
      `%%{init: {"securityLevel":"loose","themeCSS":"body { opacity: 0 !important; }","flowchart":{"htmlLabels":true}}}%%\nflowchart LR\nA["<img src='https://evil.invalid/pixel' onerror='window.mermaidXss=true'>"] --> B[Safe]\nclick B "javascript:window.mermaidXss=true"`,
    ),
  );
  await page.locator('.mermaid-diagram').waitFor();
  assert.equal(
    await page.locator('.mermaid-diagram').evaluate((node) => {
      const svg = new DOMParser().parseFromString(
        decodeURIComponent(node.src.split(',')[1]),
        'image/svg+xml',
      );
      return svg.querySelectorAll('a, image, img, foreignObject, script').length;
    }),
    0,
  );
  assert.equal(await page.evaluate(() => window.mermaidXss), undefined);
  assert.equal(await page.evaluate(() => getComputedStyle(document.body).opacity), '1');
  // Native image nodes and resource-bearing CSS must not fetch, even during measurement.
  await fixture(
    fence('flowchart LR\nA@{ img: "https://evil.invalid/native", label: "Image", h: 60 } --> B[Safe]'),
  );
  await page.locator('.mermaid-error').waitFor();
  assert.equal(await cards.nth(0).locator('.code-block').isVisible(), true);
  await fixture(fence('classDiagram\nclass Foo\nclassDef default fill:url(https://evil.invalid/class)'));
  await page.locator('.mermaid-diagram').waitFor();
  await page.waitForFunction(() => {
    const image = document.querySelector('.mermaid-diagram');
    return image?.complete && image.naturalWidth > 0;
  });
  assert.deepEqual(external, []);
  assert.deepEqual(errors, []);
  console.log(
    'Mermaid rendering, source/copy, themes, responsive layout, continuity, streaming, errors and sanitization pass',
  );
} finally {
  await browser.close();
}
