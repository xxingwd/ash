import { test } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser } from './test-fixtures/browser.js';

const date = '2026-12-08T00:00:00Z';
const scope = { session_id: 'session', branch_id: 'branch' };
const queue = { paused: false, total: 0, version: '0', next: null, entries: [] };
const state = {
  session: {
    id: 'session',
    project_id: 'project',
    root_id: 'session',
    parent_id: null,
    selected_branch_id: 'branch',
    name: 'Fixture',
    title: null,
    model: 'fixture/model',
    archived: false,
    created_at: date,
    updated_at: date,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
    queued: 0,
    child_count: 0,
    current_step: null,
    status: 'idle',
    active_started_at: null,
    last_result: null,
  },
  revision: '7',
  members: [],
  tasks: [],
  history_head: null,
  tail_closed: true,
  execution_id: null,
  held_input_ids: [],
  retry: null,
  queue,
};
const reply = (text) => ({
  id: 'reply',
  position: '4',
  kind: 'message',
  source: { kind: 'assistant' },
  content: [{ kind: 'text', text, truncated: false }],
  submission: null,
});

async function assertProcessLayout(group, selectors) {
  const { gap, top, rows } = await group.evaluate(async (node, selectors) => {
    // Let the virtualizer place the rows after measuring their expanded content.
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    const rect = (selector) => node.querySelector(selector).getBoundingClientRect().toJSON();
    return {
      gap: parseFloat(getComputedStyle(node).rowGap),
      top: rect('[aria-label="执行过程"]').top,
      rows: ['button', ...selectors].map(rect),
    };
  }, selectors);
  assert.equal(rows[1].top, top, 'the first row starts at the visible edge');
  for (const [index, selector] of selectors.entries()) {
    const row = rows[index + 1];
    assert.equal(row.left, rows[0].left, selector);
    assert.ok(Math.abs(row.top - rows[index].bottom - gap) < 1, selector);
  }
}

