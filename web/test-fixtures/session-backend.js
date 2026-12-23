import assert from 'node:assert/strict';
import { createInterface } from 'node:readline';
import { launchBrowser } from './browser.js';
import { contextJourney } from './session-context-journey.js';
import { summaryJourney } from './session-summary-journey.js';
import { toolJourney } from './session-tool-journey.js';

const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });
const input = lines[Symbol.asyncIterator]();
const config = JSON.parse((await input.next()).value);
const catalogFinished = Promise.withResolvers();
let catalogWatch;
const { browser, page, serve } = await launchBrowser(config.history ? 'src/main.tsx' : undefined);
const send = (message) => process.stdout.write(JSON.stringify(message) + '\n');
const calls = new Map();
let serial = 0;
const ask = (op, params = {}) => {
  const id = ++serial;
  const reply = Promise.withResolvers();
  calls.set(id, reply);
  send({ op, id, ...params });
  return reply.promise;
};

const requests = [];
const frames = [];
const assets = [];
const sockets = new Map();
let socketCount = 0;
let held = [];
let holdClaim = !config.history && !config.tools && !config.compact && !config.context;
const receive = async () => {
  for await (const line of input) {
    const message = JSON.parse(line);
    if (message.id !== undefined) {
      calls.get(message.id).resolve(message);
      calls.delete(message.id);
      continue;
    }
    const { socket, raw } = message;
    const frame = JSON.parse(raw);
    frames.push({ socket, frame });
    if (frame.result?.projects && frame.result?.sessions) catalogWatch = frame.result.watch_id;
    if (
      frame.params?.watch_id === catalogWatch &&
      frame.params?.events?.some(
        (event) =>
          event.type === 'sessions.updated' &&
          event.sessions.some((row) => row.status === 'idle' && row.last_result),
      )
    )
      catalogFinished.resolve({ socket, frame });
    const events = frame.params?.events ?? [];
    if (holdClaim && (held.length || events.some((event) => event.type === 'message.added'))) {
      held.push(message);
    } else {
      sockets.get(socket)?.send(raw);
    }
  }
};

const reader = receive();
const closeSocket = (id) => {
  if (sockets.delete(id)) send({ op: 'close', socket: id });
};
const disconnect = async (id) => {
  sockets.get(id).close();
  closeSocket(id);
  await page.waitForFunction(() => !window.fixture.connected());
};
const resultFor = (socket, method, kind) => {
  const { call } = requests.find(
    (request) =>
      request.socket === socket &&
      request.call.method === method &&
      (kind === undefined || request.call.params?.kind === kind),
  );
  return frames.find(({ socket: id, frame }) => id === socket && frame.id === call.id).frame.result;
};
try {
  await page.addInitScript((value) => Object.assign(window, { sessionFixture: value }), config);
  await serve(async (route, url) => {
    const { status, headers, body } = await ask('attachment', { uri: url.pathname + url.search });
    assets.push({ query: Object.fromEntries(url.searchParams), status, headers, body });
    await route.fulfill({ status, headers, body: Buffer.from(body, 'base64') });
  });
  await page.routeWebSocket('**/*', (socket) => {
    assert.equal(socket.url(), 'wss://flat.test/rpc');
    const id = ++socketCount;
    sockets.set(id, socket);
    send({ op: 'open', socket: id });
    socket.onMessage((raw) => {
      requests.push({ socket: id, call: JSON.parse(raw) });
      send({ op: 'frame', socket: id, raw });
    });
    socket.onClose(() => closeSocket(id));
  });
  await page.goto('https://flat.test/' + (config.history ? 'sessions/' + config.history : ''));
  if (!config.history) await page.evaluate(() => window.fixture.connect());
  if (config.history) {
    await historyJourney();
  } else if (config.tools) {
    await toolJourney({ page, requests, frames, resultFor, ask, disconnect });
  } else if (config.context) {
    await contextJourney({ page, requests, frames, resultFor, ask, disconnect });
  } else if (config.compact) {
    await summaryJourney({
      page,
      requests,
      frames,
      resultFor,
      disconnect,
      finish: () => send({ op: 'advance' }),
    });
  } else {
    await mixedJourney();
  }
} finally {
  await browser.close();
  lines.close();
  process.stdin.destroy();
  await reader;
}

