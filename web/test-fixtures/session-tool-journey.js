import assert from 'node:assert/strict';

const detailMarker = 'DETAIL_ONLY';
const label = `2-${detailMarker}-${'核🙂'.repeat(400)}`;
const toolCalls = (frames, type) =>
  frames.flatMap(({ frame }) => (frame.params?.events ?? []).filter((event) => event.type === type));

export async function toolJourney({ page, requests, frames, resultFor, ask, disconnect }) {
  const sessionWatch = resultFor(1, 'watch/open', 'session');
  const session = sessionWatch.state.session;
  const scope = { session_id: session.id, branch_id: session.selected_branch_id };
  assert.equal(await page.evaluate(() => window.fixture.send()), 'accepted');
  const group = page.locator('[data-process-group]');
  const heading = group.getByRole('button').first();
  const checkHeading = async () => {
    assert.deepEqual(await heading.locator('.tool-card-header > span').allTextContents(), ['Add', 'add']);
  };
  await heading.waitFor();
  assert.equal(await group.count(), 1);
  assert.equal(await heading.getAttribute('aria-expanded'), 'true');
  await checkHeading();
  await heading.evaluate((node) => {
    window.savedGroup = node;
  });

  // A completion ACK comes from the actual fixture closure, not an RPC frame.
  await ask('finish_tool', { slot: 2 });
  assert.equal(toolCalls(frames, 'tool.ended').length, 0, 'cannot publish slot two ahead of slot one');
  await ask('finish_tool', { slot: 1 });
  await heading.locator('.text-shimmer').waitFor({ state: 'hidden' });
  const started = toolCalls(frames, 'tool.started').map(({ item }) => item);
  const ended = toolCalls(frames, 'tool.ended').map(({ item }) => item);
  assert.deepEqual(
    started.map(({ call_id }) => call_id),
    ['sum-1', 'sum-2'],
  );
  assert.deepEqual(
    ended.map(({ id, position, call_id }) => ({ id, position, call_id })),
    started.map(({ id, position, call_id }) => ({ id, position, call_id })),
  );
  assert.deepEqual(
    ended.map(({ phase }) => phase),
    ['finished', 'finished'],
  );
  assert.equal(toolCalls(frames, 'message.started').length, 0, 'answer remains gated');
  assert.equal(
    toolCalls(frames, 'tail.updated').some(({ closed }) => closed),
    false,
  );
  assert.equal(await heading.getAttribute('aria-expanded'), 'true');
  // Both calls expose the same title on this backend, so this can discriminate
  // between title and count, not between the first and second title sources.
  await checkHeading();
  assert.equal(await group.getByText(/次工具调用/).count(), 0);

  const history = await page.evaluate((through) => window.fixture.readHistory(through), ended[1].position);
  assert.deepEqual(
    history.items.filter(({ kind }) => kind === 'tool'),
    ended,
  );
  const detailReads = () => requests.filter(({ call }) => call.method === 'session/itemDetail');
  const assertNoFullPayload = (items) => {
    assert.ok(items.length > 0);
    for (const item of items) {
      assert.equal(Object.hasOwn(item, 'input'), false);
      assert.equal(Object.hasOwn(item, 'result'), false);
      assert.equal(JSON.stringify(item).includes(detailMarker), false);
    }
  };
  assertNoFullPayload([...started, ...ended, ...history.items.filter(({ kind }) => kind === 'tool')]);
  assert.equal(
    frames.some(({ frame }) => JSON.stringify(frame).includes(detailMarker)),
    false,
  );
  assert.equal(detailReads().length, 0);
  const call = group.locator(`[data-item="${ended[1].id}"]`).getByRole('button').first();
  await call.waitFor();
  assert.deepEqual(
    await group.locator('[data-item]').evaluateAll((rows) => rows.map((row) => row.dataset.item)),
    ended.map(({ id }) => id),
  );
  assert.equal(detailReads().length, 0, 'opening the group is not a detail read');
  await call.focus();
  await page.keyboard.press('Enter');
  const output = group.getByLabel('输出', { exact: true }).locator('pre');
  await output.waitFor();
  assert.equal(await output.textContent(), `19: ${label}`);
  assert.equal(await call.getAttribute('aria-expanded'), 'true');
  const [only] = detailReads();
  assert.equal(detailReads().length, 1);
  assert.deepEqual(only.call.params, { ...scope, item_id: ended[1].id });
  assert.deepEqual(resultFor(1, 'session/itemDetail'), {
    kind: 'tool',
    item_id: ended[1].id,
    input: { slot: 2, a: 2, b: 17, label },
    result: { kind: 'output', text: `19: ${label}` },
  });
  await page.keyboard.press('Enter');
  assert.equal(await call.getAttribute('aria-expanded'), 'false');
  await call.evaluate((node) => {
    window.savedTool = node;
  });

  // Settle the real execution after the detail watch is closed. The next
  // connection must fetch the missed answer, not manufacture its closure.
  await page.evaluate((id) => window.fixture.closeDetail(id), sessionWatch.watch_id);
  await ask('settle', { session_id: scope.session_id });
  await checkHeading();
  await disconnect(1);
  await page.evaluate(() => window.fixture.connect());
  assert.equal(resultFor(1, 'initialize').instance_id, resultFor(2, 'initialize').instance_id);
  const reopened = resultFor(2, 'watch/open', 'session');
  assert.equal(reopened.state.tail_closed, true);
  assert.deepEqual(reopened.live_items, []);
  const catchup = requests.filter(({ socket, call }) => socket === 2 && call.method === 'session/history');
  assert.deepEqual(
    catchup.map(({ call }) => call.params),
    [{ ...scope, after: ended[1].position, through: reopened.state.history_head }],
  );
  const recovered = resultFor(2, 'session/history');
  assert.equal(recovered.items.length, 1);
  assert.equal(recovered.items[0].content[0].text, 'The sums are 18 and 19.');
  assert.equal(JSON.stringify(recovered).includes(detailMarker), false);
  const count = group.getByRole('button', { name: /2 次工具调用/ });
  await count.waitFor();
  assert.equal(await count.getAttribute('aria-expanded'), 'true');
  assert.equal(await call.getAttribute('aria-expanded'), 'false');
  assert.equal(await count.evaluate((node) => node === window.savedGroup), true);
  assert.equal(
    await call.evaluate((node) => node === window.savedTool && node === document.activeElement),
    true,
  );
  assert.equal(detailReads().length, 1, 'a folded call does not reload on reconnect');
  await page.evaluate(() => window.fixture.recall());
  await page.getByText('Recalled both.', { exact: true }).waitFor();
  assert.equal(
    toolCalls(frames, 'tool.started').length,
    2,
    'second send must not rerun the arithmetic calls',
  );
  console.error(
    'Chromium: real ordered dual-tool publication, single detail read, and fixed-cut reconnect passed',
  );
}