await test(
  'flat mixed Followup and on-demand Thinking survive streaming and reconnect',
  { timeout: 18000 },
  async () => {
    const { browser, page, serve } = await launchBrowser();
    try {
      const requests = [];
      const sockets = [];
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const assetRequests = [];
      const liveDetail = Promise.withResolvers();
      const terminalDetail = Promise.withResolvers();
      const detailCalls = () => requests.filter((request) => request.method === 'session/itemDetail');
      await serve((route, url) => {
        assetRequests.push(Object.fromEntries(url.searchParams));
        return route.fulfill({
          contentType: 'image/png',
          body: Buffer.from(
            requests.find((r) => r.method === 'session/send').params.input.content[1].data,
            'base64',
          ),
        });
      });
      const envelope = (fields) => ({ jsonrpc: '2.0', ...fields });
      const event = (seq, events) =>
        envelope({ method: 'watch.events', params: { watch_id: '1', seq, events } });
      await page.routeWebSocket('**/*', (socket) => {
        assert.equal(new URL(socket.url()).pathname, '/rpc');
        sockets.push(socket);
        const connection = sockets.length;
        socket.onMessage((raw) => {
          const request = JSON.parse(raw);
          const respond = (result) => socket.send(JSON.stringify(envelope({ id: request.id, result })));
          requests.push(request);
          switch (request.method) {
            case 'initialize':
              return respond({ instance_id: connection === 4 ? 'different' : 'same', protocol_version: 25 });
            case 'watch/open': {
              assert.deepEqual(request.params, { kind: 'session', ...scope });
              const result = {
                watch_id: '1',
                seq: '0',
                live_items: [],
                state: {
                  ...state,
                  history_head: connection === 3 ? '4' : null,
                  ...(connection === 3 ? { tail_elapsed_ms: 6432 } : {}),
                },
              };
              // Response and notification in one envelope: deferring install to a Promise is too late.
              return socket.send(
                JSON.stringify([
                  envelope({ id: request.id, result }),
                  event('1', [{ type: 'queue.updated', queue }]),
                ]),
              );
            }
            case 'session/send':
              if (connection === 1) return socket.close(); // Deliberately lose the ACK.
              assert.equal(connection, 2);
              return respond(null);
            case 'session/itemDetail': {
              assert.deepEqual(request.params, { ...scope, item_id: 'thought' });
              (detailCalls().length === 1 ? liveDetail : terminalDetail).resolve(respond);
              return;
            }
            case 'session/history':
              assert.deepEqual(request.params, { ...scope, after: '2', through: '4' });
              return respond({ items: [reply('中🙂 done offline')], more: false, through: '4' });
            default:
              assert.fail(`Unexpected RPC ${request.method}`);
          }
        });
      });
      const emit = (seq, events) => sockets[1].send(JSON.stringify(event(seq, events)));
      await page.goto('https://flat.test/');
      await page.evaluate(() => window.fixture.connect());
      assert.equal(await page.evaluate(() => window.fixture.send()), 'OutcomeUnknown');
      await page.evaluate(() => window.fixture.connect());
      assert.equal(requests.filter((r) => r.method === 'session/send').length, 1, 'no automatic replay');
      assert.equal(await page.evaluate(() => window.fixture.send()), 'accepted');
      assert.equal(await page.locator('[data-item]').count(), 0, 'ACK must not create a row');
      const [first, second] = requests.filter((r) => r.method === 'session/send');
      assert.deepEqual(first.params, second.params);
      const { input_item_id: id, input } = second.params;
      assert.ok(id);
      assert.equal(second.params.mode, 'followup');
      assert.equal(second.params.branch_id, 'branch');
      assert.deepEqual(
        input.content.map(({ kind }) => kind),
        ['text', 'image', 'text'],
      );
      const entry = {
        id,
        source: { kind: 'user' },
        submission: {
          original_branch_id: 'branch',
          original_mode: 'followup',
          queue_order: '1',
          created_at: date,
        },
        content: [
          { kind: 'text', text: 'first slot', truncated: false },
          { kind: 'image', content_index: 1, media_type: 'image/png', alt: null },
          { kind: 'text', text: 'last slot', truncated: false },
        ],
      };
      emit('2', [
        {
          type: 'queue.updated',
          queue: { ...queue, version: '1', total: 1, entries: [{ ...entry, mode: 'followup' }] },
        },
      ]);
      await page.waitForFunction((id) => document.querySelector('output')?.textContent === id, id);
      emit('3', [
        { type: 'message.added', item: { ...entry, kind: 'message', position: '1', break_before: true } },
        { type: 'queue.updated', queue: { ...queue, version: '2' } },
        { type: 'tail.updated', closed: false },
      ]);
      const userRow = page.locator(`[data-item="${id}"]`);
      const firstSection = userRow.locator(`[data-user-section="${id}"]`);
      assert.equal(await firstSection.evaluate((node) => getComputedStyle(node).paddingBlockStart), '0px');
      const image = userRow.locator('img');
      await image.waitFor();
      assert.deepEqual(await userRow.locator('.prose').allTextContents(), ['first slot', 'last slot']);
      await image.focus();
      await page.waitForFunction(() => document.querySelector('img')?.naturalWidth === 1);
      assert.deepEqual(assetRequests, [{ session_id: 'session', item_id: id, content_index: '1' }]);
      const reason = {
        id: 'thought',
        position: '2',
        kind: 'reasoning',
        phase: 'running',
        preview: 'Bounded preview',
        elapsed_seconds: 1,
      };
      emit('4', [{ type: 'reasoning.started', item: reason }]);
      const thought = page.locator('[data-item="thought"]');
      const thinking = thought.getByRole('button', { name: /^Thinking/ });
      await thinking.waitFor();
      assert.equal(await thinking.getAttribute('aria-expanded'), 'false');
      assert.equal(detailCalls().length, 0);
      await thinking.focus();
      await page.keyboard.press('Enter');
      const respondLive = await liveDetail.promise;
      await thought.getByText('Bounded preview').waitFor();
      await thinking.evaluate((node) => {
        window.savedThinking = node;
      });
      emit('5', [
        {
          type: 'reasoning.progress',
          item_id: reason.id,
          preview: 'Replacement preview',
          elapsed_seconds: 2,
        },
      ]);
      await thought.getByText('Replacement preview').waitFor();
      assert.equal(detailCalls().length, 1, 'progress must not refetch already open detail');
      emit('6', [
        {
          type: 'reasoning.ended',
          item: { ...reason, phase: 'finished', preview: 'Terminal preview', elapsed_seconds: 3 },
        },
      ]);
      const respondTerminal = await terminalDetail.promise;
      respondLive({ item_id: reason.id, kind: 'reasoning', text: 'Stale full text', elapsed_seconds: 2 });
      respondTerminal({ item_id: reason.id, kind: 'reasoning', text: 'Final full text', elapsed_seconds: 3 });
      await thought.getByText('Final full text').waitFor();
      await assertProcessLayout(page.locator('[data-process-group="thought"]'), [
        '[data-item="thought"] button',
        '[data-item="thought"] .markdown p',
      ]);
      assert.equal(await thought.getByText('Stale full text').count(), 0);
      assert.equal(
        await thinking.evaluate((node) => node === window.savedThinking && node === document.activeElement),
        true,
      );
      await page.keyboard.press('Enter');
      assert.equal(await thinking.getAttribute('aria-expanded'), 'false');
      await image.focus();
      emit('7', [
        { type: 'message.started', item: { ...reply('中🙂'), open_text: [0] } },
        { type: 'message.delta', item_id: 'reply', index: 0, from_bytes: 7, delta: ' streaming' },
      ]);
      const assistant = page.locator('[data-item="reply"] .markdown p');
      await page.waitForFunction(
        () => document.querySelector('[data-item=reply] .markdown p')?.textContent === '中🙂 streaming',
      );
      await page.evaluate(() => {
        window.savedImage = document.querySelector('img');
        window.savedReply = document.querySelector('[data-item=reply] .markdown p');
      });
      await page.evaluate(() => window.fixture.connect());
      assert.equal(await assistant.textContent(), '中🙂 done offline');
      const process = page.locator('[data-process-group=thought]').getByRole('button').first();
      assert.equal(await process.getAttribute('aria-expanded'), 'false');
      assert.match(await process.textContent(), /^思考 · 耗时 6s$/);
      assert.equal(
        await page.evaluate(
          () =>
            window.savedImage === document.activeElement &&
            window.savedImage.isConnected &&
            window.savedReply === document.querySelector('[data-item=reply] .markdown p'),
        ),
        true,
      );
      await process.click();
      assert.equal(await thinking.getAttribute('aria-expanded'), 'false');
      assert.equal(detailCalls().length, 2, 'reconnect must not read a folded disclosure');
      const nextInput = {
        ...entry,
        kind: 'message',
        content: [{ kind: 'text', text: 'Next input', truncated: false }],
      };
      sockets[2].send(
        JSON.stringify(
          event('2', [
            {
              type: 'message.added',
              item: {
                ...nextInput,
                id: 'agent-input',
                position: '5',
                source: {
                  kind: 'agent',
                  session_id: 'child',
                  item_id: 'sent',
                },
              },
            },
            { type: 'message.added', item: { ...nextInput, id: 'next-input', position: '6' } },
          ]),
        ),
      );
      const nextSection = page.locator('[data-user-section="next-input"]');
      await nextSection.waitFor().catch((error) => {
        assert.deepEqual(errors, []);
        throw error;
      });
      assert.equal(await page.locator('[data-item="agent-input"] [data-user-section]').count(), 0);
      assert.deepEqual(
        await page
          .locator('[data-user-section]')
          .evaluateAll((nodes) => nodes.map((node) => node.dataset.userSection)),
        [id, 'next-input'],
      );
      const geometry = await nextSection.locator('.user-step').evaluate((node) => {
        const step = node.getBoundingClientRect();
        const content = node.querySelector('.step-content').getBoundingClientRect();
        return {
          gap: Number.parseFloat(getComputedStyle(node.parentElement).paddingBlockStart),
          aligned: Math.abs(step.right - content.right) < 1 && content.width <= step.width * 0.9 + 1,
        };
      });
      assert.ok(geometry.gap > 0 && geometry.aligned, 'later user input starts a right-aligned section');
      assert.ok(await assistant.evaluate((node) => node === window.savedReply));
      assert.deepEqual(errors, []);
      await assert.rejects(
        page.evaluate(() => window.fixture.connect()),
        /实例/,
      );
      assert.equal(
        await page.locator('[data-item]').count(),
        0,
        'another instance must not render prior Items',
      );
    } finally {
      await browser.close();
    }
  },
);

