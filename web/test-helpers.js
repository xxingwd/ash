export { rpcCall } from './test-fixtures/rpc.js';
export { mockTextConversation } from './test-fixtures/conversation.js';

export async function waitForApp(page) {
  await page.locator('#main-content').waitFor();
}

export async function clickNewSession(page) {
  const button = page.getByRole('button', { name: /^在 .+ 中新建会话$/ }).first();
  await button.locator('..').hover();
  await button.click();
  await page.waitForURL((url) => /^\/(?:board\/)?projects\/[^/]+$/.test(url.pathname));
}

// Observe PTY output independently of xterm's DOM or WebGL renderer.
export async function trackTerminalOutput(page) {
  await page.addInitScript(() => {
    window.terminalOutput = new WeakMap();
    const NativeWebSocket = window.WebSocket;
    window.WebSocket = class extends NativeWebSocket {
      constructor(...args) {
        super(...args);
        if (new URL(String(args[0]), location.href).pathname !== '/api/workspace/terminal') return;
        const host = document.querySelector('.terminal-pane[data-status="connecting"] .terminal-host');
        if (!host) return;
        const decoder = new TextDecoder();
        this.addEventListener('message', (event) => {
          if (event.data instanceof ArrayBuffer)
            window.terminalOutput.set(
              host,
              (window.terminalOutput.get(host) || '') + decoder.decode(event.data, { stream: true }),
            );
        });
      }
    };
  });
}

export async function openSettings(page, section = '外观') {
  if (await page.locator('#show-settings').isVisible()) await page.locator('#show-settings').click();
  else await page.keyboard.press('Control+,');
  await page.getByRole('tab', { name: section, exact: true }).click();
}

export async function expandProcesses(page) {
  const folded = page.locator('[aria-label="展开执行过程"]');
  for (let index = 0, count = await folded.count(); index < count; index++) await folded.first().click();
}

export async function selectField(page, label, value) {
  await page.locator(`button[aria-label=${JSON.stringify(label)}]`).click();
  await page
    .getByRole('listbox')
    .locator(`[role="option"][data-key=${JSON.stringify(`option:${value}`)}]`)
    .click();
}

export async function setTheme(page, value) {
  await openSettings(page);
  await selectField(page, '配色', value);
  await page.locator('#close-settings').click();
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
}
