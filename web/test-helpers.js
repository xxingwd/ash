import assert from 'node:assert/strict';

import { rpcCall } from './test-fixtures/rpc.js';

export { mockTurnRpc, rpcCall } from './test-fixtures/rpc.js';

export async function readSessionHistory(base, session_id, branch_id) {
  if (!branch_id) {
    const target = await rpcCall(base, 'session/read', { session_id });
    assert.ok(target, `Missing session ${session_id}`);
    branch_id = target.selected_branch_id;
  }
  return rpcCall(base, 'session/history', { session_id, branch_id, position: { kind: 'latest' } });
}

export { makeTurnSession, turnFixture, zeroUsage } from './test-fixtures/turn.js';
export {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTextConversation,
  mockTurnConversation,
  toolItem,
} from './test-fixtures/conversation.js';

// Use the browser's actual storage boundary, independent of development/production module URLs.
async function recoveryRecord(page, key, value, write = false) {
  return page.evaluate(
    async ({ key, value, write }) => {
      const database = await new Promise((resolve, reject) => {
        const request = indexedDB.open('ash-recovery', 1);
        request.onupgradeneeded = () => request.result.createObjectStore('recovery');
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      try {
        return await new Promise((resolve, reject) => {
          const transaction = database.transaction('recovery', write ? 'readwrite' : 'readonly');
          const store = transaction.objectStore('recovery');
          const request = write
            ? store.put({ revision: crypto.randomUUID(), value }, key)
            : Array.isArray(key)
              ? key.map((target) => store.get(target))
              : store.get(key);
          transaction.oncomplete = () =>
            resolve(
              write ? value : Array.isArray(request) ? request.map((item) => item.result) : request.result,
            );
          transaction.onabort = () => reject(transaction.error ?? new Error('Recovery transaction aborted'));
          transaction.onerror = () => reject(transaction.error);
        });
      } finally {
        database.close();
      }
    },
    { key, value, write },
  );
}

export async function readRecoveryRecord(page, key) {
  return recoveryRecord(page, key);
}

export async function readRecoveryRecords(page, keys) {
  return recoveryRecord(page, keys);
}

export async function readRecoveryValue(page, key) {
  return (await readRecoveryRecord(page, key))?.value ?? null;
}

export async function seedRecovery(page, key, value) {
  await recoveryRecord(page, key, value, true);
}

// Seed the current store before the application has a chance to restore it.
export async function seedRecoveryAt(page, base, entries) {
  const url = new URL('/__recovery-seed', base).href;
  const blank = (route) => route.fulfill({ contentType: 'text/html', body: '<!doctype html>' });
  await page.route(url, blank);
  try {
    await page.goto(url);
    for (const [key, value] of entries) await seedRecovery(page, key, value);
  } finally {
    await page.unroute(url, blank);
  }
}

export async function waitForRecoveryValue(page, key, matches, timeout = 10000) {
  const deadline = Date.now() + timeout;
  let value;
  do {
    value = await readRecoveryValue(page, key);
    if (matches(value)) return value;
    await new Promise((resolve) => setTimeout(resolve, 20));
  } while (Date.now() < deadline);
  assert.fail(`Recovery value did not match for ${key}: ${JSON.stringify(value)}`);
}

// Abort the real write transaction: a successful put request alone is not durable.
export async function failRecoveryWrites(page, key) {
  await page.evaluate((key) => {
    // The original is always invoked with the store receiver, then restored to its prototype.
    // eslint-disable-next-line @typescript-eslint/unbound-method
    const original = { put: IDBObjectStore.prototype.put };
    IDBObjectStore.prototype.put = function (value, target) {
      const request = original.put.call(this, value, target);
      if (this.name === 'recovery' && target === key)
        request.addEventListener('success', () => this.transaction.abort());
      return request;
    };
    window.restoreInputStorage = () => {
      IDBObjectStore.prototype.put = original.put;
    };
  }, key);
}

export async function waitForApp(page) {
  await page.waitForFunction(
    () => document.querySelector('.app-shell')?.getAttribute('aria-busy') === 'false',
  );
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

export async function setChecked(checkbox, checked) {
  if ((await checkbox.isChecked()) !== checked) await checkbox.locator('..').locator('label').click();
}

export async function setTheme(page, value) {
  await openSettings(page);
  await selectField(page, '配色', value);
  await page.locator('#close-settings').click();
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
}

export function botRestView(bot) {
  const { model, profile, revision, ...session } = bot.session;
  return { ...bot, session: { ...session, config: { model, profile }, revision: Number(revision) } };
}
