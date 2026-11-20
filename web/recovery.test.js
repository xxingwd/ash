import assert from 'node:assert/strict';
import { crc32, deflateSync } from 'node:zlib';
import { chromium } from 'playwright';
import {
  clickNewSession,
  failRecoveryWrites,
  makeSession,
  mockRpc,
  readRecoveryValue,
  readRecoveryRecord,
  waitForApp,
  waitForRecoveryValue,
} from './test-helpers.js';

// RPC is deterministic, but recovery uses the real origin's IndexedDB in every scenario.
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = { id: 'data-project', directory: '/fixture/data', name: 'DATA', archived: false };
const otherProject = {
  ...project,
  id: 'other-data-project',
  directory: '/fixture/other-data',
  name: 'Other DATA',
};
const inputKey = `ash.input.${project.id}/`;
const conflicts = '其他页面已更新此恢复记录；当前内容仍保留在内存中，请先复制未保存内容，再刷新核对。';

async function fixture(context, onWrite = async () => {}) {
  const page = await context.newPage();
  const sessions = [makeSession('data-session', project.id)];
  const snapshot = (scope) => {
    const visible = sessions.filter((session) =>
      scope.kind === 'session' ? session.id === scope.session_id : session.project_id === scope.project_id,
    );
    return {
      scope,
      projects: scope.kind === 'projects' ? [project, otherProject] : [],
      sessions: visible,
      branches:
        scope.kind === 'session'
          ? visible.map((session) => ({
              id: session.selected_branch_id,
              session_id: session.id,
              fork: null,
              head: null,
            }))
          : [],
      turns: [],
      items: [],
      history: null,
      queue_range_id: null,
      queue_next: null,
      communications: { entries: [], before: null },
    };
  };
  let serial = 0;
  const sockets = await mockRpc(page, async (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 15, instance_id: 'data-browser-fixture' };
      case 'model/list':
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true },
            { id: 'fixture/other', name: 'Other model', provider: 'fixture', current: false },
          ],
        };
      case 'terminal/list':
        return [];
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe':
        return { subscription_id: String(++serial), snapshot: snapshot(call.params.scope) };
      case 'session/read':
        return snapshot({ kind: 'session', session_id: call.params.session_id });
      case 'session/setModel':
        await onWrite(call, page);
        return null;
      case 'session/create':
        await onWrite(call, page);
        sessions.push(
          makeSession(call.params.session_id, call.params.project_id, { model: call.params.model }),
        );
        return null;
      case 'session/send':
        await onWrite(call, page);
        throw Object.assign(new Error('DATA outcome unknown'), { kind: 'OutcomeUnknown' });
      default:
        throw new Error(`Unexpected DATA RPC: ${call.method}`);
    }
  });
  page.setDefaultTimeout(10000);
  return { page, calls: sockets.calls };
}

