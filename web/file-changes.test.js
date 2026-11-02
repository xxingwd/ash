import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeBranch, makeMessage, makeSession, mockRpc, textPart, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const project = { id: 'file-project', directory: '/fixture/files', name: 'Files', archived: false };
const session = makeSession('file-session', project.id);
const changes = {
  total: 7,
  added: 4,
  deleted: 0,
  files: Array.from({ length: 7 }, (_, index) => ({
    path: `file-${index}.txt`,
    status: 'added',
    stats:
      index < 4
        ? { kind: 'lines', added: 1, deleted: 0 }
        : { kind: ['binary', 'oversized', 'unavailable'][index - 4] },
  })),
};
const history = Array.from({ length: 79 }, (_, index) =>
  makeMessage(
    `history-${index}`,
    session.id,
    [
      textPart(
        `history-text-${index}`,
        Array(8).fill(`History ${index}: virtualized file changes.`).join('\n\n'),
      ),
    ],
    { parent_id: index ? `history-${index - 1}` : null },
  ),
);
let message = makeMessage('file-message', session.id, [textPart('file-text', 'Changes complete')], {
  parent_id: 'history-78',
  changes,
});
const requests = new Map();
const pending = new Map();
const observers = new Map();
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
await page.addInitScript(
  ({ project, session }) => {
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id }));
  },
  { project, session },
);
await mockRpc(page, async (call, socket) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 7, instance_id: 'fixture-instance' };
    case 'model/list':
      return { current: 'fixture/coding', choices: [] };
    case 'subscription/unsubscribe':
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope;
      const id = String(observers.size + 1);
      observers.set(id, { socket, scope });
      return {
        subscription_id: id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : [session],
          messages: scope.kind === 'session' ? [...history, message] : [],
          branches: scope.kind === 'session' ? [makeBranch(session.id, message.id)] : [],
        },
      };
    }
    case 'session/fileChange': {
      assert.equal(call.params.session_id, session.id);
      assert.equal(call.params.message_id, message.id);
      const position = call.params.position;
      requests.set(position, (requests.get(position) ?? 0) + 1);
      if (position === 0 && requests.get(0) === 1) throw new Error('Temporary read failure');
      if ([1, 2, 3].includes(position)) return new Promise((resolve) => pending.set(position, resolve));
      return { patch: null };
    }
    default:
      throw new Error(`Unexpected fixture RPC: ${call.method}`);
  }
});
function emit() {
  for (const [id, { socket, scope }] of observers) {
    if (scope.kind === 'session')
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'event',
          params: {
            subscription_id: id,
            event: { kind: 'message_baseline', range_id: 'fixture-live', message },
          },
        }),
      );
  }
}
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const card = page.locator('[data-message-changes="file-message"]');
  const rows = card.locator('.file-change-row');
  assert.equal(await rows.count(), 5);
  await rows.nth(0).click();
  await card.getByText('没有可显示的差异', { exact: true }).waitFor();
  assert.equal(requests.get(0), 1);
  await rows.nth(0).click();
  await rows.nth(0).click();
  await page.waitForFunction(
    () => document.querySelector('.file-change-row')?.getAttribute('aria-expanded') === 'true',
  );
  await card.getByText('没有可显示的差异', { exact: true }).waitFor();
  assert.equal(requests.get(0), 2, 'A failed read is retried after closing and reopening');
  await rows.nth(0).click();
  await rows.nth(0).click();
  assert.equal(requests.get(0), 2, 'A successful absent patch is cached');

  await rows.nth(1).click();
  await card.getByText('正在加载差异…', { exact: true }).waitFor();
  await rows.nth(1).click();
  await rows.nth(1).click();
  assert.equal(requests.get(1), 1, 'Reopening an in-flight read does not duplicate it');
  pending.get(1)({
    patch:
      'diff --git a/file-1.txt b/file-1.txt\n--- a/file-1.txt\n+++ b/file-1.txt\n@@ -1 +1 @@\n-old\n+new\n',
  });
  await card.locator('.diff-content > *').waitFor();
  const diff = await card.locator('.diff-content > *').elementHandle();
  const row = await rows.nth(1).elementHandle();
  const panel = await card.getByRole('region', { name: '文件差异', exact: true }).nth(1).elementHandle();
  await rows.nth(1).focus();
  await page.evaluate(() => {
    const path = document.querySelectorAll('.file-change-path')[1].firstChild;
    const range = document.createRange();
    range.selectNodeContents(path);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
  });
  message = structuredClone(message);
  message.parts[0].body.text = 'Changes complete, updated metadata';
  emit();
  await page.getByText('Changes complete, updated metadata', { exact: true }).waitFor();
  assert.equal(await row.evaluate((node) => node.isConnected && document.activeElement === node), true);
  assert.equal(await panel.evaluate((node) => node.isConnected), true);
  assert.equal(
    await diff.evaluate((node) => node.isConnected),
    true,
    'Snapshot upserts retain the loaded diff',
  );
  assert.equal(await page.evaluate(() => getSelection().toString()), 'file-1.txt');
  assert.equal(requests.get(1), 1);

  await card.getByRole('button', { name: '还有 2 个文件', exact: true }).click();
  assert.equal(await rows.count(), 7);
  for (const label of ['二进制', '过大', '统计不可用']) {
    assert.equal(await card.getByText(label, { exact: true }).count(), 1);
  }
  assert.equal(await rows.nth(6).locator('.file-change-lines').innerText(), '统计不可用');
  await rows.nth(6).click();
  await rows.nth(6).locator('..').getByText('没有可显示的差异').waitFor();
  await card.getByRole('button', { name: '收起', exact: true }).click();
  await card.getByRole('button', { name: '还有 2 个文件', exact: true }).click();
  assert.equal(await rows.nth(6).getAttribute('aria-expanded'), 'true');
  assert.equal(requests.get(6), 1, 'Preview collapse retains per-file interaction and patch cache');
  for (const width of [375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    assert.ok((await rows.nth(0).boundingBox()).height >= 44);
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  const primary = page.locator('.conversation[data-pane="primary"]');
  const primaryCard = primary.locator('[data-message-changes="file-message"]');
  const primaryRows = primaryCard.locator('.file-change-row');
  const reveal = async (pane, id) => {
    await pane.locator(`.conversation-slot[data-message-key="${id}"]`).evaluate((node) => {
      if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
      getSelection().removeAllRanges();
      const host = node.closest('.conversation');
      host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -1 }));
      node.scrollIntoView({ block: 'center' });
    });
    await pane.locator(`.conversation-entry[data-message="${id}"]`).waitFor({ state: 'attached' });
  };
  await primary.getByRole('button', { name: '更早的记录', exact: true }).evaluate((node) => node.click());
  await page.waitForFunction(
    () => document.querySelector('.conversation-list')?.dataset.messageCount === '80',
  );
  await reveal(primary, message.id);
  await primaryRows.nth(2).click();
  await primaryRows.nth(2).locator('..').getByText('正在加载差异…', { exact: true }).waitFor();
  const beforeUnmount = await primaryCard.elementHandle();
  await reveal(primary, 'history-0');
  await primaryCard.waitFor({ state: 'detached' });
  assert.equal(
    await beforeUnmount.evaluate((node) => node.isConnected),
    false,
    'The regression must exercise real virtualized body removal, not only offscreen rendering',
  );
  await reveal(primary, message.id);
  assert.equal(await primaryRows.count(), 7, 'Show-all survives a virtualized message remount');
  for (const position of [0, 1, 2, 6]) {
    assert.equal(
      await primaryRows.nth(position).getAttribute('aria-expanded'),
      'true',
      `File ${position} stays open after remount`,
    );
  }
  await primaryCard.locator('.diff-content > *').waitFor();
  await primaryRows.nth(2).locator('..').getByText('正在加载差异…', { exact: true }).waitFor();
  await primaryRows.nth(2).click();
  await primaryRows.nth(2).click();
  assert.equal(requests.get(2), 1, 'Remounting and reopening an in-flight read does not duplicate it');
  await reveal(primary, 'history-0');
  await primaryCard.waitFor({ state: 'detached' });
  pending.get(2)({ patch: null });
  await reveal(primary, message.id);
  await primaryRows.nth(2).locator('..').getByText('没有可显示的差异', { exact: true }).waitFor();
  assert.equal(requests.get(1), 1, 'A loaded patch survives remount without another RPC');
  assert.equal(requests.get(2), 1, 'A read completed while unmounted stays cached');
  assert.equal(requests.get(6), 1, 'An absent patch survives remount without another RPC');
  await primaryRows.nth(2).click();
  await primaryRows.nth(2).click();
  assert.equal(requests.get(2), 1, 'Reopening a patch completed offscreen does not refetch');

  // A pending read belongs to its original pane even after the entire view is removed.
  await primaryRows.nth(3).click();
  await primaryRows.nth(3).locator('..').getByText('正在加载差异…', { exact: true }).waitFor();
  const beforeViewSwitch = await primaryCard.elementHandle();
  const modes = page.getByRole('navigation', { name: '导航模式' });
  await modes.getByRole('link', { name: 'Agent 看板', exact: true }).click();
  await primaryCard.waitFor({ state: 'detached' });
  assert.equal(await beforeViewSwitch.evaluate((node) => node.isConnected), false);
  await page.locator(`.agent-card[data-session="${session.id}"] .agent-card-title`).click();
  const preview = page.locator('.conversation[data-pane="preview"]');
  const previewCard = preview.locator('[data-message-changes="file-message"]');
  const previewRows = previewCard.locator('.file-change-row');
  await previewCard.waitFor();
  assert.equal(await previewRows.count(), 5, 'Another pane has an independent show-all choice');
  assert.deepEqual(
    await previewRows.evaluateAll((nodes) => nodes.map((node) => node.getAttribute('aria-expanded'))),
    Array(5).fill('false'),
    'Another pane does not inherit expanded files',
  );
  pending.get(3)({ patch: null });
  await previewRows.nth(2).click();
  await previewRows.nth(2).locator('..').getByText('正在加载差异…', { exact: true }).waitFor();
  assert.equal(requests.get(2), 2, 'Patch IO is owned by the pane, not a new global cache');
  pending.get(2)({ patch: null });
  await previewRows.nth(2).locator('..').getByText('没有可显示的差异', { exact: true }).waitFor();
  assert.equal(
    await previewRows.nth(3).getAttribute('aria-expanded'),
    'false',
    "An old pane read cannot overwrite another pane's disclosure",
  );

  await modes.getByRole('link', { name: '会话', exact: true }).click();
  await primaryCard.waitFor();
  await reveal(primary, message.id);
  assert.equal(await primaryRows.count(), 7, 'Returning to the session restores its own show-all state');
  assert.equal(await primaryRows.nth(3).getAttribute('aria-expanded'), 'true');
  await primaryRows.nth(3).locator('..').getByText('没有可显示的差异', { exact: true }).waitFor();
  assert.equal(
    requests.get(3),
    1,
    'A read completed in a different view remains cached in its original pane',
  );
  await primaryCard.locator('.diff-content > *').waitFor();
  assert.equal(requests.get(1), 1, 'Switching views does not reload immutable patch data');
  await modes.getByRole('link', { name: 'Agent 看板', exact: true }).click();
  await previewCard.waitFor();
  assert.equal(await previewRows.count(), 5);
  assert.equal(await previewRows.nth(2).getAttribute('aria-expanded'), 'true');
  await previewRows.nth(2).click();
  await previewRows.nth(2).click();
  assert.equal(requests.get(2), 2, 'The preview also preserves its own cache across view switches');
  assert.deepEqual(errors, []);
  console.log(
    'File-change retry, DOM/selection, narrow layout, 80-message unmount/remount, pending IO, pane isolation and view-switch caches passed',
  );
} finally {
  await browser.close();
}