async function mixedJourney() {
  const catalog = resultFor(1, 'watch/open', 'catalog');
  assert.equal(catalog.seq, '0');
  assert.equal(catalog.projects.length, 1);
  assert.deepEqual(catalog.sessions, []);
  assert.equal(resultFor(1, 'session/create'), null);
  const created = frames.find(({ frame }) => frame.params?.watch_id === catalog.watch_id).frame.params;
  assert.equal(created.seq, '1');
  const [change] = created.events;
  assert.equal(change.type, 'sessions.updated');
  assert.deepEqual(change.removed, []);
  const [row] = change.sessions;
  const scope = { session_id: row.id, branch_id: row.selected_branch_id };
  assert.equal(row.project_id, catalog.projects[0].id);
  const create = requests.find(({ call }) => call.method === 'session/create').call;
  assert.deepEqual(create.params, { session_id: scope.session_id, project_id: row.project_id });
  assert.deepEqual(requests.find(({ call }) => call.params?.kind === 'session').call.params, {
    kind: 'session',
    ...scope,
  });
  assert.equal(await page.locator('[data-item]').count(), 0);
  const sent = page.evaluate(() => window.fixture.send());
  await page.waitForFunction(() => document.querySelector('output')?.textContent);
  const id = await page.locator('output').textContent();
  assert.equal(await page.locator('[data-item]').count(), 0, 'queued input is not confirmed');
  holdClaim = false;
  for (const { socket, raw } of held) sockets.get(socket).send(raw);
  held = [];
  assert.equal(await sent, 'accepted');
  const submission = requests.find(({ call }) => call.method === 'session/send').call.params;
  assert.equal(id, submission.input_item_id);
  assert.equal(submission.branch_id, scope.branch_id);
  assert.equal(submission.mode, 'followup');
  assert.deepEqual(
    submission.input.content.map(({ kind }) => kind),
    ['text', 'image', 'text'],
  );

  const userRow = page.locator(`[data-item="${id}"]`);
  const image = userRow.locator('img');
  await image.waitFor();
  assert.deepEqual(await userRow.locator('.prose').allTextContents(), ['first slot', 'last slot']);
  await image.focus();
  await page.waitForFunction(() => document.querySelector('img')?.naturalWidth === 1);
  assert.equal(assets.length, 1);
  const [asset] = assets;
  assert.deepEqual(asset.query, { session_id: scope.session_id, item_id: id, content_index: '1' });
  assert.equal(asset.status, 200);
  assert.equal(asset.headers['content-type'], 'image/png');
  assert.equal(asset.headers['cache-control'], 'no-store');
  assert.equal(asset.headers['x-content-type-options'], 'nosniff');
  assert.equal(asset.body, config.png);

  const reply = page.locator('[data-item]:has(.assistant-message) .markdown p');
  await reply.filter({ hasText: /^中🙂$/u }).waitFor();
  send({ op: 'advance' });
  await reply.filter({ hasText: /^中🙂 streaming$/u }).waitFor();
  const events = frames.flatMap(({ frame }) => frame.params?.events ?? []);
  const claim = events.find((event) => event.type === 'message.added');
  const delta = events.find((event) => event.type === 'message.delta');
  assert.equal(claim.item.id, id);
  assert.equal(claim.item.content[1].content_index, 1);
  assert.equal(Object.hasOwn(claim.item.content[1], 'data'), false);
  assert.equal(delta.from_bytes, Buffer.byteLength('中🙂'));
  const assistantId = delta.item_id;
  const reasoning = events.find((event) => event.type === 'reasoning.started').item;
  assert.equal(reasoning.phase, 'running');
  assert.ok(reasoning.preview.startsWith('核🙂'));
  assert.ok(Buffer.byteLength(reasoning.preview) <= 512);
  assert.equal(Object.hasOwn(reasoning, 'text'), false);
  assert.equal(
    frames.some(({ frame }) => JSON.stringify(frame).includes('BROWSER_DETAIL_TAIL')),
    false,
  );
  const detailReads = () => requests.filter(({ call }) => call.method === 'session/itemDetail');
  const thought = page.locator(`[data-item="${reasoning.id}"]`);
  const thinking = thought.getByRole('button', { name: /^Thinking/ });
  const process = page.locator(`[data-process-group="${reasoning.id}"]`).getByRole('button').first();
  if ((await process.getAttribute('aria-expanded')) === 'false') await process.click();
  assert.equal(await thinking.getAttribute('aria-expanded'), 'false');
  assert.equal(detailReads().length, 0);
  await thinking.focus();
  await page.keyboard.press('Enter');
  await thought.getByText(/BROWSER_DETAIL_TAIL/).waitFor();
  assert.equal(detailReads().length, 1);
  assert.deepEqual(detailReads()[0].call.params, { ...scope, item_id: reasoning.id });
  const thoughtDetail = resultFor(1, 'session/itemDetail');
  assert.equal(thoughtDetail.item_id, reasoning.id);
  assert.equal(thoughtDetail.kind, 'reasoning');
  assert.equal(thoughtDetail.text, '核🙂'.repeat(400) + 'BROWSER_DETAIL_TAIL');
  await page.keyboard.press('Enter');
  assert.equal(await thinking.getAttribute('aria-expanded'), 'false');
  await image.focus();
  await page.evaluate(() => {
    window.savedImage = document.querySelector('img');
    window.savedReply = document.querySelector('[data-item]:has(.assistant-message) .markdown p');
  });
  const detail = resultFor(1, 'watch/open', 'session');
  assert.equal(await page.evaluate((id) => window.fixture.closeDetail(id), detail.watch_id), null);
  const close = requests.find(({ call }) => call.method === 'watch/close').call;
  const closeIndex = frames.findIndex(({ socket, frame }) => socket === 1 && frame.id === close.id);
  assert.ok(closeIndex >= 0);
  await ask('settle', { session_id: scope.session_id });
  const finished = await catalogFinished.promise;
  assert.equal(finished.socket, 1);
  assert.equal(finished.frame.params.watch_id, catalog.watch_id);
  assert.equal(
    frames.slice(closeIndex + 1).some(({ frame }) => frame.params?.watch_id === detail.watch_id),
    false,
  );
  assert.equal(await reply.textContent(), '中🙂 streaming', 'closed detail must not receive settlement');
  await disconnect(1);
  await page.evaluate(() => window.fixture.connect());
  assert.equal(socketCount, 2);
  assert.equal(requests.filter(({ call }) => call.method === 'session/create').length, 1);
  assert.equal(requests.filter(({ call }) => call.method === 'session/send').length, 1);
  assert.equal(resultFor(1, 'initialize').instance_id, resultFor(2, 'initialize').instance_id);
  const snapshot = resultFor(2, 'watch/open');
  const [history] = requests.filter(({ call }) => call.method === 'session/history');
  assert.deepEqual(history, {
    socket: 2,
    call: {
      ...history.call,
      params: { ...scope, after: claim.item.position, through: snapshot.state.history_head },
    },
  });
  assert.equal(requests.filter(({ call }) => call.method === 'session/history').length, 1);
  const pageResult = resultFor(2, 'session/history');
  assert.equal(pageResult.through, snapshot.state.history_head);
  assert.equal(pageResult.items[0].phase, 'finished');
  assert.equal(JSON.stringify(pageResult).includes('BROWSER_DETAIL_TAIL'), false);
  assert.deepEqual(
    pageResult.items.map((item) => item.id),
    [reasoning.id, assistantId],
  );
  assert.equal(await reply.textContent(), '中🙂 streaming done offline');
  assert.equal(
    await page.evaluate(
      () =>
        window.savedImage === document.activeElement &&
        window.savedImage.isConnected &&
        window.savedReply === document.querySelector('[data-item]:has(.assistant-message) .markdown p'),
    ),
    true,
  );
  if ((await process.getAttribute('aria-expanded')) === 'false') await process.click();
  assert.equal(await thinking.getAttribute('aria-expanded'), 'false');
  assert.equal(detailReads().length, 1);
  assert.deepEqual(
    await page.locator('[data-item]').evaluateAll((rows) => rows.map((row) => row.dataset.item)),
    [id, reasoning.id, assistantId],
  );
  console.error(
    'Chromium: real flat RPC, image resource, on-demand reasoning, and fixed-cut reconnect passed',
  );
}