await test(
  'tool group keeps the last tool as headline until sealed and reads only an opened call',
  { timeout: 20000 },
  async () => {
    const { browser, page, serve } = await launchBrowser();
    try {
      await serve((route) => route.abort());
      const sockets = [];
      const reads = [];
      const envelope = (fields) => ({ jsonrpc: '2.0', ...fields });
      await page.routeWebSocket('**/*', (socket) => {
        sockets.push(socket);
        const reopened = sockets.length === 2;
        socket.onMessage((raw) => {
          const { id, method, params } = JSON.parse(raw);
          const respond = (result) => socket.send(JSON.stringify(envelope({ id, result })));
          switch (method) {
            case 'initialize':
              return respond({ instance_id: 'tools', protocol_version: 25 });
            case 'watch/open':
              return respond({
                watch_id: '1',
                seq: '0',
                live_items: [],
                state: { ...state, history_head: reopened ? '8' : null, tail_closed: false },
              });
            case 'session/itemDetail':
              assert.deepEqual(params, { ...scope, item_id: 't1' });
              reads.push(respond);
              return;
            default:
              assert.fail(`Unexpected RPC ${method}`);
          }
        });
      });
      const emit = (seq, events) =>
        sockets
          .at(-1)
          .send(JSON.stringify(envelope({ method: 'watch.events', params: { watch_id: '1', seq, events } })));
      const t1 = {
        kind: 'tool',
        id: 't1',
        position: '3',
        call_id: 'a',
        name: 'write',
        phase: 'preparing',
        preview: 'First call',
        resource: null,
      };
      const t2 = {
        ...t1,
        id: 't2',
        position: '8',
        call_id: 'b',
        name: 'read',
        preview: '/tool-fixture/src/main.rs',
      };
      await page.goto('https://flat.test/');
      await page.evaluate(() => window.fixture.connect());
      emit('1', [{ type: 'tool.started', item: t1 }]);
      const group = page.locator('[data-process-group="t1"]');
      const header = group.getByRole('button').first();
      await header.waitFor();
      assert.match(await header.textContent(), /First call/);
      assert.equal(await header.getAttribute('aria-expanded'), 'true');
      const call = group.locator('[data-item="t1"]').getByRole('button', { name: /First call/ });
      await call.waitFor();
      assert.equal(reads.length, 0);
      await call.focus();
      await page.keyboard.press('Enter');
      await page.waitForFunction(
        () => document.querySelector('[data-item=t1] button')?.getAttribute('aria-expanded') === 'true',
      );
      await call.evaluate((node) => {
        window.savedCall = node;
      });
      await header.first().evaluate((node) => {
        window.savedGroup = node;
      });
      emit('2', [
        {
          type: 'tool.progress',
          item_id: 't1',
          phase: 'running',
          preview: 'Progress preview',
        },
      ]);
      const openCall = group.locator('[data-item="t1"]').getByRole('button', { name: /Progress preview/ });
      await openCall.waitFor();
      assert.equal(reads.length, 1);
      emit('3', [{ type: 'tool.ended', item: { ...t1, phase: 'finished', preview: 'First finished' } }]);
      await group
        .getByRole('button', { name: /First finished/ })
        .first()
        .waitFor();
      assert.equal(await group.getByText(/次工具调用|编辑文件数未知|执行耗时未知/).count(), 0);
      assert.equal(reads.length, 2);
      reads[0]({ kind: 'tool', item_id: 't1', result: { kind: 'output', text: 'Old live result' } });
      reads[1]({ kind: 'tool', item_id: 't1', input: null, result: { kind: 'unknown' } });
      await group.getByText('工具结果未知').waitFor();
      assert.equal(await group.getByText('Old live result').count(), 0);
      assert.equal(await group.getByLabel('输入', { exact: true }).locator('pre').textContent(), 'null');
      emit('4', [
        { type: 'tool.started', item: t2 },
        { type: 'tool.ended', item: { ...t2, phase: 'failed' } },
      ]);
      await header.getByText('src/main.rs').waitFor();
      await group.locator('[data-item="t2"]').getByRole('button', { name: 'Read src/main.rs' }).waitFor();
      assert.equal(await page.locator('[data-process-group]').count(), 1);
      assert.equal(await group.getByText(/次工具调用/).count(), 0);
      await assertProcessLayout(group, [
        '[data-item="t1"] button',
        '[aria-label="输入"]',
        '[aria-label="输出"]',
        '[data-item="t2"] button',
      ]);
      assert.equal(
        await group
          .locator('[data-item="t1"] button')
          .first()
          .evaluate((node) => node === window.savedCall && node === document.activeElement),
        true,
      );
      await page.evaluate(() => window.fixture.connect());
      assert.equal(reads.length, 3, 'only the expanded call reloads in the new observation');
      reads[2]({ kind: 'tool', item_id: 't1', result: { kind: 'error', message: 'Observed error detail' } });
      await group.getByText('Observed error detail').waitFor();
      emit('1', [{ type: 'tail.updated', closed: true }]);
      const sealed = group.getByRole('button', { name: /2 次工具调用.*编辑文件数未知.*执行耗时未知/ });
      await sealed.waitFor();
      assert.equal(await sealed.evaluate((node) => node === window.savedGroup), true);
      assert.equal(await sealed.getAttribute('aria-expanded'), 'true');
      assert.equal(
        await group
          .locator('[data-item="t1"] button')
          .first()
          .evaluate((node) => node === window.savedCall && node === document.activeElement),
        true,
      );
      assert.equal(reads.length, 3);
      await sealed.focus();
      await page.waitForFunction(
        () =>
          document.querySelector('[data-process-group=t1] button')?.getAttribute('aria-expanded') === 'false',
      );
    } finally {
      await browser.close();
    }
  },
);

