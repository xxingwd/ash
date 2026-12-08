import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { mockTextConversation, waitForApp, setTheme } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox', '--enable-unsafe-swiftshader'],
});
await mkdir('../tmp/ui-review', { recursive: true });
const errors = [];

async function openTerminal({ deviceScaleFactor = 1, webgl = true } = {}) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, deviceScaleFactor });
  const page = await context.newPage();
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('console', (message) => {
    if (message.type() === 'warning' && message.text().includes('will never be disposed'))
      errors.push(message.text());
  });
  if (!webgl)
    await page.addInitScript(() => {
      const getContext = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (type, ...args) {
        return type === 'webgl2' ? null : getContext.call(this, type, ...args);
      };
    });
  await mockTextConversation(page, 'Terminal rendering fixture');
  const connections = [];
  await page.routeWebSocket('**/api/workspace/terminal?*', (socket) => {
    const closed = Promise.withResolvers();
    const connection = {
      socket,
      sizes: [],
      acks: [],
      input: '',
      closed: closed.promise,
      render(cols, rows, marker = 'BOTTOM_ROW') {
        socket.send(JSON.stringify({ type: 'size', cols, rows }));
        const snapshot = Buffer.from(`\x1bcRETAINED_OUTPUT\x1b[${rows};1H${marker}`);
        socket.send(snapshot);
        return snapshot.byteLength;
      },
    };
    socket.onClose(() => closed.resolve());
    connections.push(connection);
    socket.onMessage((raw) => {
      if (typeof raw !== 'string') {
        connection.input += raw.toString();
        return;
      }
      const message = JSON.parse(raw);
      if (message.type === 'ack') {
        connection.acks.push(message);
        return;
      }
      assert.equal(message.type, 'resize', 'The first frame provides dimensions before ready');
      if (!connection.sizes.length) socket.send(JSON.stringify({ type: 'ready' }));
      connection.sizes.push(message);
      connection.render(message.cols, message.rows);
    });
  });
  await page.goto(base);
  await waitForApp(page);
  await page.keyboard.press('Control+Backquote');
  await page.locator(webgl ? '.xterm-screen canvas:not(.xterm-link-layer)' : '.xterm-rows').waitFor();
  return { context, page, connections };
}

async function checkGeometry(page, connection) {
  await page
    .waitForFunction(
      () => {
        const host = document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host');
        const screen = host?.querySelector('.xterm-screen');
        if (!screen) return false;
        const h = host.getBoundingClientRect(),
          s = screen.getBoundingClientRect();
        const style = getComputedStyle(host.querySelector('.xterm'));
        const left = s.left - h.left,
          right = h.right - s.right;
        const top = s.top - h.top,
          bottom = h.bottom - s.bottom;
        return (
          s.width > 0 &&
          s.height > 0 &&
          Math.min(left, right, top, bottom) >= 3.9 &&
          Math.abs(left - right) < 0.1 &&
          Math.abs(top - bottom) < 0.1 &&
          Math.abs(parseFloat(style.paddingTop) - top) < 0.1 &&
          Math.abs(parseFloat(style.paddingLeft) - left) < 0.1 &&
          h.bottom <= innerHeight &&
          h.right <= innerWidth &&
          document.documentElement.scrollWidth <= innerWidth
        );
      },
      undefined,
      { timeout: 5000 },
    )
    .catch(async (error) => {
      const geometry = await page.locator('.terminal-host:visible').evaluate((host) => {
        const xterm = host.querySelector('.xterm');
        return {
          host: host.getBoundingClientRect().toJSON(),
          screen: xterm.querySelector('.xterm-screen').getBoundingClientRect().toJSON(),
          padding: getComputedStyle(xterm).padding,
        };
      });
      throw new Error(
        `Terminal geometry did not settle: ${JSON.stringify({ geometry, size: connection.sizes.at(-1) })}`,
        { cause: error },
      );
    });
  assert.ok(connection.sizes.length > 0, 'The PTY receives the fitted dimensions');
  const size = connection.sizes.at(-1);
  const layout = await page.locator('.terminal-host:visible').evaluate((host) => {
    const h = host.getBoundingClientRect(),
      s = host.querySelector('.xterm-screen').getBoundingClientRect();
    return {
      width: h.width,
      height: h.height,
      screenWidth: s.width,
      screenHeight: s.height,
      viewportBackground: getComputedStyle(host.querySelector('.xterm-viewport')).backgroundColor,
    };
  });
  const cellWidth = layout.screenWidth / size.cols,
    cellHeight = layout.screenHeight / size.rows;
  assert.ok(
    layout.width - layout.screenWidth < 8 + cellWidth + 1,
    'No unused scrollbar gutter or whole column',
  );
  assert.ok(layout.height - layout.screenHeight < 8 + cellHeight + 1, 'No unused whole row');
  assert.equal(
    layout.viewportBackground,
    'rgba(0, 0, 0, 0)',
    'The legacy viewport does not leave a black border',
  );
  return size;
}

