import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { rpcCall, trackTerminalOutput, waitForApp, setTheme } from './test-helpers.js';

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
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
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
await trackTerminalOutput(page);
const call = (method, params = {}) => rpcCall(base, method, { project_id: project, ...params });
const input = page.locator('.xterm-helper-textarea:visible');
async function connected(target = page) {
  await target.waitForFunction(
    () => document.querySelector('.terminal-pane')?.dataset.status === 'connected',
  );
}
async function shell(command, expected) {
  await input.focus();
  await page.keyboard.type(command);
  await page.keyboard.press('Enter');
  await page.waitForFunction(
    (expected) =>
      (window.terminalOutput.get(document.querySelector('.terminal-host')) || '').includes(expected),
    expected,
  );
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
  const host = await page.locator('.terminal-host').elementHandle();
  await page.getByRole('button', { name: '隐藏终端面板', exact: true }).click();
  await page.keyboard.press('Control+Backquote');
  await page.locator('.terminal-dock').waitFor({ state: 'visible' });
  assert.ok(await host.evaluate((node) => node === document.querySelector('.terminal-host')));
  await page.reload();
  await waitForApp(page);
  await connected();
  assert.equal((await call('terminal/list'))[0].id, terminal.id);
  await shell('printf \'\\nRESTORED_%s\\n\' "$ASH_TERMINAL_PROBE"', 'RESTORED_kept');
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
    'Terminal: hide preserves DOM; reload, second browser detach, project switching and network reconnect preserve shell state; explicit stop ends the terminal; light/dark desktop/narrow checks passed.',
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