function noisePng(size, seed) {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(size, 0);
  header.writeUInt32BE(size, 4);
  header[8] = 8;
  header[9] = 2; // 8-bit RGB, no palette or alpha.
  const stride = size * 3 + 1;
  const pixels = Buffer.alloc(size * stride);
  let random = seed;
  for (let row = 0; row < size; row++) {
    // Each scanline starts with the PNG "None" filter byte (already zero).
    for (let column = 1; column < stride; column++) {
      random ^= random << 13;
      random ^= random >>> 17;
      random ^= random << 5;
      pixels[row * stride + column] = random & 0xff;
    }
  }
  const chunk = (type, data) => {
    const payload = Buffer.concat([Buffer.from(type), data]);
    const result = Buffer.alloc(data.length + 12);
    result.writeUInt32BE(data.length, 0);
    payload.copy(result, 4);
    result.writeUInt32BE(crc32(payload), data.length + 8);
    return result;
  };
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', header),
    chunk('IDAT', deflateSync(pixels)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

function assertPngContent(images, files) {
  assert.equal(images.length, files.length);
  images.forEach((image, index) => {
    assert.equal(image.kind, 'image');
    assert.equal(image.media_type, 'image/png');
    assert.ok(
      Buffer.from(image.data, 'base64').equals(files[index].buffer),
      `Image ${index + 1} retains its exact PNG bytes`,
    );
  });
}

async function scenario(name, run) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  context.on('page', (page) => page.on('pageerror', (error) => errors.push(error.message)));
  try {
    await run(context);
    assert.deepEqual(errors, [], `${name}: storage errors remain owned UI feedback`);
    console.log(`PASS DATA ${name}`);
  } finally {
    await context.close();
  }
}

try {
  await scenario('durable creation and submission identities before RPC', async (context) => {
    const writes = [];
    const { page } = await fixture(context, async (call, current) => {
      writes.push(call);
      if (call.method === 'session/create') {
        assert.deepEqual(await readRecoveryValue(current, `ash.create.${project.id}`), call.params);
      } else {
        const identity = await readRecoveryValue(current, `ash.uncertain.${writes[0].params.session_id}`);
        assert.equal(identity.id, call.params.input_item_id);
        assert.equal(identity.branch, call.params.branch_id);
        assert.deepEqual(identity.input, call.params.input);
      }
    });
    await page.goto(`${base}/projects/${project.id}`);
    await waitForApp(page);
    await page.locator('.model-trigger').waitFor();
    await page.locator('#message-input').fill('Persist identities before network');
    await page.locator('#send').click();
    await page.getByText('DATA outcome unknown', { exact: true }).waitFor();
    assert.deepEqual(
      writes.map((call) => call.method),
      ['session/create', 'session/send'],
    );
    const id = writes[0].params.session_id;
    const identity = await readRecoveryValue(page, `ash.uncertain.${id}`);
    await page.reload();
    await waitForApp(page);
    assert.equal(await page.locator('#message-input').inputValue(), 'Persist identities before network');
    assert.deepEqual(await readRecoveryValue(page, `ash.uncertain.${id}`), identity);
    assert.equal(writes.length, 2, 'Reload without server acknowledgement cannot invent another request');
  });

  await scenario(
    'empty draft model survives reload without changing another project or the default',
    async (context) => {
      const writes = [];
      const { page, calls } = await fixture(context, async (call) => {
        writes.push(call);
      });
      await page.goto(`${base}/projects/${project.id}`);
      await waitForApp(page);
      await page.locator('.model-trigger').filter({ hasText: 'Fixture' }).waitFor();
      await page.locator('.model-trigger').click();
      await page.getByRole('option').filter({ hasText: 'Other model' }).click();
      await page.locator('.model-trigger').filter({ hasText: 'Other model' }).waitFor();
      const saved = await waitForRecoveryValue(page, inputKey, (value) => value?.model === 'fixture/other');
      assert.deepEqual(saved, { text: '', attachments: [], model: 'fixture/other' });
      const otherNew = page.getByRole('button', { name: '在 Other DATA 中新建会话', exact: true });
      await otherNew.locator('..').hover();
      await otherNew.click();
      await page.waitForURL(`**/projects/${otherProject.id}`);
      await page.locator('.model-trigger').filter({ hasText: 'Fixture' }).waitFor();
      assert.equal(await page.locator('#message-input').inputValue(), '');
      assert.equal(await readRecoveryValue(page, `ash.input.${otherProject.id}/`), null);
      await clickNewSession(page);
      await page.locator('.model-trigger').filter({ hasText: 'Other model' }).waitFor();
      await page.reload();
      await waitForApp(page);
      await page.locator('.model-trigger').filter({ hasText: 'Other model' }).waitFor();
      assert.equal(await page.locator('#message-input').inputValue(), '');
      assert.equal(calls.filter((call) => call.method === 'model/setDefault').length, 0);
      await page.locator('#message-input').fill('Create using the recovered local model');
      await page.locator('#send').click();
      await page.getByText('DATA outcome unknown', { exact: true }).waitFor();
      assert.equal(writes.find((call) => call.method === 'session/create').params.model, 'fixture/other');
      assert.equal(calls.filter((call) => call.method === 'model/setDefault').length, 0);
    },
  );

  await scenario('existing session model selection still uses the session RPC', async (context) => {
    const changed = Promise.withResolvers();
    const { page, calls } = await fixture(context, async (call) => changed.resolve(call));
    await page.goto(`${base}/sessions/data-session`);
    await waitForApp(page);
    await page.locator('.model-trigger').click();
    await page.getByRole('option').filter({ hasText: 'Other model' }).click();
    const request = await changed.promise;
    assert.equal(request.method, 'session/setModel');
    assert.deepEqual(request.params, {
      session_id: 'data-session',
      model: 'fixture/other',
      expected_revision: '1',
    });
    assert.equal(calls.filter((call) => call.method === 'model/setDefault').length, 0);
  });

  for (const operation of ['create', 'uncertain']) {
    await scenario(`${operation} transaction abort prevents RPC`, async (context) => {
      const { page, calls } = await fixture(context);
      const target = operation === 'create' ? `/projects/${project.id}` : '/sessions/data-session';
      await page.goto(`${base}${target}`);
      await waitForApp(page);
      await page.locator('.model-trigger').waitFor();
      await page.locator('#message-input').fill('Keep input after aborted transaction');
      const key = `ash.${operation}.${operation === 'create' ? project.id : 'data-session'}`;
      await failRecoveryWrites(page, key);
      await page.locator('#send').click();
      await page.getByText(/本地恢复存储不可用/).waitFor();
      assert.equal(
        calls.filter((call) => ['session/create', 'session/send'].includes(call.method)).length,
        0,
      );
      assert.equal(await readRecoveryValue(page, key), null);
      assert.equal(await page.locator('#message-input').inputValue(), 'Keep input after aborted transaction');
      await page.evaluate(() => window.restoreInputStorage());
    });
  }

  await scenario('new draft CAS across tabs and tombstones', async (context) => {
    const first = (await fixture(context)).page;
    const second = (await fixture(context)).page;
    for (const page of [first, second]) {
      await page.goto(`${base}/projects/${project.id}`);
      await waitForApp(page);
      await page.locator('#message-input').waitFor();
    }
    await first.locator('#message-input').fill('First tab owns the durable revision');
    await waitForRecoveryValue(
      first,
      inputKey,
      (value) => value?.text === 'First tab owns the durable revision',
    );
    await second.locator('#message-input').fill('Second tab keeps its conflicting local edit');
    await second.getByText(conflicts, { exact: true }).waitFor();
    assert.equal((await readRecoveryValue(second, inputKey)).text, 'First tab owns the durable revision');
    assert.equal(
      await second.locator('#message-input').inputValue(),
      'Second tab keeps its conflicting local edit',
    );
    await first.locator('#message-input').fill('');
    await waitForRecoveryValue(first, inputKey, (value) => value === null);
    await second.locator('#dismiss-notice').click();
    await second.locator('#message-input').fill('Stale tab cannot resurrect the cleared draft');
    await second.getByText(conflicts, { exact: true }).waitFor();
    assert.equal(await readRecoveryValue(second, inputKey), null);
    const tombstone = await readRecoveryRecord(first, inputKey);
    assert.equal(typeof tombstone.revision, 'string');
    assert.equal(
      tombstone.value,
      null,
      'Clear retains a revision so stale missing-record readers still conflict',
    );
  });

  await scenario('near-8 MiB attachment reload and draft DOM/focus continuity', async (context) => {
    const { page } = await fixture(context);
    await page.goto(`${base}/sessions/data-session`);
    await waitForApp(page);
    const text = 'x'.repeat(8 * 1024 * 1024 - 2048);
    await page.locator('#composer input[type="file"]').setInputFiles({
      name: 'near-limit.txt',
      mimeType: 'text/plain',
      buffer: Buffer.from(text),
    });
    await page.locator('.composer-file').filter({ hasText: 'near-limit.txt' }).waitFor();
    const input = page.locator('#message-input');
    await input.fill('Large attachment draft');
    await input.evaluate((node) => {
      node.setSelectionRange(3, 8);
      const nodes = [node, document.querySelector('#composer'), document.querySelector('.composer-file')];
      const removed = [];
      const observer = new MutationObserver((records) => {
        for (const record of records)
          for (const removedNode of record.removedNodes)
            if (nodes.some((original) => removedNode === original || removedNode.contains(original)))
              removed.push(removedNode);
      });
      observer.observe(document.querySelector('.app-shell'), { subtree: true, childList: true });
      window.dataContinuity = { nodes, removed, observer };
    });
    const key = `ash.input.${project.id}/data-session`;
    const saved = await waitForRecoveryValue(
      page,
      key,
      (value) =>
        value?.text === 'Large attachment draft' && value.attachments[0]?.text.length === text.length,
    );
    assert.equal(saved.attachments[0].text, text);
    assert.ok(
      await input.evaluate((node) => {
        const { nodes, removed, observer } = window.dataContinuity;
        observer.disconnect();
        return (
          nodes.every((original) => original.isConnected) &&
          removed.length === 0 &&
          document.activeElement === node &&
          node.selectionStart === 3 &&
          node.selectionEnd === 8
        );
      }),
      'Asynchronous persistence preserves all composer nodes, keyboard focus and selection',
    );
    assert.equal(await page.evaluate((key) => localStorage.getItem(key), key), null);
    await page.reload();
    await waitForApp(page);
    await page.locator('.composer-file').filter({ hasText: 'near-limit.txt' }).waitFor();
    assert.equal(await page.locator('#message-input').inputValue(), 'Large attachment draft');
    assert.equal((await readRecoveryValue(page, key)).attachments[0].text, text);
    await clickNewSession(page);
    assert.equal(
      await page.locator('.composer-file').count(),
      0,
      'A new target does not borrow the restored attachment',
    );
  });

  for (const { count, size } of [
    { count: 1, size: 1664 },
    { count: 2, size: 1176 },
  ]) {
    await scenario(`${count} near-8 MiB PNG image(s) persist, decode and send unchanged`, async (context) => {
      const writes = [];
      const { page } = await fixture(context, async (call) => {
        writes.push(call);
      });
      const files = Array.from({ length: count }, (_, index) => ({
        name: `noise-${index + 1}.png`,
        mimeType: 'image/png',
        buffer: noisePng(size, 0x9e3779b9 + index),
      }));
      const bytes = files.reduce((total, file) => total + file.buffer.length, 0);
      assert.ok(bytes > 7.9 * 1024 * 1024, 'Noise PNGs genuinely exercise a near-limit binary payload');
      assert.ok(
        bytes + 128 * (count + 1) < 8 * 1024 * 1024,
        'PNG bytes plus input headers fit the 8 MiB limit',
      );
      console.log(`DATA PNG payload: ${count} × ${size}×${size}, ${bytes} decoded bytes`);
      await page.goto(`${base}/sessions/data-session`);
      await waitForApp(page);
      await page.locator('#composer input[type="file"]').setInputFiles(files);
      const key = `ash.input.${project.id}/data-session`;
      const saved = await waitForRecoveryValue(page, key, (value) => value?.attachments.length === count);
      assertPngContent(saved.attachments, files);
      await page.reload();
      await waitForApp(page);
      await page.waitForFunction(
        ({ count, size }) => {
          const images = [...document.querySelectorAll('#composer .composer-image img')];
          return (
            images.length === count &&
            images.every(
              (image) => image.complete && image.naturalWidth === size && image.naturalHeight === size,
            )
          );
        },
        { count, size },
      );
      assertPngContent((await readRecoveryValue(page, key)).attachments, files);
      await page.locator('#send').click();
      await page.getByText('DATA outcome unknown', { exact: true }).waitFor();
      const sent = writes.filter((call) => call.method === 'session/send');
      assert.equal(sent.length, 1);
      assertPngContent(sent[0].params.input.content, files);
    });
  }
} finally {
  await browser.close();
}
