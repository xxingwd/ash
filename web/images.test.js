import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { waitForApp, rpcCall, clickNewSession, selectField, waitForRecoveryValue } from './test-helpers.js';
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (e) => errors.push(e.message));
const data = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aL1sAAAAASUVORK5CYII=';
const previewCount = (count) =>
  page.waitForFunction((count) => document.querySelectorAll('.composer-image').length === count, count);
async function itemDetail(sessionId, itemId) {
  const socket = new WebSocket(base.replace(/^http/, 'ws') + '/rpc');
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  let serial = 0;
  const listeners = new Set();
  socket.onmessage = (event) => {
    const packet = JSON.parse(event.data);
    for (const listener of listeners) listener(packet);
  };
  const receive = (matches) =>
    new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        listeners.delete(listener);
        reject(new Error('RPC notification timed out'));
      }, 10000);
      const listener = (packet) => {
        if (!matches(packet)) return;
        clearTimeout(timer);
        listeners.delete(listener);
        if (packet.error) reject(new Error(packet.error.message));
        else resolve(packet);
      };
      listeners.add(listener);
    });
  const call = async (method, params) => {
    const id = ++serial;
    const result = receive((packet) => packet.id === id);
    socket.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
    return (await result).result;
  };
  try {
    await call('initialize', { protocol_version: 19 });
    const snapshot = receive((packet) => packet.method === 'snapshot');
    const { subscription_id } = await call('subscription/subscribe', {
      scope: { kind: 'session', session_id: sessionId },
    });
    await snapshot;
    const request_id = crypto.randomUUID();
    const result = receive((packet) => packet.method === 'page' && packet.params.request_id === request_id);
    await call('session/itemDetail', { subscription_id, request_id, session_id: sessionId, item_id: itemId });
    const { page } = (await result).params;
    assert.equal(page.kind, 'item_detail');
    return page.detail;
  } finally {
    socket.close();
  }
}
async function assertImages(sessionId, item) {
  const detail = await itemDetail(sessionId, item.id);
  assert.equal(detail.id, item.id);
  assert.equal(detail.body.kind, 'message');
  assert.equal(detail.body.source.kind, 'user');
  assert.equal(detail.body.content.length, 2);
  for (const [index, image] of detail.body.content.entries()) {
    assert.equal(image.kind, 'image');
    assert.equal(image.content_index, index);
    assert.equal(image.media_type, 'image/png');
    const query = new URLSearchParams({
      session_id: sessionId,
      item_id: item.id,
      content_index: String(index),
    });
    const response = await fetch(`${base}/api/session/attachment?${query}`);
    assert.equal(response.status, 200);
    assert.equal(Buffer.from(await response.arrayBuffer()).toString('base64'), data);
  }
}
const userInput = (snapshot) =>
  snapshot.items.find((item) => item.body.kind === 'message' && item.body.source.kind === 'user');
try {
  await page.goto(base);
  await waitForApp(page);
  await clickNewSession(page);
  const project = page.url().split('/').at(-1);
  const upload = { name: 'pixel.png', mimeType: 'image/png', buffer: Buffer.from(data, 'base64') };
  const chooserPromise = page.waitForEvent('filechooser');
  await page.getByRole('button', { name: '添加文件', exact: true }).click();
  const chooser = await chooserPromise;
  assert.equal(chooser.isMultiple(), true);
  await chooser.setFiles([upload, upload]);
  await previewCount(2);
  await page.locator('#composer input[type="file"]').setInputFiles(upload);
  await previewCount(3);
  await page.getByRole('button', { name: '移除图片', exact: true }).last().click();
  await page.getByRole('button', { name: '移除图片', exact: true }).last().click();
  await previewCount(1);
  await waitForRecoveryValue(page, `ash.input.${project}/`, (value) => value?.attachments.length === 1);
  await page.reload();
  await waitForApp(page);
  await previewCount(1);
  for (const type of ['paste', 'drop']) {
    await page.locator('#message-input').evaluate(
      (node, { data, type }) => {
        const transfer = new DataTransfer();
        transfer.items.add(
          new File([Uint8Array.from(atob(data), (c) => c.charCodeAt(0))], 'pixel.png', { type: 'image/png' }),
        );
        node.dispatchEvent(
          type === 'paste'
            ? new ClipboardEvent(type, { bubbles: true, cancelable: true, clipboardData: transfer })
            : new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: transfer }),
        );
      },
      { data, type },
    );
    await previewCount(type === 'paste' ? 2 : 3);
  }
  await page.getByRole('button', { name: '移除图片', exact: true }).last().click();
  await previewCount(2);
  await page.getByRole('button', { name: '发送消息', exact: true }).click();
  await page.locator('.assistant-message .markdown p').filter({ hasText: 'Fixture reply:' }).waitFor();
  await page.waitForFunction(() => document.querySelector('#composer')?.dataset.phase === 'idle');
  const session = new URL(page.url()).pathname.split('/').at(-1);
  const original = await rpcCall(base, 'session/read', { session_id: session });
  const user = userInput(original);
  assert.ok(user);
  await assertImages(session, user);
  assert.equal(await page.locator('.user-step img').count(), 2);
  const edit = page.getByRole('button', { name: '撤回输入', exact: true });
  await page.locator('.user-step').hover();
  await edit.click();
  await previewCount(2);
  assert.equal(await page.locator('#message-input').inputValue(), '');
  const fork = await rpcCall(base, 'session/read', { session_id: session });
  assert.notEqual(
    fork.sessions.find((s) => s.id === session).selected_branch_id,
    original.sessions.find((s) => s.id === session).selected_branch_id,
  );
  assert.equal(fork.items.length, 0, 'Editing restores the image draft without submitting');
  await page.reload();
  await waitForApp(page);
  await previewCount(2);
  await page.getByRole('button', { name: '发送消息', exact: true }).click();
  await page.locator('.assistant-message .markdown p').filter({ hasText: 'Fixture reply:' }).waitFor();
  const regenerate = page.getByRole('button', { name: '重新生成', exact: true });
  await regenerate.focus();
  await page.keyboard.press('Enter');
  await page.waitForFunction(() => document.querySelector('#composer')?.dataset.phase === 'idle');
  const branchSelect = page.locator('button[aria-label="会话分支"]');
  await branchSelect.click();
  assert.equal(await page.getByRole('option').count(), 3);
  await page.keyboard.press('Escape');
  await page.getByRole('listbox').waitFor({ state: 'hidden' });
  const regenerated = await rpcCall(base, 'session/read', { session_id: session });
  await assertImages(session, userInput(regenerated));
  await selectField(page, '会话分支', original.sessions.find((s) => s.id === session).selected_branch_id);
  await page.locator(`[data-item="${user.id}"]`).waitFor();
  assert.deepEqual((await rpcCall(base, 'session/read', { session_id: session })).items, original.items);
  await assertImages(session, userInput(await rpcCall(base, 'session/read', { session_id: session })));
  const copyId = crypto.randomUUID();
  await rpcCall(base, 'session/copy', { source_session_id: session, session_id: copyId });
  const copied = await rpcCall(base, 'session/read', { session_id: copyId });
  const copiedUser = userInput(copied);
  assert.ok(copiedUser, 'The copied session retains the user input');
  await assertImages(copyId, copiedUser);
  assert.deepEqual(errors, []);
  console.log(
    'Images: upload, paste, drop, image-only send, draft persistence, edit, regeneration, copy and original branch preservation pass',
  );
} finally {
  await browser.close();
}