await test(
  'large mixed process mounts a bounded window, follows the tail, and keeps focused rows',
  { timeout: 20000 },
  async () => {
    const { browser, page, serve } = await launchBrowser();
    try {
      await serve((route) => route.abort());
      let socket;
      const reads = [];
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const tool = (index) => ({
        kind: 'tool',
        id: `tool-${index}`,
        position: String(index + 1),
        call_id: `tool-${index}`,
        phase: 'finished',
        name: 'read',
        preview: `Tool ${index}`,
        resource: null,
      });
      const items = Array.from({ length: 5000 }, (_, index) =>
        index === 1
          ? {
              kind: 'context',
              id: 'workspace',
              position: '2',
              text: 'Workspace ready',
            }
          : tool(index),
      );
      await page.routeWebSocket('**/*', (connection) => {
        socket = connection;
        socket.onMessage((raw) => {
          const { id, method } = JSON.parse(raw);
          if (method === 'session/itemDetail') reads.push(method);
          const result =
            method === 'initialize'
              ? { instance_id: 'large', protocol_version: 25 }
              : { watch_id: '1', seq: '0', state: { ...state, tail_closed: false }, live_items: [] };
          socket.send(JSON.stringify({ jsonrpc: '2.0', id, result }));
        });
      });
      const emit = (seq, events) =>
        socket.send(
          JSON.stringify({ jsonrpc: '2.0', method: 'watch.events', params: { watch_id: '1', seq, events } }),
        );
      await page.goto('https://flat.test/');
      await page.evaluate(() => window.fixture.connect());
      emit(
        '1',
        items.map((item) => ({ type: item.kind === 'context' ? 'context.added' : 'tool.ended', item })),
      );
      const process = page.locator('[data-process-group]');
      const port = process.getByLabel('执行过程');
      await port.locator('[data-item="tool-4999"]').waitFor();
      const dimensions = await port.evaluate((node) => ({
        height: node.clientHeight,
        viewport: window.innerHeight,
        content: node.scrollHeight,
        top: node.scrollTop,
      }));
      assert.ok(dimensions.height <= dimensions.viewport * 0.54 + 1);
      assert.ok(dimensions.content - dimensions.height - dimensions.top < 2);
      assert.ok((await port.locator('[data-item]').count()) < 40);
      const paused = await port.evaluate(async (node) => {
        node.scrollTop -= 4;
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        return node.scrollHeight - node.clientHeight - node.scrollTop;
      });
      assert.equal(paused, 4, 'a small step up pauses the running process');
      // Release after the last scroll event. Following must resume even if pointerup
      // itself does not change the position.
      await port.evaluate((node) => node.scrollIntoView({ block: 'center' }));
      const thumb = await port.locator('.scroll-thumb').boundingBox();
      const x = thumb.x + thumb.width / 2,
        y = thumb.y + 4;
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x, y - 45, { steps: 3 });
      const distance = () =>
        port.evaluate(async (node) => {
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return node.scrollHeight - node.clientHeight - node.scrollTop;
        });
      assert.ok((await distance()) > 100);
      await page.mouse.move(x, y + 10, { steps: 5 });
      assert.equal(await distance(), 0);
      await page.mouse.up();
      emit('2', [{ type: 'tool.ended', item: tool(5000) }]);
      await port.locator('[data-item="tool-5000"]').waitFor();
      assert.equal(await distance(), 0);
      const focused = port.locator('[data-item="tool-5000"] button');
      await focused.focus();
      await focused.evaluate((node) => {
        window.savedFocused = node;
      });
      await port.evaluate((node) => {
        node.scrollTop = 0;
      });
      await port.getByText('Workspace ready').waitFor();
      await assertProcessLayout(process, ['[data-item="tool-0"] button', '[data-item="workspace"] > span']);
      assert.deepEqual(
        await port
          .locator('[data-item]')
          .evaluateAll((rows) => rows.slice(0, 3).map((row) => row.dataset.item)),
        ['tool-0', 'workspace', 'tool-2'],
      );
      assert.equal(
        await focused.evaluate((node) => node === window.savedFocused && node === document.activeElement),
        true,
      );
      for (let i = 1; i < 1000; i++) {
        emit(String(i + 2), [{ type: 'tool.ended', item: tool(5000 + i) }]);
      }
      await process
        .getByRole('button', { name: /Tool 5999/ })
        .first()
        .waitFor();
      assert.equal(await port.evaluate((node) => node.scrollTop), 0);
      assert.ok((await port.locator('[data-item]').count()) < 40);
      const context = port.getByText('Workspace ready');
      await context.evaluate((node) => {
        document.activeElement.blur();
        const selection = window.getSelection();
        selection.setBaseAndExtent(node.firstChild, 0, node.firstChild, 9);
      });
      const heading = process.getByRole('button').first();
      emit('1002', [{ type: 'tail.updated', closed: true }]);
      await process.getByRole('button', { name: /5999 次工具调用/ }).waitFor();
      assert.equal(await heading.getAttribute('aria-expanded'), 'true');
      assert.equal(await page.evaluate(() => window.getSelection().toString()), 'Workspace');
      await page.evaluate(() => window.getSelection().removeAllRanges());
      await port.waitFor({ state: 'hidden' });
      assert.equal(await heading.getAttribute('aria-expanded'), 'false');
      await heading.click();
      await port.locator('[data-item="tool-0"]').waitFor();
      await port.evaluate((node) => {
        node.scrollTop = node.scrollHeight;
      });
      await port.locator('[data-item="tool-5999"]').waitFor();
      await heading.click();
      await port.waitFor({ state: 'hidden' });
      await heading.click();
      await port.locator('[data-item="tool-0"]').waitFor();
      assert.equal(await port.evaluate((node) => node.scrollTop), 0);
      assert.deepEqual(reads, []);
      assert.deepEqual(errors, []);
    } finally {
      await browser.close();
    }
  },
);

