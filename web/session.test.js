import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import {
  waitForApp,
  rpcCall,
  openSettings,
  clickNewSession,
  readRecoveryValue,
  waitForRecoveryValue,
} from './test-helpers.js';
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const project = process.env.ASH_WEB_TEST_PROJECT_ID;
assert.ok(project, 'Use an isolated browser fixture project');
const fixture = await rpcCall(base, 'project/read', { project_id: project });
assert.ok(fixture.directory.startsWith('/tmp/ash-browser-'), 'Use an isolated browser fixture project');
const session = crypto.randomUUID();
await rpcCall(base, 'session/create', { project_id: project, session_id: session });
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const errors = [];
context.on('page', (page) =>
  page.on('pageerror', (error) => {
    errors.push(error.message);
    if (errors.length === 1) console.error(error.stack);
  }),
);
const page = await context.newPage();
let blocked, identity;
const commit = Promise.withResolvers();
await page.routeWebSocket('**/rpc', (route) => {
  const server = route.connectToServer();
  route.onMessage(async (raw) => {
    const request = JSON.parse(String(raw));
    if (request.method === 'session/send' && request.params.input.content[0].text === 'lost response') {
      blocked = request.id;
      try {
        identity = await readRecoveryValue(page, `ash.uncertain.${session}`);
        assert.equal(identity.id, request.params.input_item_id, 'Identity is durable before sending');
        assert.equal(identity.text, 'lost response');
      } catch (error) {
        commit.reject(error);
        return;
      }
    }
    server.send(raw);
  });
  server.onMessage((raw) => {
    const response = JSON.parse(String(raw));
    if (blocked) {
      if (response.id === blocked) {
        if (response.error) commit.reject(new Error(response.error.message));
        else commit.resolve(response.result);
      }
      return;
    }
    route.send(raw);
  });
});
try {
  await page.goto(`${base}/sessions/${session}`);
  await waitForApp(page);
  await page.locator('#message-input').fill('lost response');
  const committed = Promise.race([
    commit.promise,
    new Promise((_, reject) => {
      const timeout = setTimeout(
        () => reject(new Error('Missing real session/send acknowledgement')),
        30_000,
      );
      timeout.unref();
      void commit.promise.then(
        () => clearTimeout(timeout),
        () => clearTimeout(timeout),
      );
    }),
  ]);
  const [result] = await Promise.all([committed, page.locator('#message-input').press('Enter')]);
  assert.equal(result, null);
  await page.close();
  const scopes = [];
  let deleteGate,
    deleteStarted,
    rejectDelete = false;
  const deletions = [];
  const confirmation = (current) => current.getByRole('alertdialog', { name: '永久删除会话', exact: true });
  const current = await context.newPage();
  await current.routeWebSocket('**/rpc', (route) => {
    const server = route.connectToServer();
    route.onMessage(async (raw) => {
      const request = JSON.parse(String(raw));
      if (request.method === 'subscription/subscribe') scopes.push(request.params.scope);
      if (request.method === 'session/delete') {
        deletions.push(request.params.session_id);
        if (rejectDelete) {
          rejectDelete = false;
          route.send(
            JSON.stringify({
              jsonrpc: '2.0',
              id: request.id,
              error: { code: -32000, message: 'fixture deletion denied' },
            }),
          );
          return;
        }
        if (deleteGate) {
          deleteStarted?.();
          await deleteGate;
        }
      }
      if (request.method === 'session/copy' || request.method === 'session/fork') {
        const saved = await readRecoveryValue(current, `ash.copy.${request.params.source_session_id}`);
        assert.equal(
          saved.session_id,
          request.params.session_id,
          'Copy identity is saved before network submission',
        );
      }
      server.send(raw);
    });
  });
  await current.goto(`${base}/sessions/${session}`);
  await waitForApp(current);
  await current.getByText('Fixture reply: lost response 😀', { exact: true }).waitFor();
  await waitForRecoveryValue(current, `ash.uncertain.${identity.session}`, (value) => value === null);
  assert.equal(await readRecoveryValue(current, `ash.uncertain.${identity.session}`), null);
  const original = await rpcCall(base, 'session/read', { session_id: identity.session });
  assert.equal(
    original.items.filter((item) => item.body.kind === 'message' && item.body.source.kind === 'user').length,
    1,
  );
  assert.equal(
    original.items.find((item) => item.body.kind === 'message' && item.body.source.kind === 'user').id,
    identity.id,
  );
  await rpcCall(base, 'session/send', {
    mode: 'followup',
    branch_id: identity.branch,
    input_item_id: identity.id,
    input: { content: [{ kind: 'text', text: identity.text }] },
  });
  assert.equal(
    (await rpcCall(base, 'session/read', { session_id: identity.session })).items.length,
    original.items.length,
  );
  await current.locator('.session-row.selected').first().click({ button: 'right' });
  assert.deepEqual(
    (await current.getByRole('menuitem').allTextContents()).map((text) => text.trim()),
    ['重命名', '复制会话', '归档会话', '删除会话'],
  );
  await current.getByRole('menuitem', { name: '重命名', exact: true }).click();
  const rename = current.getByRole('dialog', { name: '重命名会话', exact: true });
  const name = rename.getByRole('textbox', { name: '会话名称', exact: true });
  await name.waitFor();
  assert.equal(await name.inputValue(), 'lost response');
  assert.ok(
    await name.evaluate(
      (node) =>
        node === document.activeElement &&
        node.selectionStart === 0 &&
        node.selectionEnd === node.value.length,
    ),
  );
  await name.fill('cancelled');
  await rename.getByRole('button', { name: '取消', exact: true }).click();
  await rename.waitFor({ state: 'hidden' });
  assert.equal(
    (await rpcCall(base, 'session/read', { session_id: identity.session })).sessions.find(
      (s) => s.id === identity.session,
    ).title,
    'lost response',
  );
  await current.locator('.session-row.selected').first().focus();
  await current.keyboard.press('Shift+F10');
  await current.getByRole('menuitem', { name: '重命名', exact: true }).click();
  await name.waitFor();
  await name.fill('   ');
  await rename.getByRole('button', { name: '保存', exact: true }).click();
  await rename.getByText('请输入会话名称。', { exact: true }).waitFor();
  await name.fill('重命名会话');
  await name.dispatchEvent('keydown', { key: 'Enter', code: 'Enter', isComposing: true, bubbles: true });
  assert.ok(await rename.isVisible(), 'IME confirmation does not submit');
  const renamePeer = await context.newPage();
  await renamePeer.goto(base);
  await waitForApp(renamePeer);
  const renameArtifacts = new URL('../tmp/ui-review/', import.meta.url);
  await mkdir(renameArtifacts, { recursive: true });
  for (const width of [1440, 375]) {
    await current.setViewportSize({ width, height: width === 1440 ? 960 : 812 });
    for (const theme of ['light', 'dark']) {
      await current.evaluate(
        (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
        theme,
      );
      const bounds = await rename.boundingBox();
      assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= width && bounds.width <= 360);
      await current.screenshot({ path: new URL(`rename-${width}-${theme}.png`, renameArtifacts).pathname });
    }
  }
  await current.setViewportSize({ width: 1440, height: 960 });
  await name.press('Enter');
  await rename.waitFor({ state: 'hidden' });
  await renamePeer
    .locator(`.session-row[data-session="${identity.session}"]`)
    .first()
    .getByText('重命名会话', { exact: true })
    .waitFor();
  await renamePeer.close();
  await current.reload();
  await waitForApp(current);
  await current.locator('.session-row.selected').first().getByText('重命名会话', { exact: true }).waitFor();
  await current.locator('.session-row.selected').first().click({ button: 'right' });
  await current.getByRole('menuitem', { name: '重命名', exact: true }).click();
  await name.waitFor();
  assert.equal(await name.inputValue(), '重命名会话');
  await current.keyboard.press('Escape');
  await rename.waitFor({ state: 'hidden' });
  await current.waitForFunction(() => document.activeElement?.classList.contains('session-row'));
  await current.locator('.session-row.selected').first().click({ button: 'right' });
  await current.locator('[data-menu-action="copy-session"]').click();
  await current.waitForFunction(
    (source) => document.querySelector('.session-row.selected')?.dataset.session !== source,
    identity.session,
  );
  const copy = await current.locator('.session-row.selected').first().getAttribute('data-session');
  const snapshot = await rpcCall(base, 'session/read', { session_id: copy });
  assert.equal(snapshot.items.length, original.items.length);
  assert.ok(snapshot.items.every((e) => !original.items.some((o) => o.id === e.id)));
  assert.equal(snapshot.sessions.find((s) => s.id === copy).origin.session_id, identity.session);
  await current.locator('.session-row.selected').first().click({ button: 'right' });
  await current.locator('[data-menu-action="archive"]').click();
  await current.locator(`.session-row[data-session="${copy}"]`).first().waitFor({ state: 'detached' });
  assert.equal(await current.getByLabel('会话视图', { exact: true }).count(), 0);
  await openSettings(current, '归档会话');
  const archived = current.locator(`.archived-session[data-session="${copy}"]`);
  await archived.waitFor();
  const artifacts = new URL('../tmp/ui-review/', import.meta.url);
  await mkdir(artifacts, { recursive: true });
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
    { width: 320, height: 568 },
    { width: 812, height: 375 },
  ]) {
    await current.setViewportSize(viewport);
    await current.emulateMedia({ reducedMotion: 'reduce' });
    await current.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    for (const theme of ['light', 'dark']) {
      await current.evaluate(
        (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
        theme,
      );
      const fits = await current
        .locator('.settings-panels')
        .evaluate((node) => node.scrollWidth <= node.clientWidth);
      assert.ok(fits, `Archived conversations fit the settings panel at ${viewport.width}px ${theme}`);
      for (const name of ['取消归档', '永久删除']) {
        const button = archived.getByRole('button', { name, exact: true });
        await button.focus();
        assert.ok(await button.evaluate((node) => document.activeElement === node));
        if (viewport.width <= 1050) {
          const box = await button.boundingBox();
          assert.ok(box.width >= 44 && box.height >= 44, 'Touch targets remain usable');
        }
      }
      await current.screenshot({
        path: new URL(`archived-${viewport.width}-${theme}.png`, artifacts).pathname,
      });
    }
  }
  await current.setViewportSize({ width: 1440, height: 960 });
  await archived.getByRole('button', { name: '取消归档', exact: true }).click();
  await archived.waitFor({ state: 'detached' });
  await current.locator('#close-settings').click();
  await current.locator(`.session-row[data-session="${copy}"]`).first().waitFor();
  await current.locator('#message-input').fill('fail');
  await current.locator('#message-input').press('Enter');
  const failedInput = current.locator('.conversation-step[data-step="input"]').filter({ hasText: 'fail' });
  const retry = failedInput.getByRole('button', { name: '撤回输入', exact: true });
  await retry.waitFor({ state: 'attached' });
  await rpcCall(base, 'session/read', { session_id: copy });
  await failedInput.hover();
  await retry.click();
  await current.waitForFunction(() => document.querySelector('#message-input').value === 'fail');
  assert.equal(await current.locator('#message-input').inputValue(), 'fail');
  assert.equal(
    (await rpcCall(base, 'session/read', { session_id: copy })).turns.filter(
      (turn) => turn.state.kind === 'pending',
    ).length,
    0,
    'Withdrawing the failed input forks and fills a draft without submitting',
  );
  await current.getByRole('button', { name: '固定 root 面板', exact: true }).click();
  await clickNewSession(current);
  await current.locator('#message-input').fill('other agent view');
  await current.locator('#message-input').press('Enter');
  await current.getByText('Fixture reply: other agent view 😀', { exact: true }).waitFor();
  const other = await current.locator('.session-row.selected').first().getAttribute('data-session');
  assert.notEqual(other, copy);
  // Return to the workspace with the bound panel for the reconnect check.
  await current.locator(`.session-row[data-session="${copy}"]`).first().click();
  await current.getByRole('tab', { name: 'root', exact: true }).waitFor();
  const before = scopes.length;
  await current.keyboard.press('Control+k');
  await current.getByRole('option').filter({ hasText: '刷新状态' }).click();
  await current.waitForFunction(
    () => document.querySelector('#message-input') && !document.querySelector('#message-input').disabled,
  );
  // The active conversation and its duplicate panel share a single subscription.
  for (let i = 0; i < 100 && scopes.slice(before).filter((s) => s.kind === 'session').length < 1; i++)
    await new Promise((resolve) => setTimeout(resolve, 20));
  const restored = scopes
    .slice(before)
    .filter((s) => s.kind === 'session')
    .map((s) => s.session_id);
  assert.deepEqual(
    restored,
    [copy],
    'The active conversation and pinned panel share one restored observation',
  );
  assert.ok(!restored.includes(other), 'Unmounted session observations are not restored');
  await current.locator(`.session-row[data-session="${other}"]`).first().click();
  await current.getByText('Fixture reply: other agent view 😀', { exact: true }).waitFor();
  // Deleting another conversation preserves the current rows, content, controls and reading position.
  const disposable = crypto.randomUUID();
  await rpcCall(base, 'session/copy', { source_session_id: identity.session, session_id: disposable });
  const disposableRow = current.locator(`.session-row[data-session="${disposable}"]`).first();
  await disposableRow.waitFor();
  const subscriptionsBeforeDelete = scopes.length;
  await current.evaluate(() => {
    const transcript = document.getElementById('conversation');
    const rows = [...document.querySelectorAll('.session-row')];
    const content = [
      ...transcript.querySelectorAll('.conversation-entry,.conversation-step,.markdown,.step-action'),
    ];
    const removed = [];
    const observer = new MutationObserver((records) => {
      for (const record of records)
        for (const node of record.removedNodes)
          if ([...rows, ...content].some((original) => node === original || node.contains(original)))
            removed.push(node);
    });
    observer.observe(document.querySelector('.app-shell'), { subtree: true, childList: true });
    window.deletionView = { rows, content, removed, observer, scrollTop: transcript.scrollTop };
  });
  let releaseDelete;
  const deletionStarted = new Promise((resolve) => {
    deleteStarted = resolve;
  });
  deleteGate = new Promise((resolve) => {
    releaseDelete = resolve;
  });
  await disposableRow.click({ button: 'right' });
  await current.locator('[data-menu-action="delete"]').click();
  const deleteDialog = confirmation(current);
  await deleteDialog.waitFor();
  assert.ok(
    await deleteDialog
      .getByRole('button', { name: '取消', exact: true })
      .evaluate((node) => node === document.activeElement),
    'Destructive confirmation defaults to Cancel',
  );
  assert.ok((await deleteDialog.innerText()).includes('无法恢复'));
  await deleteDialog.getByRole('button', { name: '永久删除', exact: true }).click();
  await deletionStarted;
  assert.ok(await deleteDialog.getByRole('button', { name: '正在删除…', exact: true }).isDisabled());
  await current.keyboard.press('Escape');
  assert.ok(await deleteDialog.isVisible(), 'A pending deletion cannot be dismissed or repeated');
  assert.equal(deletions.length, 1);
  assert.ok(
    await current.evaluate(() => window.deletionView.content.every((node) => node.isConnected)),
    'Busy state keeps existing controls mounted',
  );
  releaseDelete();
  deleteGate = null;
  await disposableRow.waitFor({ state: 'detached' });
  await current.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.ok(
    await current.evaluate((deleted) => {
      const { rows, content, removed, observer, scrollTop } = window.deletionView;
      observer.disconnect();
      return (
        content.every((node) => node.isConnected) &&
        rows.filter((node) => node.dataset.session !== deleted).every((node) => node.isConnected) &&
        removed.every((node) => node.querySelector?.(`[data-session="${deleted}"]`)) &&
        document.getElementById('conversation').scrollTop === scrollTop
      );
    }, disposable),
    'Deletion only removes its own row and preserves the transcript',
  );
  assert.equal(scopes.length, subscriptionsBeforeDelete, 'Deletion does not reconnect or reload snapshots');
  // A shared deletion closes an obsolete confirmation, including while our request is pending.
  for (const pending of [false, true]) {
    const remoteDeleted = crypto.randomUUID();
    await rpcCall(base, 'session/copy', { source_session_id: identity.session, session_id: remoteDeleted });
    const remoteRow = current.locator(`.session-row[data-session="${remoteDeleted}"]`).first();
    await remoteRow.waitFor();
    await remoteRow.click({ button: 'right' });
    await current.locator('[data-menu-action="delete"]').click();
    await confirmation(current).waitFor();
    const writesBefore = deletions.length;
    let release;
    if (pending) {
      const started = new Promise((resolve) => {
        deleteStarted = resolve;
      });
      deleteGate = new Promise((resolve) => {
        release = resolve;
      });
      await confirmation(current).getByRole('button', { name: '永久删除', exact: true }).click();
      await started;
    }
    const snapshot = await rpcCall(base, 'session/read', { session_id: remoteDeleted });
    const revision = snapshot.sessions.find((session) => session.id === remoteDeleted).revision;
    await rpcCall(base, 'session/delete', { session_id: remoteDeleted, expected_revision: revision });
    await remoteRow.waitFor({ state: 'detached' });
    await confirmation(current).waitFor({ state: 'hidden' });
    await current.waitForFunction(() => document.activeElement === document.getElementById('message-input'));
    assert.equal(deletions.length, writesBefore + (pending ? 1 : 0), 'Remote deletion never retries a write');
    release?.();
    deleteGate = null;
  }
  // Discard deletes immediately after confirmation; it never enters a restorable list.
  const peer = await context.newPage();
  await peer.goto(base);
  await waitForApp(peer);
  const writesBeforeCancel = deletions.length;
  await current.locator('.session-row.selected').first().click({ button: 'right' });
  await current.locator('[data-menu-action="delete"]').click();
  // Dismissing the confirmation preserves the current conversation without a write.
  await confirmation(current).waitFor();
  await current.keyboard.press('Escape');
  await confirmation(current).waitFor({ state: 'hidden' });
  await current.locator(`.session-row[data-session="${other}"]`).first().waitFor();
  assert.equal(deletions.length, writesBeforeCancel);
  await current.waitForFunction(
    () => document.activeElement === document.querySelector('.session-row.selected'),
  );
  assert.ok(
    await current
      .locator('.session-row.selected')
      .first()
      .evaluate((node) => node === document.activeElement),
    'Cancel restores the invoking row',
  );
  // A rejected deletion stays open and leaves the session available for retry.
  rejectDelete = true;
  await current.locator('.session-row.selected').first().click({ button: 'right' });
  await current.locator('[data-menu-action="delete"]').click();
  await confirmation(current).getByRole('button', { name: '永久删除', exact: true }).click();
  await confirmation(current)
    .getByRole('alert')
    .getByText('fixture deletion denied', { exact: true })
    .waitFor();
  assert.ok(await current.locator(`.session-row[data-session="${other}"]`).first().isVisible());
  await confirmation(current).getByRole('button', { name: '取消', exact: true }).click();
  await confirmation(current).waitFor({ state: 'hidden' });
  await peer.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: true });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await current.evaluate((id) => {
    const states = [];
    const observer = new MutationObserver(() =>
      states.push({
        row: !!document.querySelector(`.session-row[data-session="${id}"]`),
        content: !!document.querySelector('#conversation .conversation-entry'),
        header: document.querySelector('.app-shell').classList.contains('has-conversation'),
      }),
    );
    observer.observe(document.querySelector('.app-shell'), {
      subtree: true,
      childList: true,
      attributes: true,
    });
    window.currentDeletion = { states, observer };
  }, other);
  await current.locator('.session-row.selected').first().click({ button: 'right' });
  await current.locator('[data-menu-action="delete"]').click();
  await confirmation(current).getByRole('button', { name: '永久删除', exact: true }).click();
  await current.locator(`.session-row[data-session="${other}"]`).first().waitFor({ state: 'detached' });
  await current.getByRole('heading', { name: '会话不存在', exact: true }).waitFor();
  assert.ok(
    await current.evaluate(() => {
      const { states, observer } = window.currentDeletion;
      observer.disconnect();
      return (
        states.length > 0 &&
        states.every((state) => state.row === state.content && state.row === state.header)
      );
    }),
    'Deleting the selected conversation updates its row, header and content together',
  );
  await peer.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: false });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await peer.locator(`.session-row[data-session="${other}"]`).first().waitFor({ state: 'detached' });
  await peer.waitForFunction(() => document.getElementById('notice').classList.contains('hidden'));
  await assert.rejects(rpcCall(base, 'session/read', { session_id: other }), /not found/);
  // Permanent deletion from Settings also removes history, including a currently bound Agent panel.
  const selected = await rpcCall(base, 'session/read', { session_id: copy });
  const view = selected.sessions.find((s) => s.id === copy);
  await rpcCall(base, 'session/setArchived', {
    session_id: copy,
    archived: true,
    expected_revision: view.revision,
  });
  await openSettings(current, '归档会话');
  const deleting = current.locator(`.archived-session[data-session="${copy}"]`);
  await deleting.waitFor();
  await deleting.getByRole('button', { name: '永久删除', exact: true }).click();
  await confirmation(current).waitFor();
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
    { width: 320, height: 568 },
    { width: 812, height: 375 },
  ]) {
    await current.setViewportSize(viewport);
    for (const theme of ['light', 'dark']) {
      await current.evaluate(
        (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
        theme,
      );
      const dialog = confirmation(current);
      const bounds = await dialog.boundingBox();
      assert.ok(
        bounds.x >= 0 &&
          bounds.x + bounds.width <= viewport.width &&
          bounds.y >= 0 &&
          bounds.y + bounds.height <= viewport.height,
        'Delete confirmation fits the viewport',
      );
      assert.ok(
        await dialog.evaluate((node) => node.scrollWidth <= node.clientWidth),
        'Delete confirmation has no horizontal overflow',
      );
      await dialog.getByRole('button', { name: '取消', exact: true }).focus();
      await current.keyboard.press('Shift+Tab');
      await current.waitForFunction(() => document.activeElement?.closest('#delete-session-dialog'));
      assert.ok(
        await dialog
          .getByRole('button', { name: '永久删除', exact: true })
          .evaluate((node) => node === document.activeElement),
        'Tab wraps within the destructive confirmation',
      );
      if (viewport.width <= 700) {
        for (const button of await dialog.getByRole('button').all()) {
          const box = await button.boundingBox();
          assert.ok(box.width >= 44 && box.height >= 44, 'Confirmation touch targets remain usable');
        }
      }
      await current.screenshot({
        path: new URL(`delete-${viewport.width}-${theme}.png`, artifacts).pathname,
      });
    }
  }
  await current.setViewportSize({ width: 1440, height: 960 });
  await current.keyboard.press('Escape');
  await confirmation(current).waitFor({ state: 'hidden' });
  await current.getByRole('dialog', { name: '全局设置', exact: true }).waitFor();
  assert.ok(
    await current.getByRole('dialog', { name: '全局设置', exact: true }).isVisible(),
    'Escape only closes the nested confirmation',
  );
  await current.waitForFunction(
    (id) =>
      document.activeElement ===
      document.querySelector(`.archived-session[data-session="${id}"] button[aria-label="永久删除"]`),
    copy,
  );
  assert.ok(
    await deleting
      .getByRole('button', { name: '永久删除', exact: true })
      .evaluate((node) => node === document.activeElement),
    'Nested cancel restores the invoking button',
  );
  await deleting.getByRole('button', { name: '永久删除', exact: true }).click();
  await confirmation(current).getByRole('button', { name: '永久删除', exact: true }).click();
  await deleting.waitFor({ state: 'detached' });
  await confirmation(current).waitFor({ state: 'hidden' });
  await current.waitForFunction(() => document.activeElement === document.getElementById('close-settings'));
  assert.ok(
    await current.locator('#close-settings').evaluate((node) => node === document.activeElement),
    'Deleted invoking button falls back to Settings close',
  );
  await assert.rejects(rpcCall(base, 'session/read', { session_id: copy }), /not found/);
  await current.reload();
  await waitForApp(current);
  await openSettings(current, '归档会话');
  assert.equal(await current.locator(`.archived-session[data-session="${copy}"]`).count(), 0);
  await current.locator('#close-settings').click();
  const mobileDisposable = crypto.randomUUID();
  await rpcCall(base, 'session/copy', { source_session_id: identity.session, session_id: mobileDisposable });
  await current.setViewportSize({ width: 375, height: 812 });
  await current.locator('#toggle-projects').click();
  const mobileDrawer = current.getByRole('dialog', { name: '项目与会话导航', exact: true });
  const mobileRow = mobileDrawer.locator(`.session-row[data-session="${mobileDisposable}"]`).first();
  await mobileRow.waitFor();
  await mobileRow.click({ button: 'right' });
  await current.locator('[data-menu-action="delete"]').click();
  await confirmation(current).waitFor();
  await current.keyboard.press('Escape');
  await confirmation(current).waitFor({ state: 'hidden' });
  await current.waitForFunction(
    (id) => document.activeElement === document.querySelector(`.session-row[data-session="${id}"]`),
    mobileDisposable,
  );
  await mobileDrawer.waitFor();
  assert.ok(await mobileDrawer.isVisible(), 'Cancelling deletion keeps the mobile drawer open');
  await mobileRow.click({ button: 'right' });
  await current.locator('[data-menu-action="delete"]').click();
  await confirmation(current).getByRole('button', { name: '永久删除', exact: true }).click();
  await mobileRow.waitFor({ state: 'detached' });
  await confirmation(current).waitFor({ state: 'hidden' });
  await current.waitForFunction(
    () => document.activeElement === document.querySelector('.drawer-panel [data-close-drawer]'),
  );
  await mobileDrawer.waitFor();
  assert.ok(await mobileDrawer.isVisible(), 'Deletion leaves mobile navigation usable');
  await peer.close();
  assert.deepEqual(errors, []);
  console.log(
    'Pre-send durable identity, lost response/reload deduplication, full Copy UI, archive Settings restoration, permanent deletion and bound Agent reconnect pass',
  );
} catch (error) {
  for (const page of context.pages()) {
    console.error(page.url(), (await page.locator('body').innerText()).slice(0, 3000));
    console.error(
      'Focused element:',
      await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 300)),
    );
  }
  throw error;
} finally {
  await browser.close();
}