async function historyJourney() {
  const button = (name) => page.getByRole('button', { name, exact: true });
  const edit = button('撤回输入');
  const input = page.getByRole('textbox', { name: '向 Ash 发送消息' });
  const users = page.locator('[data-user-section]');
  const last = () => users.last().getAttribute('data-user-section');
  await page.getByText('you said hello', { exact: true }).first().waitFor();
  const sidebar = page.locator('[data-sidebar-projects]');
  await sidebar.getByText('hello from RPC', { exact: true }).waitFor();
  await page.locator('.conversation-header').getByText('hello from RPC', { exact: true }).waitFor();
  const initial = await last();
  await users.first().hover();
  await edit.first().click();
  await users.first().waitFor({ state: 'detached' });
  assert.match(await input.inputValue(), /hello from RPC/);
  await page.getByRole('img', { name: '待发送图片' }).waitFor();
  assert.equal(await page.locator('.composer .notice').count(), 0);
  await input.fill('');
  await button('移除图片').click();
  await users.nth(1).waitFor();
  assert.equal(await input.inputValue(), '');
  assert.equal(await last(), initial);
  assert.equal(
    requests.some(({ call }) => call.method === 'session/fork'),
    false,
  );
  await users.last().hover();
  await edit.last().click();
  await users.nth(1).waitFor({ state: 'detached' });
  assert.equal(await input.inputValue(), 'what did I ask?');
  await button('发送消息').click();
  const changed = async (id) => {
    await page.waitForFunction((id) => {
      const users = document.querySelectorAll('[data-user-section]');
      return users.length === 2 && users[1].dataset.userSection !== id;
    }, id);
    await button('重新生成').waitFor();
    return last();
  };
  const edited = await changed(initial);
  await page.locator('.conversation-message').last().hover();
  await button('重新生成').click();
  await changed(edited);
  assert.equal(requests.filter(({ call }) => call.method === 'session/fork').length, 2);
  await page.locator('.conversation-message').first().hover();
  await button('从这里新建会话').first().click();
  await page.waitForURL(
    (url) => url.pathname.startsWith('/sessions/') && !url.pathname.endsWith(config.history),
  );
  await page.waitForFunction(() => document.querySelectorAll('[data-user-section]').length === 1);
  await page.getByText('streamed answer', { exact: true }).first().waitFor();
  assert.equal(await page.getByText('you said hello', { exact: true }).count(), 0);
}