await test('a million-character reply defers offscreen layout and stays selectable across chunks', async () => {
  const { browser, page, serve } = await launchBrowser();
  try {
    await serve();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const text = '中🙂文🌏'.repeat(250_000);
    const preview = { ...reply('中'), content: [{ kind: 'text', text: '中', truncated: true }] };
    await page.routeWebSocket('**/rpc', (socket) => {
      socket.onMessage((raw) => {
        const { id, method } = JSON.parse(raw);
        const respond = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id, result }));
        switch (method) {
          case 'initialize':
            return respond({ instance_id: 'large', protocol_version: 25 });
          case 'watch/open':
            return respond({
              watch_id: '1',
              seq: '0',
              state: { ...state, history_head: '4' },
              live_items: [],
            });
          case 'session/history':
            return respond({ through: '4', items: [preview], more: false });
          case 'session/itemDetail':
            return respond({ kind: 'message', item_id: 'reply', texts: [{ index: 0, text }] });
          default:
            assert.fail(`Unexpected RPC ${method}`);
        }
      });
    });
    await page.goto('https://flat.test/');
    await page.evaluate(() => {
      document.addEventListener(
        'contentvisibilityautostatechange',
        (event) => {
          if (event.skipped && event.target.closest('.markdown p')) window.deferred = true;
        },
        true,
      );
      return window.fixture.connect();
    });
    const paragraph = page.locator('[data-item="reply"] .markdown p');
    await page.waitForFunction(
      (length) => window.deferred && document.querySelector('.markdown p')?.textContent.length === length,
      text.length,
    );
    assert.ok((await paragraph.textContent()) === text);
    const result = await paragraph.evaluate((p) => {
      const selection = window.getSelection();
      selection.selectAllChildren(p);
      const selected = selection.toString() === p.textContent;
      selection.removeAllRanges();
      return selected;
    });
    assert.ok(result, 'selection contains exactly the original text');
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});