try {
  for (const deviceScaleFactor of [1, 1.25]) {
    const { context, page, connections } = await openTerminal({ deviceScaleFactor });
    let connection = connections[0];
    const original = await page.locator('.terminal-host .xterm').elementHandle();
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
      { width: 320, height: 568 },
      { width: 812, height: 375 },
    ]) {
      await page.setViewportSize(viewport);
      await checkGeometry(page, connection);
    }
    await page.setViewportSize({ width: 1440, height: 960 });
    const handle = page.getByRole('separator', { name: '调整终端高度' });
    await handle.focus();
    await page.keyboard.press('Home');
    const initial = await checkGeometry(page, connection);
    await page.keyboard.press('ArrowUp');
    await checkGeometry(page, connection);
    await page.keyboard.press('ArrowDown');
    assert.deepEqual(
      await checkGeometry(page, connection),
      initial,
      'Padding does not accumulate after resizing',
    );
    await setTheme(page, 'dark');
    await checkGeometry(page, connection);
    await page.screenshot({ path: `../tmp/ui-review/terminal-webgl-dark-${deviceScaleFactor}.png` });
    await setTheme(page, 'light');
    await page.keyboard.press('Control+Backquote');
    await page.locator('.terminal-dock').waitFor({ state: 'hidden' });
    await connection.closed;
    const hiddenSizes = connection.sizes.length;
    await page.setViewportSize({ width: 1024, height: 768 });
    assert.equal(connection.sizes.length, hiddenSizes, 'Hidden terminals never resize another client');
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.keyboard.press('Control+Backquote');
    await page.locator('.terminal-pane[data-status=connected]:visible').waitFor();
    connection = connections.at(-1);
    await checkGeometry(page, connection);
    assert.ok(
      await original.evaluate(
        (node) => node.isConnected && node === document.querySelector('.terminal-host .xterm'),
      ),
    );
    await page.keyboard.press('Control+Shift+Backquote');
    await page.getByRole('tab', { name: '终端 2', exact: true }).waitFor();
    await page.locator('.terminal-pane[data-status=connected]:visible').waitFor();
    await page.getByRole('tab', { name: '终端 1', exact: true }).click();
    await page.locator('.terminal-pane[data-status=connected]:visible').waitFor();
    connection = connections.at(-1);
    await checkGeometry(page, connection);
    assert.equal(
      connections.length,
      4,
      'Only restoring or switching the visible terminal creates an attachment',
    );
    await Promise.all(connections.slice(0, -1).map((item) => item.closed));
    await page.getByRole('tab', { name: '文件', exact: true }).click();
    const treeToggle = page.getByRole('button', { name: '显示文件树', exact: true });
    await treeToggle.waitFor();
    await page.locator('.xterm-helper-textarea:visible').focus();
    await page.keyboard.press('Control+b');
    assert.equal(
      await page.locator('.left-rail').isVisible(),
      false,
      'Terminal focus keeps Ctrl+B on the global sidebar action',
    );
    assert.equal(
      await treeToggle.getAttribute('aria-pressed'),
      'true',
      'A selected workspace tree does not handle terminal keys',
    );
    await page.keyboard.press('Control+b');
    await page.keyboard.press('Control+c');
    assert.ok(connection.input.includes('\x03'), 'Ctrl+C still reaches the terminal');
    await page.locator('.xterm-helper-textarea:visible').focus();
    await page.keyboard.type('echo input');
    assert.ok(connection.input.includes('echo input'), 'WebGL keeps PTY keyboard input working');
    await page.evaluate(() => {
      const canvas = document.querySelector(
        '.terminal-dock-content:not([hidden]) .xterm-screen canvas:not(.xterm-link-layer)',
      );
      canvas.getContext('webgl2').getExtension('WEBGL_lose_context').loseContext();
    });
    await page.locator('.terminal-dock-content:not([hidden]) .xterm-rows').waitFor();
    await page.waitForFunction(() =>
      document
        .querySelector('.terminal-dock-content:not([hidden]) .xterm-rows')
        .innerText.includes('BOTTOM_ROW'),
    );
    await checkGeometry(page, connection);
    assert.ok(
      await original.evaluate((node) => node.isConnected),
      'Renderer fallback keeps the terminal instance',
    );
    await page.screenshot({ path: `../tmp/ui-review/terminal-dom-fallback-${deviceScaleFactor}.png` });
    await context.close();
  }
  const { context, page, connections } = await openTerminal({ webgl: false });
  const local = await checkGeometry(page, connections[0]);
  await page.waitForFunction(() => document.querySelector('.xterm-rows').innerText.includes('BOTTOM_ROW'));
  // Another attachment owns the size now. Apply its size before interpreting its VT coordinates.
  const shared = { cols: local.cols - 7, rows: local.rows + 2 };
  const proposed = connections[0].sizes.length;
  const ackStart = connections[0].acks.length;
  const expectedBytes = connections[0].render(shared.cols, shared.rows, 'SHARED_界');
  await page.waitForFunction(({ rows }) => {
    const lines = document.querySelector('.xterm-rows');
    return lines?.children.length === rows && lines.lastElementChild.textContent.includes('SHARED_界');
  }, shared);
  const deadline = Date.now() + 3000;
  while (connections[0].acks.length === ackStart && Date.now() < deadline)
    await new Promise((resolve) => setTimeout(resolve, 20));
  assert.deepEqual(connections[0].acks.slice(ackStart), [{ type: 'ack', bytes: expectedBytes }]);
  assert.equal(connections[0].sizes.length, proposed, 'Do not send the canonical size back as a proposal');
  connections[0].socket.send('invalid terminal control');
  await page.locator('.terminal-pane[data-status="error"]').waitFor();
  await page.getByRole('button', { name: '重新连接', exact: true }).click();
  await page.locator('.terminal-pane[data-status="connected"]').waitFor();
  assert.equal(connections.length, 2, 'Retry creates one replacement connection');
  let closeTimeout;
  try {
    await Promise.race([
      connections[0].closed,
      new Promise((_, reject) => {
        closeTimeout = setTimeout(
          () => reject(new Error('Retry must close the old terminal connection')),
          1000,
        );
      }),
    ]);
  } finally {
    clearTimeout(closeTimeout);
  }
  await checkGeometry(page, connections[1]);
  const original = await page.locator('.terminal-host .xterm').elementHandle();
  await page.locator('#message-input').focus();
  connections[1].socket.close({ code: 1012, reason: 'isolated transport interruption' });
  await page.locator('.terminal-pane[data-status="connected"]').waitFor();
  assert.equal(connections.length, 3, 'Unexpected disconnect automatically reattaches once');
  assert.ok(await original.evaluate((node) => node === document.querySelector('.terminal-host .xterm')));
  assert.ok(
    await page.locator('#message-input').evaluate((node) => node === document.activeElement),
    'Background recovery never steals composer focus',
  );
  await checkGeometry(page, connections[2]);
  connections[2].socket.send(JSON.stringify({ type: 'unknown' }));
  await page.locator('.terminal-pane[data-status="error"]').waitFor();
  await page.evaluate(() => window.dispatchEvent(new Event('online')));
  await page.locator('.terminal-pane[data-status="connected"]').waitFor();
  assert.equal(connections.length, 4, 'Network recovery can resume an active failed attachment');
  connections[3].socket.close({ code: 1012 });
  await page.keyboard.press('Control+Backquote');
  await page.locator('.terminal-dock').waitFor({ state: 'hidden' });
  await new Promise((resolve) => setTimeout(resolve, 2500));
  assert.equal(connections.length, 4, 'Hiding a terminal cancels the pending retry');
  await page.evaluate(() => window.dispatchEvent(new Event('online')));
  assert.equal(connections.length, 4, 'Network recovery never attaches a hidden terminal');
  await context.close();
  assert.deepEqual(errors, []);
  console.log(
    'WebGL default, balanced cell padding, responsive bottom rows, resize stability, retained tabs/input and DOM fallbacks passed',
  );
} finally {
  await browser.close();
}
