import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { mockTextConversation, setTheme, waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5194';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox', '--enable-unsafe-swiftshader'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const rawSvg = '<svg id="model-svg" onload="window.modelSvgExecuted = true"><path d="M0 0h24v24H0z" /></svg>';
const markdown = `- [x] Completed task\n- [ ] Pending task\n\n${rawSvg}`;
const files = [
  ['main.rs', 'text/plain', 'fn main() {}', 'code'],
  ['settings.json', 'application/json', '{"enabled":true}', 'config'],
  ['notes.md', 'text/markdown', '# Notes', 'text'],
];
const png = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aN1cAAAAASUVORK5CYII=',
  'base64',
);
const output = page.locator('[data-turn="render-session-turn"] .assistant-message');
const tasks = output.locator('.markdown .task-check');
const attachments = page.locator('#composer .composer-attachments');
const hideTerminal = page.getByRole('button', { name: '隐藏终端面板', exact: true });
let terminalConnections = 0;
let terminalClosures = 0;

async function checkSize(locator, width, height = width) {
  const box = await locator.boundingBox();
  assert.ok(box, 'The icon is visible');
  assert.equal(box.width, width);
  assert.equal(box.height, height);
}

async function checkIcons() {
  for (const [name, , , kind] of files) {
    const attachment = attachments.locator('.composer-file').filter({ hasText: name });
    const icon = attachment.locator(':scope > svg.file-type-icon');
    assert.equal(await icon.getAttribute('data-file-type'), kind);
    assert.equal(await icon.getAttribute('aria-hidden'), 'true');
    await checkSize(icon, 14);
    await attachment
      .getByRole('button', { name: `移除 ${name}`, exact: true })
      .locator('svg.lucide-x')
      .waitFor();
  }
  const thumbnail = attachments.getByRole('img', { name: '待发送图片', exact: true });
  await checkSize(thumbnail, 72, 60);
  assert.ok(await thumbnail.evaluate((image) => image.complete && image.naturalWidth > 0));
  assert.equal(await attachments.locator('.composer-image > svg').count(), 0);

  assert.equal(await tasks.count(), 2);
  const checked = output.getByRole('img', { name: '已完成', exact: true });
  const unchecked = output.getByRole('img', { name: '未完成', exact: true });
  await checkSize(checked, 14);
  await checkSize(unchecked, 14);
  const check = checked.locator('svg');
  assert.equal(await check.count(), 1);
  await checkSize(check, 12);
  assert.equal(await check.getAttribute('aria-hidden'), 'true');
  assert.equal(await check.getAttribute('viewBox'), '0 0 24 24');
  const glyph = await check.evaluate((node) => ({
    stroke: getComputedStyle(node).stroke,
    color: getComputedStyle(node).color,
    width: getComputedStyle(node).strokeWidth,
  }));
  assert.equal(glyph.stroke, glyph.color);
  assert.equal(
    glyph.width,
    await hideTerminal.locator('svg').evaluate((node) => getComputedStyle(node).strokeWidth),
  );
  assert.equal(await check.locator('path').getAttribute('d'), 'M20 6 9 17l-5-5');
  assert.equal(await checked.textContent(), '');
  assert.equal(await unchecked.locator('svg').count(), 0);
  assert.equal(await unchecked.textContent(), '');
  assert.equal(await tasks.locator('input, button, [tabindex="0"]').count(), 0);
  assert.equal(await output.locator('.markdown #model-svg').count(), 0);
  assert.equal(await output.locator('.markdown svg').count(), 1, 'Only the trusted task check becomes SVG');
  assert.ok((await output.locator('.markdown').innerText()).includes(rawSvg));
  assert.equal(await page.evaluate(() => window.modelSvgExecuted), undefined);

  await hideTerminal.locator('svg.lucide-panel-bottom-close').waitFor();
  assert.equal(await hideTerminal.locator('svg.lucide-x').count(), 0);
  assert.equal(await hideTerminal.locator('svg').getAttribute('aria-hidden'), 'true');
  await page.getByRole('button', { name: '结束 终端 1', exact: true }).locator('svg.lucide-x').waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
}