await test('cold history reads a truncated reply and can copy earlier replies and user text', async () => {
  const { browser, page, serve } = await launchBrowser();
  try {
    await serve();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await page.addInitScript(() => {
      Object.defineProperty(navigator, 'clipboard', {
        value: {
          writeText: async (text) => {
            window.copiedText = text;
          },
        },
      });
    });
    const user = {
      id: 'first-input',
      position: '1',
      kind: 'message',
      source: { kind: 'user' },
      content: [{ kind: 'text', text: 'first question', truncated: false }],
      submission: {
        original_branch_id: scope.branch_id,
        original_mode: 'followup',
        queue_order: '1',
        created_at: date,
      },
    };
    const child = { ...state.session, id: 'child', parent_id: scope.session_id, name: 'Child fixture' };
    const report = {
      ...user,
      id: 'child-report',
      position: '2',
      source: {
        kind: 'agent_finished',
        session_id: child.id,
        execution_id: 'child-work',
        result: { kind: 'stopped', reason: 'end_turn' },
      },
      content: [{ kind: 'text', text: 'First line\nDetail line', truncated: false }],
    };
    const items = [
      user,
      report,
      { ...reply('earlier answer'), id: 'earlier-reply', position: '3' },
      {
        ...report,
        id: 'standalone-report',
        position: '4',
        break_before: true,
        source: {
          kind: 'agent',
          session_id: 'peer',
          item_id: 'source',
        },
        content: [{ kind: 'text', text: 'Follow-up', truncated: true }],
      },
      { ...user, id: 'second-input', position: '5', break_before: true },
      {
        ...reply('short preview'),
        position: '6',
        content: [{ kind: 'text', text: 'short preview', truncated: true }],
      },
    ];
    const full = 'short preview with the remainder of the response';
    let collaborationReads = 0;
    const detail = Promise.withResolvers();
    let reads = 0;
    let historyReads = 0;
    let connection;
    await page.routeWebSocket('**/rpc', (socket) => {
      connection = socket;
      socket.onMessage((raw) => {
        const { id, method, params } = JSON.parse(raw);
        const respond = (result) => socket.send(JSON.stringify({ id, jsonrpc: '2.0', result }));
        switch (method) {
          case 'initialize':
            return respond({ protocol_version: 25, instance_id: 'fixture' });
          case 'watch/open':
            return respond({
              watch_id: '1',
              seq: '0',
              state: {
                ...state,
                history_head: '6',
                members: [child, { ...child, id: 'peer', parent_id: 'other', name: 'Peer' }],
              },
              live_items: [],
            });
          case 'session/history':
            assert.deepEqual(params, { ...scope, through: '6' });
            if (++historyReads === 1) {
              const error = { code: -32000, message: 'busy', data: { kind: 'Overloaded' } };
              return socket.send(JSON.stringify({ id, jsonrpc: '2.0', error }));
            }
            return respond({
              items,
              more: false,
              through: '6',
              elapsed_before: [
                ['4', 42000],
                ['5', 2000],
              ],
            });
          case 'session/itemDetail':
            if (params.item_id === 'standalone-report') {
              collaborationReads++;
              return respond({
                item_id: params.item_id,
                kind: 'message',
                texts: [{ index: 0, text: 'Follow-up details' }],
              });
            }
            assert.deepEqual(params, { ...scope, item_id: 'reply' });
            reads++;
            return detail.resolve(() =>
              respond({ item_id: 'reply', kind: 'message', texts: [{ index: 0, text: full }] }),
            );
          case 'session/copyTarget':
            assert.deepEqual(params, { ...scope, anchor_item_id: 'earlier-reply' });
            return respond({ item_id: 'earlier-reply', index: 0 });
          default:
            assert.fail(`Unexpected RPC ${method}`);
        }
      });
    });
    await page.goto('https://flat.test/');
    await page.evaluate(() => window.fixture.connect());
    assert.equal(historyReads, 2);
    const group = page.locator('[data-process-group]');
    const heading = group.getByRole('button', { name: '2 条协作消息 · 耗时 44s' });
    await heading.waitFor();
    assert.equal(await group.count(), 1);
    assert.equal(await heading.getAttribute('aria-expanded'), 'false');
    await heading.press('Enter');
    const childRow = group.locator('[data-item="child-report"]');
    await childRow.getByRole('link', { name: 'Child fixture' }).waitFor();
    const excerpt = childRow.getByRole('button', { name: 'First line…' });
    await excerpt.waitFor();
    assert.equal(await excerpt.getAttribute('aria-expanded'), 'false');
    assert.equal(await childRow.getByText('Detail line', { exact: true }).count(), 0);
    await excerpt.click();
    await childRow.getByText(/Detail line/).waitFor();
    assert.equal(await page.locator('[data-user-section]').count(), 2);
    const peer = group.locator('[data-item="standalone-report"]');
    await peer.getByRole('link', { name: 'Peer' }).waitFor();
    assert.equal(collaborationReads, 0);
    await peer.getByRole('button', { name: 'Follow-up…' }).click();
    await peer.getByText('Follow-up details', { exact: true }).waitFor();
    assert.equal(collaborationReads, 1);
    await group.locator('[data-item="earlier-reply"]').waitFor();
    assert.equal(await group.locator('[data-item="reply"]').count(), 0);
    const assistant = page.locator('[data-item="reply"] .markdown p');
    await assistant.waitFor();
    assert.equal(await assistant.textContent(), 'short preview');
    const original = await assistant.elementHandle();
    const deliver = await detail.promise;
    const replyCopy = page.locator('[data-item="reply"]').getByRole('button', { name: '复制', exact: true });
    await replyCopy.focus();
    await page.keyboard.press('Enter');
    deliver();
    await page.waitForFunction((expected) => window.copiedText === expected, full);
    await page.getByText(full, { exact: true }).waitFor();
    assert.ok(await original.evaluate((node) => node.isConnected && node.textContent.includes('remainder')));
    for (const [id, text] of [
      ['first-input', 'first question'],
      ['earlier-reply', 'earlier answer'],
      ['reply', full],
    ]) {
      const copy = page.locator(`[data-item="${id}"]`).getByRole('button', { name: '复制', exact: true });
      await copy.focus();
      await page.keyboard.press('Enter');
      await page.waitForFunction((expected) => window.copiedText === expected, text);
    }
    await connection.close({ code: 1012 });
    await page.waitForFunction(() => !window.fixture.connected());
    assert.equal(await assistant.textContent(), full);
    await page.evaluate(() => window.fixture.connect());
    assert.ok(await original.evaluate((node) => node.isConnected && node.textContent.includes('remainder')));
    assert.equal(reads, 1, 'copy and reconnect reuse the loaded complete reply');
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});

await test('confirmed file, Diff and URL actions use the inspector across reconnects', async () => {
  const { browser, page, serve } = await launchBrowser();
  try {
    await serve((route) => route.abort());
    const envelope = (fields) => ({ jsonrpc: '2.0', ...fields });
    let detailReads = 0;
    const tool = (id, pos, name, resource, phase = 'finished') => ({
      id,
      position: String(pos),
      kind: 'tool',
      call_id: id,
      name,
      preview: 'Tool preview',
      resource,
      phase,
    });
    const file = (read) => ({ kind: 'file', path: '/tool-fixture/result.txt', line: 7, limit: null, read });
    const items = [
      tool('write', 1, 'write', file(false)),
      {
        ...tool('edit', 2, 'edit', { kind: 'edit', path: '/tool-fixture/result.txt' }),
        preview: '/tool-fixture/result.txt · +1 −1',
      },
      tool('read', 3, 'read', file(true)),
      tool('web', 4, 'webfetch', { kind: 'url', url: 'https://example.invalid/' }),
      tool('unsafe', 5, 'webfetch', { kind: 'url', url: 'javascript:alert(0)' }),
      tool('failed', 6, 'edit', { kind: 'edit', path: '/tool-fixture/failed.txt' }, 'failed'),
    ];
    await page.routeWebSocket('**/*', (socket) => {
      socket.onMessage((raw) => {
        const { id, method, params } = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify(envelope({ id, result })));
        switch (method) {
          case 'initialize':
            return reply({ instance_id: 'actions', protocol_version: 25 });
          case 'watch/open':
            return reply({ watch_id: '1', seq: '0', live_items: [], state: { ...state, history_head: '6' } });
          case 'session/history':
            return reply({ items, through: '6', more: false });
          case 'session/itemDetail':
            detailReads++;
            assert.equal(params.item_id, 'edit');
            return reply({
              kind: 'tool',
              item_id: 'edit',
              input: { path: '/wrong/argument', edits: [{ oldText: 'a', newText: 'b' }] },
              result: { kind: 'output', text: 'edited' },
            });
          default:
            assert.fail(`Unexpected RPC ${method}`);
        }
      });
    });
    await page.goto('https://flat.test/');
    await page.evaluate(() => window.fixture.connect());
    const group = page.getByRole('button', { name: /6 次工具调用.*编辑 1 个文件/ });
    await group.click();
    const item = (id) => page.locator(`[data-item="${id}"]`);
    const spec = () => page.evaluate(() => window.fixture.panel());
    await item('read').getByRole('link', { name: 'result.txt:7' }).click();
    assert.deepEqual(await spec(), {
      kind: 'explorer',
      directory: '/tool-fixture',
      path: '/tool-fixture/result.txt',
      line: 7,
    });
    assert.equal(detailReads, 0);
    await item('edit').getByRole('button', { name: 'result.txt · +1 −1', exact: true }).click();
    assert.deepEqual(await spec(), {
      kind: 'diff',
      target: {
        kind: 'edit',
        directory: '/tool-fixture',
        path: '/tool-fixture/result.txt',
        edits: [{ oldText: 'a', newText: 'b' }],
      },
    });
    assert.equal(detailReads, 1);
    await item('web').getByRole('link').click();
    assert.deepEqual(await spec(), { kind: 'web', url: 'https://example.invalid/' });
    assert.equal(await item('unsafe').getByRole('link').count(), 0);
    assert.equal(await item('failed').getByRole('button', { name: 'failed.txt' }).count(), 0);
    await page.evaluate(() => window.fixture.connect());
    await item('read').getByRole('link', { name: 'result.txt:7' }).waitFor();
    await item('web').getByRole('link').waitFor();
    assert.equal(detailReads, 1);
  } finally {
    await browser.close();
  }
});

