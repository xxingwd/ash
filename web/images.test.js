import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { waitForApp, rpcCall, clickNewSession, selectField } from './test-helpers.js';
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
try {
  await page.goto(base);
  await waitForApp(page);
  await clickNewSession(page);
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
  const session = await page.locator('.session-row.selected').getAttribute('data-session');
  const original = await rpcCall(base, 'session/read', { session_id: session });
  const user = original.messages.find((m) => m.role === 'user');
  assert.equal(user.parts.length, 2);
  assert.ok(user.parts.every((p) => p.body.kind === 'image' && p.body.data === data));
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
  assert.equal(fork.messages.length, 0, 'Editing restores the image draft without submitting');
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
  assert.ok(
    regenerated.messages
      .find((m) => m.role === 'user')
      .parts.every((p) => p.body.kind === 'image' && p.body.data === data),
  );
  await selectField(page, '会话分支', original.sessions.find((s) => s.id === session).selected_branch_id);
  await page.locator(`#message-${user.id}`).waitFor();
  assert.deepEqual(
    (await rpcCall(base, 'session/read', { session_id: session })).messages,
    original.messages,
  );
  assert.deepEqual(errors, []);
  console.log(
    'Images: upload, paste, drop, image-only send, draft persistence, edit, regeneration and original branch preservation pass',
  );
} finally {
  await browser.close();
}