try {
  const { sockets } = await mockTextConversation(page, markdown);
  await page.routeWebSocket('**/api/workspace/terminal?*', (socket) => {
    terminalConnections++;
    socket.onClose(() => terminalClosures++);
    let ready = false;
    socket.onMessage((raw) => {
      if (typeof raw !== 'string') return;
      const message = JSON.parse(raw);
      if (message.type !== 'resize') return;
      if (!ready) {
        ready = true;
        socket.send(JSON.stringify({ type: 'ready' }));
      }
      socket.send(JSON.stringify({ type: 'size', cols: message.cols, rows: message.rows }));
      socket.send(Buffer.from('Icon regression terminal fixture\r\n'));
    });
  });
  await page.goto(base);
  await waitForApp(page);
  await tasks.first().waitFor();

  const favicon = await page.evaluate(async () => {
    const link = document.querySelector('link[rel="icon"]');
    const response = await fetch(link.href);
    const svg = new DOMParser().parseFromString(await response.text(), 'image/svg+xml');
    return {
      status: response.status,
      href: new URL(link.href).pathname,
      marks: svg.querySelectorAll('path#ash-mark').length,
      paths: svg.querySelectorAll('path').length,
      use: svg.documentElement.querySelector(':scope > use')?.getAttribute('href'),
      inset: svg.documentElement.querySelector(':scope > use')?.getAttribute('transform'),
      parseErrors: svg.querySelectorAll('parsererror').length,
    };
  });
  assert.deepEqual(favicon, {
    status: 200,
    href: '/favicon.svg',
    marks: 1,
    paths: 1,
    use: '#ash-mark',
    inset: 'translate(4 4)',
    parseErrors: 0,
  });
  const logos = page.locator('svg.ash-logo');
  assert.ok((await logos.count()) > 0);
  for (const logo of await logos.all()) {
    assert.equal(await logo.getAttribute('aria-hidden'), 'true');
    assert.equal(await logo.locator('path').count(), 0, 'The app does not duplicate the favicon mark');
    assert.equal(await logo.locator('use').getAttribute('href'), '/favicon.svg#ash-mark');
  }

  await page
    .locator('#composer input[type="file"]')
    .setInputFiles([
      ...files.map(([name, mimeType, text]) => ({ name, mimeType, buffer: Buffer.from(text) })),
      { name: 'thumbnail.png', mimeType: 'image/png', buffer: png },
    ]);
  await attachments.getByRole('img', { name: '待发送图片', exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelector('.composer-image img')?.complete);
  await page.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text) => {
          window.copiedMessage = text;
        },
      },
    }),
  );
  await output.hover();
  await output.getByRole('button', { name: '复制', exact: true }).click();
  await page.waitForFunction(() => window.copiedMessage !== undefined);
  assert.equal(await page.evaluate(() => window.copiedMessage), markdown);
  assert.equal(await page.evaluate(() => window.copiedMessage.includes('✓')), false);

  await page.keyboard.press('Control+Backquote');
  await page.locator('.terminal-pane[data-status="connected"]').waitFor();
  await mkdir('../tmp/ui-review', { recursive: true });
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
    ]) {
      await page.setViewportSize(viewport);
      await checkIcons();
      await page.screenshot({ path: `../tmp/ui-review/icon-consistency-${theme}-${viewport.width}.png` });
    }
  }
  await hideTerminal.click();
  await page.locator('.terminal-dock').waitFor({ state: 'hidden' });
  assert.equal(terminalClosures, 1, 'Hiding the dock releases the terminal attachment');
  await page.keyboard.press('Control+Backquote');
  await page.locator('.terminal-pane[data-status="connected"]').waitFor();
  assert.equal(terminalConnections, 2, 'Restoring the dock reattaches to its terminal');
  assert.equal(sockets.calls.filter(({ method }) => method === 'terminal/create').length, 1);
  assert.equal(sockets.calls.filter(({ method }) => method === 'terminal/stop').length, 0);
  await hideTerminal.click();
  for (const [name] of files) {
    await attachments.getByRole('button', { name: `移除 ${name}`, exact: true }).click();
    assert.equal(await attachments.locator('.composer-file').filter({ hasText: name }).count(), 0);
  }
  await attachments.getByRole('button', { name: '移除图片', exact: true }).click();
  await attachments.waitFor({ state: 'detached' });
  assert.deepEqual(errors, []);
  console.log(
    'Shared branding, file attachments, task SVGs and distinct terminal hide/close icons passed in both themes and viewport sizes',
  );
} finally {
  await browser.close();
}