await test(
  'a script child resolves its parent across pages without losing focus or reading parent details',
  { timeout: 45000 },
  async () => {
    const { browser, page, serve } = await launchBrowser();
    try {
      await serve();
      const calls = [];
      const tool = { kind: 'tool', name: 'exec', phase: 'finished', resource: null };
      const parent = {
        ...tool,
        id: 'outer',
        position: '2',
        call_id: 'a',
        preview: 'first script ' + 'x'.repeat(140),
      };
      const other = { ...tool, id: 'other', position: '3', call_id: 'b', preview: 'second script' };
      const child = {
        ...tool,
        id: 'child',
        position: '4',
        call_id: 'c',
        name: 'read',
        preview: 'file.txt',
        parent_tool_id: parent.id,
      };
      await page.routeWebSocket('**/*', (socket) => {
        socket.onMessage((raw) => {
          const { id, method, params } = JSON.parse(raw);
          const respond = (result) => socket.send(JSON.stringify({ id, jsonrpc: '2.0', result }));
          switch (method) {
            case 'initialize':
              return respond({ protocol_version: 25, instance_id: 'fixture' });
            case 'watch/open':
              return respond({
                watch_id: '1',
                seq: '0',
                state: { ...state, history_head: '4', tail_closed: false },
                live_items: [],
              });
            case 'session/history':
              return respond(
                params.before
                  ? { items: [parent, other], more: false, through: '4' }
                  : { items: [child], more: true, through: '4' },
              );
            case 'session/itemDetail':
              calls.push(params.item_id);
              return respond({
                item_id: params.item_id,
                kind: 'tool',
                input: {},
                result: { kind: 'output', text: 'ok' },
              });
            default:
              assert.fail(`Unexpected RPC ${method}`);
          }
        });
      });
      await page.goto('https://flat.test/');
      await page.evaluate(() => window.fixture.connect());
      const group = page.locator('[data-process-group="child"]');
      const heading = group.getByRole('button').first();
      await heading.waitFor();
      if ((await heading.getAttribute('aria-expanded')) === 'false') await heading.click();
      const row = page.locator('[data-item="child"]');
      const trigger = row.getByRole('button', { name: 'Read file.txt' });
      await trigger.focus();
      await page.keyboard.press('Enter');
      await row.getByText('父调用尚未加载').waitFor();
      await row.getByText('ok', { exact: true }).waitFor();
      const original = await trigger.elementHandle();
      await page.evaluate(() => window.fixture.loadOlder());
      await row.getByText(parent.preview, { exact: true }).waitFor();
      for (const [width, theme] of [
        [1100, 'light'],
        [375, 'dark'],
      ]) {
        await page.setViewportSize({ width, height: 720 });
        await page.evaluate((variant) => {
          document.documentElement.dataset.theme = variant;
        }, theme);
        const lines = await row.locator('.tool-card-header').evaluateAll((nodes) =>
          nodes.map((node) => {
            const { x, width, height } = node.getBoundingClientRect();
            return { x, width, height, font: getComputedStyle(node).fontSize };
          }),
        );
        assert.equal(lines.length, 2);
        assert.deepEqual(lines[1], lines[0]);
        assert.ok(lines[1].x + lines[1].width <= width);
      }
      assert.equal(await row.getByText('second script').count(), 0);
      assert.equal(
        await original.evaluate((node) => node.isConnected && node === document.activeElement),
        true,
      );
      assert.deepEqual(calls, ['child']);
    } finally {
      await browser.close();
    }
  },
);

