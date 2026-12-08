import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { rpcCall, waitForApp, setTheme } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5191';
const project = process.env.ASH_WEB_TEST_PROJECT_ID;
assert.ok(project, 'Use an isolated browser fixture project');
const fixture = await rpcCall(base, 'project/read', { project_id: project });
assert.ok(fixture.directory.startsWith('/tmp/ash-browser-'), 'Use an isolated browser fixture project');
const otherDirectory = `${fixture.directory}/terminal-other`;
await mkdir(otherDirectory, { recursive: true });
const other = await rpcCall(base, 'project/create', { directory: otherDirectory, name: 'Terminal other' });
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({
  viewport: { width: 1440, height: 960 },
  permissions: ['clipboard-read', 'clipboard-write'],
});
const page = await context.newPage();
const errors = [];
let createdTerminal;
let disconnect;
let offline = false;
let retryAttempts = 0;
await page.routeWebSocket('**/api/workspace/terminal?*', async (socket) => {
  if (offline) {
    retryAttempts++;
    await socket.close({ code: 1011, reason: 'Fixture network outage' });
    return;
  }
  const server = socket.connectToServer();
  disconnect = async () => {
    await server.close();
    await socket.close();
  };
});
page.on('pageerror', (error) => errors.push(error.message));
await page.addInitScript(() => {
  // Use xterm's DOM renderer so the assertion observes rendered cells, not wire bytes.
  // The fallback always calls the original with its canvas receiver.
  // eslint-disable-next-line @typescript-eslint/unbound-method
  const original = { getContext: HTMLCanvasElement.prototype.getContext };
  HTMLCanvasElement.prototype.getContext = function (type, ...args) {
    return type === 'webgl2' ? null : original.getContext.call(this, type, ...args);
  };
});
const call = (method, params = {}) => rpcCall(base, method, { project_id: project, ...params });
const input = page.locator('.xterm-helper-textarea:visible');
async function connected(target = page) {
  await target.waitForFunction(
    () => document.querySelector('.terminal-pane')?.dataset.status === 'connected',
  );
}
async function rendered(text) {
  await page.waitForFunction(
    (text) => document.querySelector('.terminal-host .xterm-rows')?.innerText.includes(text),
    text,
  );
}
async function shell(command, expected) {
  await input.focus();
  await page.keyboard.type(command);
  await page.keyboard.press('Enter');
  await rendered(expected);
}
async function checkProjectedCells() {
  const unicode = 'A界e\u0301Z';
  await rendered(`${unicode}|`);
  await input.focus();
  const cursor = page.locator('.terminal-host .xterm-cursor-bar');
  await cursor.waitFor();
  const view = await cursor.evaluate((cell) => {
    const row = cell.parentElement;
    const glyph = [...row.children].find((span) => span.textContent.includes('界'));
    const rect = cell.getBoundingClientRect();
    const left = row.getBoundingClientRect().left;
    return {
      color: getComputedStyle(glyph).color,
      at: cell.textContent,
      column: (rect.left - left) / rect.width + 1,
      left,
      y: rect.y + rect.height / 2,
      width: rect.width,
    };
  });
  assert.equal(view.color, 'rgb(27, 159, 231)');
  assert.equal(view.at, '|');
  // Starting at column 4: A (1) + 界 (2) + e plus combining acute (1) + Z (1).
  assert.ok(Math.abs(view.column - 9) < 0.1, `Cursor is at column ${view.column}, not 9`);

  await page.mouse.move(view.left + 3.2 * view.width, view.y);
  await page.mouse.down();
  await page.mouse.move(view.left + 8.2 * view.width, view.y, { steps: 10 });
  await page.mouse.up();
  assert.ok(await page.evaluate(() => document.execCommand('copy')));
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), unicode);
}
try {
  await page.goto(`${base}/projects/${project}`);
  await waitForApp(page);
  assert.equal((await call('terminal/list')).length, 0);
  await page.keyboard.press('Control+Backquote');
  await connected();
  const [terminal] = await call('terminal/list');
  createdTerminal = terminal;
  await shell(
    'export ASH_TERMINAL_PROBE=kept; printf \'\\nPROBE_%s\\n\' "$ASH_TERMINAL_PROBE"',
    'PROBE_kept',
  );
  await shell(
    `printf '\\nSCROLL_%s\\n' early; i=0; while [ "$i" -lt 45 ]; do printf 'line %s\\n' "$i"; i=$((i+1)); done; printf 'SCROLL_%s\\n' latest`,
    'SCROLL_latest',
  );
  const host = await page.locator('.terminal-host').elementHandle();
  await page.getByRole('button', { name: '隐藏终端面板', exact: true }).click();
  await page.keyboard.press('Control+Backquote');
  await page.locator('.terminal-dock').waitFor({ state: 'visible' });
  assert.ok(await host.evaluate((node) => node === document.querySelector('.terminal-host')));
  await page.reload();
  await waitForApp(page);
  await connected();
  assert.equal((await call('terminal/list'))[0].id, terminal.id);
  await rendered('SCROLL_latest');
  await input.focus();
  for (let i = 0; i < 10; i++) await page.keyboard.press('Shift+PageUp');
  await rendered('SCROLL_early');
  for (let i = 0; i < 10; i++) await page.keyboard.press('Shift+PageDown');
  await rendered('SCROLL_latest');
  await shell('printf \'\\nRESTORED_%s\\n\' "$ASH_TERMINAL_PROBE"', 'RESTORED_kept');
  await input.focus();
  const pasted = `printf '\\033[?1049h\\033[2J\\033[HALT_%s\\033[2;4H\\033[38;2;27;159;231m%s\\033[0m|\\033[2;9H\\033[6 q' screen 'A界e\u0301Z'; read value; printf '\\033[?1049l'`;
  // Headless Chromium does not offer its native paste shortcut. Exercise the
  // same xterm paste event, with clipboard text but without the browser chrome.
  await input.evaluate((target, text) => {
    const clipboardData = new DataTransfer();
    clipboardData.setData('text/plain', text);
    target.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }));
  }, pasted);
  await page.keyboard.press('Enter');
  await rendered('ALT_screen');
  await page.reload();
  await waitForApp(page);
  await connected();
  await rendered('ALT_screen');
  await checkProjectedCells();
  await input.focus();
  await page.keyboard.press('Enter');
  await rendered('RESTORED_kept');
  const second = await context.newPage();
  await second.goto(`${base}/projects/${project}`);
  await waitForApp(second);
  await connected(second);
  assert.equal((await call('terminal/list')).length, 1);
  await second.close();
  await shell('printf \'\\nDETACHED_%s\\n\' "$ASH_TERMINAL_PROBE"', 'DETACHED_kept');
  const otherButton = page.getByRole('button', { name: '在 Terminal other 中新建会话', exact: true });
  await otherButton.locator('..').hover();
  await otherButton.click();
  await page.waitForURL(`**/projects/${other.id}`);
  await page.locator('.terminal-dock').waitFor({ state: 'detached' });
  assert.equal((await call('terminal/list'))[0].id, terminal.id);
  const originalButton = page.getByRole('button', { name: `在 ${fixture.name} 中新建会话`, exact: true });
  await originalButton.locator('..').hover();
  await originalButton.click();
  await page.waitForURL(`**/projects/${project}`);
  await connected();
  await shell('printf \'\\nPROJECT_%s\\n\' "$ASH_TERMINAL_PROBE"', 'PROJECT_kept');
  offline = true;
  await disconnect();
  await page.waitForFunction(() => document.querySelector('.terminal-pane')?.dataset.status === 'error');
  assert.ok(retryAttempts > 0, 'A sustained outage exercises automatic reconnect first');
  offline = false;
  await page.getByRole('button', { name: '重新连接', exact: true }).click();
  await connected();
  await shell('printf \'\\nRECONNECTED_%s\\n\' "$ASH_TERMINAL_PROBE"', 'RECONNECTED_kept');
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const width of [1440, 375]) {
      await page.setViewportSize({ width, height: 960 });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    }
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.getByRole('button', { name: `结束 ${terminal.title}`, exact: true }).click();
  await page.locator('.terminal-dock').waitFor({ state: 'detached' });
  assert.equal((await call('terminal/list')).length, 0);
  assert.deepEqual(errors, []);
  console.log(
    'Terminal: clipboard paste, wide/combining Unicode, truecolor, cursor and drag-copy passed; reload restores scrollback and alternate screen; project switching and network reconnect preserve shell state; explicit stop ends the terminal.',
  );
} catch (error) {
  console.error('on failure', await call('terminal/list'));
  console.error(await page.locator('body').innerText());
  console.error(
    await page.evaluate(() =>
      Object.fromEntries(Object.entries(localStorage).filter(([key]) => key.startsWith('ash:terminal'))),
    ),
  );
  throw error;
} finally {
  if (createdTerminal) await call('terminal/stop', { terminal_id: createdTerminal.id });
  await browser.close();
}
