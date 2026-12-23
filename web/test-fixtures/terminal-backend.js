import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { openSettings } from '../test-helpers.js';

const [origin, session, archived] = process.argv.slice(2);
const browser = await chromium.launch({
  channel: 'chromium',
  args: [
    '--disable-background-networking',
    '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
    '--no-proxy-server',
  ],
});
try {
  const context = await browser.newContext({ serviceWorkers: 'block', reducedMotion: 'reduce' });
  context.setDefaultTimeout(5000);
  const page = await context.newPage();
  await page.addInitScript(() => {
    window.WebSocket = class extends WebSocket {
      constructor(...args) {
        super(...args);
        if (new URL(this.url).pathname === '/rpc') window.rpcSocket = this;
      }
    };
  });
  const received = [];
  const sockets = [];
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('response', (response) => {
    if (response.status() < 400) return;
    const path = new URL(response.url()).pathname;
    errors.push(`${response.status()} ${path}`);
  });
  page.on('websocket', (socket) => {
    socket.on('socketerror', (error) => errors.push(`${new URL(socket.url()).pathname}: ${error}`));
    if (new URL(socket.url()).pathname !== '/api/workspace/terminal') return;
    const entry = { socket, sizes: [], closed: false };
    sockets.push(entry);
    socket.on('close', () => (entry.closed = true));
    socket.on('framereceived', ({ payload }) => {
      if (typeof payload === 'string') {
        const message = JSON.parse(payload);
        if (message.type === 'size') entry.sizes.push(message);
      } else received.push(payload);
    });
  });
  const until = async (check, message) => {
    const end = Date.now() + 5000;
    while (!check() && Date.now() < end) await new Promise((resolve) => setTimeout(resolve, 25));
    assert.ok(check(), message);
  };
  const output = () => Buffer.concat(received).toString('utf8');
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.goto(`${origin}/sessions/${session}`);
  const composer = page.locator('.composer textarea');
  const composerNode = await composer.elementHandle();
  await composer.fill('fixture draft remains').catch(async (error) => {
    throw new Error(`${await page.locator('body').innerText()}\n${errors.join('\n')}`, { cause: error });
  });
  await page.keyboard.press('Control+Backquote');
  const connected = page.locator('.terminal-pane[data-status=connected]:visible');
  const terminal = page.locator('.terminal-host .xterm');
  await connected.waitFor();
  const original = await terminal.elementHandle();
  const input = page.locator('.xterm-helper-textarea:visible');
  await input.focus();
  // The quoted parts keep the marker out of terminal input echo.
  await page.keyboard.type("printf '%s%s\\n' 'FLAT_' 'PTY_OK'");
  await page.keyboard.press('Enter');
  await until(() => output().includes('FLAT_PTY_OK'), 'PTY executes the input and emits the result');
  const reconnect = page.waitForEvent('websocket', (socket) => new URL(socket.url()).pathname === '/rpc');
  await page.evaluate(() => window.rpcSocket.close());
  const rpc = await reconnect;
  await rpc.waitForEvent('framesent', ({ payload }) => JSON.parse(payload).method === 'terminal/list');
  assert.ok(await original.evaluate((node) => node.isConnected));
  assert.equal(sockets.length, 1);
  assert.equal(sockets[0].closed, false);
  const initial = sockets[0].sizes.at(-1);
  assert.ok(initial);
  await page.setViewportSize({ width: 1024, height: 768 });
  await until(() => sockets[0].sizes.at(-1)?.cols !== initial.cols, 'PTY receives new columns');
  await page.keyboard.press('Control+Backquote');
  await page.locator('.terminal-dock').waitFor({ state: 'hidden' });
  await until(() => sockets[0].closed, 'hiding terminal releases the attachment');
  received.length = 0;
  await page.keyboard.press('Control+Backquote');
  await connected.waitFor();
  await until(() => output().includes('FLAT_PTY_OK'), 'fresh attachment restores the screen');
  assert.equal(sockets.length, 2);
  assert.ok(
    await original.evaluate(
      (node) => node.isConnected && node === document.querySelector('.terminal-host .xterm'),
    ),
  );
  assert.equal(await composer.inputValue(), 'fixture draft remains');
  await input.focus();
  await page.keyboard.type('exit');
  await page.keyboard.press('Enter');
  await page.locator('.terminal-dock').waitFor({ state: 'hidden' });
  assert.equal(await composer.inputValue(), 'fixture draft remains');
  const other = await context.newPage();
  await other.goto(`${origin}/sessions/${session}`);
  await openSettings(page, '归档会话');
  const archives = page.getByRole('tabpanel', { name: '归档会话' });
  await archives.getByText('暂无归档会话').waitFor();
  const target = other.locator(`[data-sidebar-projects] [data-session="${archived}"]`);
  await target.click({ button: 'right' });
  await other.getByRole('menuitem', { name: '归档会话', exact: true }).click();
  await other
    .getByRole('alertdialog', { name: '归档会话' })
    .getByRole('button', { name: '归档会话', exact: true })
    .click();
  await archives.locator(`[data-session="${archived}"]`).waitFor();
  assert.ok(await composerNode.evaluate((node) => node.isConnected));
  assert.equal(await composer.inputValue(), 'fixture draft remains');
  await other.close();
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