await test(
  'an expanded command observes live output without replacing its committed result',
  { timeout: 20000 },
  async () => {
    const { browser, page, serve } = await launchBrowser();
    try {
      await serve((route) => route.abort());
      let previews = 0;
      await page.route('**/api/session/command?*', (route) => {
        const url = new URL(route.request().url());
        assert.equal(url.searchParams.get('session_id'), 'session');
        assert.equal(url.searchParams.get('item_id'), 'cmd');
        return route.fulfill({ json: { status: 'running', output: 'Live command delta ' + ++previews } });
      });
      const item = {
        kind: 'tool',
        id: 'cmd',
        position: '3',
        call_id: 'a',
        name: 'exec_command',
        phase: 'running',
        preview: 'cargo test',
        resource: null,
      };
      let socket;
      let finished = false;
      await page.routeWebSocket('**/*', (ws) => {
        socket = ws;
        ws.onMessage((raw) => {
          const { id, method } = JSON.parse(raw);
          const respond = (result) => ws.send(JSON.stringify({ jsonrpc: '2.0', id, result }));
          if (method === 'initialize') return respond({ instance_id: 'command', protocol_version: 25 });
          if (method === 'watch/open')
            return respond({
              watch_id: '1',
              seq: '0',
              live_items: [item],
              state: { ...state, tail_closed: false },
            });
          if (method === 'session/itemDetail')
            return respond({
              kind: 'tool',
              item_id: item.id,
              input: { cmd: 'cargo test' },
              result: finished ? { kind: 'output', text: 'Final command output' } : undefined,
            });
          assert.fail(method);
        });
      });
      await page.goto('https://flat.test/');
      await page.evaluate(() => window.fixture.connect());
      const row = page.locator('[data-item="cmd"]');
      const toggle = row.getByRole('button', { name: /cargo test/ });
      await toggle.waitFor();
      assert.equal(previews, 0);
      await toggle.click();
      await row.getByText(/Live command delta 2/).waitFor();
      finished = true;
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'watch.events',
          params: {
            watch_id: '1',
            seq: '1',
            events: [{ type: 'tool.ended', item: { ...item, phase: 'finished' } }],
          },
        }),
      );
      await row.getByText('Final command output').waitFor();
      assert.equal(await row.getByText(/Live command delta/).count(), 0);
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'watch.events',
          params: {
            watch_id: '1',
            seq: '2',
            events: [
              {
                type: 'message.added',
                item: {
                  kind: 'message',
                  id: 'notice',
                  position: '4',
                  break_before: true,
                  source: { kind: 'command_finished', command_id: 'command-id' },
                  submission: {
                    original_branch_id: 'branch',
                    original_mode: 'followup',
                    queue_order: '1',
                    created_at: date,
                  },
                  content: [
                    { kind: 'text', text: 'Command command-id exited with code 7.', truncated: false },
                  ],
                },
              },
              {
                type: 'message.added',
                item: {
                  kind: 'message',
                  id: 'script-notice',
                  position: '5',
                  break_before: true,
                  source: { kind: 'script', parent_tool_id: 'script-id' },
                  submission: {
                    original_branch_id: 'branch',
                    original_mode: 'steer',
                    queue_order: '2',
                    created_at: date,
                  },
                  content: [{ kind: 'text', text: 'Background task completed.', truncated: false }],
                },
              },
              {
                type: 'message.added',
                item: {
                  kind: 'message',
                  id: 'continuation',
                  position: '6',
                  break_before: true,
                  source: { kind: 'plugin' },
                  submission: {
                    original_branch_id: 'branch',
                    original_mode: 'followup',
                    queue_order: '3',
                    created_at: date,
                  },
                  content: [{ kind: 'text', text: 'Continue the task.', truncated: false }],
                },
              },
            ],
          },
        }),
      );
      const notice = page.locator('[data-item="notice"]');
      await notice.getByText('命令结束').waitFor();
      await notice.getByText(/exited with code 7/).waitFor();
      const script = page.locator('[data-item="script-notice"]');
      for (const [width, theme] of [
        [1100, 'light'],
        [375, 'dark'],
      ]) {
        await page.setViewportSize({ width, height: 720 });
        await page.evaluate((variant) => {
          document.documentElement.dataset.theme = variant;
        }, theme);
        const continuation = page.locator('[data-item="continuation"]');
        await continuation.getByText('自动续跑', { exact: true }).waitFor();
        assert.ok(await continuation.evaluate((el) => el.scrollWidth <= el.clientWidth));
        await script.getByText('脚本', { exact: true }).waitFor();
        await script.getByText(/Background task completed/).waitFor();
        assert.ok(await script.evaluate((el) => el.scrollWidth <= el.clientWidth));
      }
    } finally {
      await browser.close();
    }
  },
);
